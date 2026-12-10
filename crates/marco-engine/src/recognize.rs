//! Recognizers: ast-grep rules that name framework facts (database writes, state
//! setters, entry points, declared machines). Each recognizer is a YAML file in
//! `recognizers/`, compiled into the binary.

use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, bail};
use ast_grep_config::{DeserializeEnv, RuleCore, SerializableRuleCore};
use ast_grep_core::Node as AstNode;
use ast_grep_core::meta_var::MetaVarEnv;
use ast_grep_core::tree_sitter::StrDoc;
use ast_grep_language::SupportLang;
use marco_graph::WriteKind;
use serde::Deserialize;

use crate::source::SourceFile;
use crate::syntax::one_line;

/// The built-in recognizers.
pub(crate) const BUILTIN: [(&str, &str); 9] = [
    ("http", include_str!("../recognizers/http.yml")),
    ("convex", include_str!("../recognizers/convex.yml")),
    ("prisma", include_str!("../recognizers/prisma.yml")),
    ("typeorm", include_str!("../recognizers/typeorm.yml")),
    ("react", include_str!("../recognizers/react.yml")),
    ("zustand", include_str!("../recognizers/zustand.yml")),
    ("redux-toolkit", include_str!("../recognizers/redux-toolkit.yml")),
    ("xstate", include_str!("../recognizers/xstate.yml")),
    // Last, so a framework's own rule names a write it also matches.
    ("setters", include_str!("../recognizers/setters.yml")),
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecognizerSpec {
    pub id: String,
    #[allow(dead_code)]
    pub description: String,
    #[serde(default)]
    pub detect: Detect,
    pub rules: Vec<RuleSpec>,
    #[serde(default)]
    #[cfg_attr(not(test), allow(dead_code))]
    pub examples: Vec<Example>,
}

/// When a recognizer applies. Empty means always.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct Detect {
    /// Any of these npm packages in a `package.json`.
    #[serde(default)]
    pub npm: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct RuleSpec {
    pub id: String,
    pub emit: Emit,
    #[serde(flatten)]
    pub core: SerializableRuleCore,
}

/// What a match means. Fields name captured meta variables (`DOC` or `$DOC`).
#[derive(Deserialize)]
#[serde(rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum Emit {
    /// The captured `document` object is written to a state holder.
    Write {
        kind: WriteKind,
        document: String,
        /// The table name, for database inserts.
        table: Option<String>,
        /// The id or value being changed, for database patches.
        target: Option<String>,
        store: Store,
        /// The key, next to the document in the same argument object, whose
        /// value filters which records change (`where` in Prisma). A state
        /// field in it is the prior state.
        #[serde(default)]
        filter: Option<String>,
    },
    /// A named entry point; writes inside `scope` (default: the match) are triggered by it.
    Entry {
        name: String,
        scope: Option<String>,
    },
    /// A machine declared in code; `config` is its configuration object.
    Machine {
        config: String,
    },
    Http {
        client: String,
    },
}

/// A recognizer's own test: code and the rule ids that must match it, exactly.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct Example {
    pub code: String,
    #[serde(default)]
    pub tsx: bool,
    #[serde(rename = "match")]
    pub matches: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Store {
    Database,
    Memory,
}

type Range = (usize, usize);

#[derive(Debug, Clone)]
pub(crate) struct WriteContext {
    pub kind: WriteKind,
    pub table: Option<Range>,
    pub target: Option<Range>,
    pub store: Store,
    pub rule: String,
    pub filter: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct MachineDecl {
    pub file: usize,
    pub config: Range,
    pub rule: String,
}

/// Everything the recognizers found in a workspace.
#[derive(Default)]
pub(crate) struct Facts {
    writes: HashMap<(usize, Range), WriteContext>,
    entries: HashMap<usize, BTreeMap<Range, String>>,
    pub machines: Vec<MachineDecl>,
    pub http: Vec<(usize, Range, String)>,
    pub recognizers_run: Vec<String>,
}

impl Facts {
    /// The write context whose document is exactly this node.
    pub fn write_context(&self, file: usize, range: Range) -> Option<&WriteContext> {
        self.writes.get(&(file, range))
    }

    /// Name the code in `range` as an entry point, unless a recognizer already did.
    pub fn add_entry(&mut self, file: usize, range: Range, name: String) {
        self.entries.entry(file).or_default().entry(range).or_insert(name);
    }

    /// Every write context: file, document byte range, context.
    pub fn writes(&self) -> impl Iterator<Item = (usize, Range, &WriteContext)> {
        self.writes.iter().map(|((file, range), ctx)| (*file, *range, ctx))
    }

    /// Entry names by scope byte range, for one file.
    pub fn entries_for(&self, file: usize) -> BTreeMap<Range, String> {
        self.entries.get(&file).cloned().unwrap_or_default()
    }
}

pub(crate) struct Compiled {
    pub id: String,
    rules: Vec<CompiledRule>,
}

struct CompiledRule {
    id: String,
    emit: Emit,
    typescript: RuleCore,
    tsx: RuleCore,
}

pub(crate) fn parse_spec(name: &str, yaml: &str) -> Result<RecognizerSpec> {
    let spec: RecognizerSpec = ast_grep_config::from_str(yaml).with_context(|| format!("recognizer {name}"))?;
    let mut ids = BTreeSet::new();
    for r in &spec.rules {
        if !ids.insert(&r.id) {
            bail!("recognizer {name}: duplicate rule id {}", r.id);
        }
    }
    Ok(spec)
}

pub(crate) fn compile(spec: RecognizerSpec) -> Result<Compiled> {
    let mut rules = Vec::new();
    for r in spec.rules {
        let matcher =
            |lang: SupportLang| r.core.get_matcher(DeserializeEnv::new(lang)).with_context(|| format!("recognizer {}: rule {}", spec.id, r.id));
        let typescript = matcher(SupportLang::TypeScript)?;
        let tsx = matcher(SupportLang::Tsx)?;
        rules.push(CompiledRule { id: format!("{}/{}", spec.id, r.id), emit: r.emit, typescript, tsx });
    }
    Ok(Compiled { id: spec.id, rules })
}

/// The built-in recognizers that apply to a workspace with these npm dependencies.
/// Without any `package.json`, every recognizer runs.
pub(crate) fn builtin_for(npm: &BTreeSet<String>, has_package_json: bool) -> Result<Vec<Compiled>> {
    let mut out = Vec::new();
    for (name, yaml) in BUILTIN {
        let spec = parse_spec(name, yaml)?;
        let applies = !has_package_json || spec.detect.npm.is_empty() || spec.detect.npm.iter().any(|p| npm.contains(p));
        if applies {
            out.push(compile(spec)?);
        }
    }
    Ok(out)
}

type Match<'t> = ast_grep_core::NodeMatch<'t, StrDoc<SupportLang>>;

fn capture<'t>(env: &MetaVarEnv<'t, StrDoc<SupportLang>>, var: &str) -> Option<AstNode<'t, StrDoc<SupportLang>>> {
    env.get_match(var.trim_start_matches('$')).cloned()
}

fn range_of(node: &AstNode<StrDoc<SupportLang>>) -> Range {
    let r = node.range();
    (r.start, r.end)
}

/// Replace `$VAR` in a template with the captured text.
fn fill(template: &str, m: &Match) -> String {
    let mut out = String::new();
    let mut chars = template.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let start = i + 1;
        let mut end = start;
        while let Some(&(j, d)) = chars.peek() {
            if d.is_ascii_uppercase() || d.is_ascii_digit() || d == '_' {
                end = j + d.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        let var = &template[start..end];
        match capture(m.get_env(), var) {
            Some(n) if !var.is_empty() => out.push_str(&one_line(&n.text(), 60)),
            _ => out.push_str(&template[i..end]),
        }
    }
    out
}

/// Every rule match in one file: (rule id, match).
fn matches_in<'a, 't>(rec: &'a Compiled, file: &'t SourceFile) -> Vec<(&'a CompiledRule, Match<'t>)> {
    let mut out = Vec::new();
    for rule in &rec.rules {
        let core = if file.lang == SupportLang::TypeScript { &rule.typescript } else { &rule.tsx };
        for m in file.grep.root().find_all(core) {
            out.push((rule, m));
        }
    }
    out
}

pub(crate) fn run(recognizers: &[Compiled], files: &[SourceFile]) -> Facts {
    let mut facts = Facts { recognizers_run: recognizers.iter().map(|r| r.id.clone()).collect(), ..Facts::default() };
    // Files match in parallel; every fact is keyed by its file, so merging in file order changes nothing.
    let per_file: Vec<Facts> = files
        .par_iter()
        .enumerate()
        .map(|(fi, file)| {
            let mut f = Facts::default();
            run_file(recognizers, fi, file, &mut f);
            f
        })
        .collect();
    for f in per_file {
        facts.writes.extend(f.writes);
        facts.entries.extend(f.entries);
        facts.machines.extend(f.machines);
        facts.http.extend(f.http);
    }
    facts
}

fn run_file(recognizers: &[Compiled], fi: usize, file: &SourceFile, facts: &mut Facts) {
    for rec in recognizers {
        for (rule, m) in matches_in(rec, file) {
            let env = m.get_env();
            match &rule.emit {
                Emit::Write { kind, document, table, target, store, filter } => {
                    let Some(doc) = capture(env, document) else { continue };
                    let ctx = WriteContext {
                        kind: *kind,
                        table: table.as_deref().and_then(|v| capture(env, v)).map(|n| range_of(&n)),
                        target: target.as_deref().and_then(|v| capture(env, v)).map(|n| range_of(&n)),
                        store: *store,
                        rule: rule.id.clone(),
                        filter: filter.clone(),
                    };
                    facts.writes.entry((fi, range_of(&doc))).or_insert(ctx);
                }
                Emit::Entry { name, scope } => {
                    let scope = match scope {
                        Some(v) => match capture(env, v) {
                            Some(n) => range_of(&n),
                            None => continue,
                        },
                        None => range_of(&m),
                    };
                    facts.entries.entry(fi).or_default().entry(scope).or_insert_with(|| fill(name, &m));
                }
                Emit::Http { client } => {
                    facts.http.push((fi, range_of(&m), client.clone()));
                }
                Emit::Machine { config } => {
                    let Some(c) = capture(env, config) else { continue };
                    facts.machines.push(MachineDecl { file: fi, config: range_of(&c), rule: rule.id.clone() });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every recognizer parses, compiles, and matches its own examples exactly.
    #[test]
    fn recognizer_examples() {
        for (name, yaml) in BUILTIN {
            let mut spec = parse_spec(name, yaml).unwrap();
            assert_eq!(spec.id, name, "file name and id differ");
            let examples = std::mem::take(&mut spec.examples);
            assert!(!examples.is_empty(), "recognizer {name} has no examples");
            let compiled = compile(spec).unwrap();
            for ex in examples {
                let rel = if ex.tsx { "example.tsx" } else { "example.ts" };
                let file = SourceFile::parse(rel, ex.code.clone());
                let found: BTreeSet<String> =
                    matches_in(&compiled, &file).into_iter().map(|(r, _)| r.id.trim_start_matches(&format!("{name}/")).to_string()).collect();
                let expected: BTreeSet<String> = ex.matches.iter().cloned().collect();
                assert_eq!(found, expected, "recognizer {name}, example:\n{}", ex.code);
            }
        }
    }
}
