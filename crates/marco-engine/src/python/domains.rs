//! Python state domains. Two kinds:
//!
//! - An enum (`Enum`, `StrEnum`, Django `TextChoices`, or a project class
//!   built on one) with two or more members. Its states are the member names,
//!   and its holders are class fields typed with it, or defaulted to one of
//!   its members (`status = Column(String, default=TaskStatus.open)`).
//! - A Django field with literal `choices` (`status = CharField(choices=STATUSES)`,
//!   where `STATUSES` pairs strings or class constants with labels). It is the
//!   machine `Model.field` and its states are the stored values.
//!
//! Writes are assignments (`check.status = "paused"`), constructor and
//! `objects.create` keywords (creates), and queryset `.update(status=...)`.
//! The machine of a write is found from the object written (`self`, a typed
//! parameter, a local made from the model), else from the value. The prior
//! state comes from the `if` around the write or an earlier `if ...: raise`
//! or `return` in the same function, including `not in (A, B)` and the
//! complement (`if x.status == A: return` leaves every other state).

use std::collections::HashMap;

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::model::{Domain, Guard, Holder, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

/// Base classes that make a class an enum.
const ENUM_BASES: &[&str] = &["Enum", "StrEnum", "IntEnum", "Flag", "IntFlag", "TextChoices", "IntegerChoices", "Choices"];

pub(super) struct Class<'t> {
    pub fi: usize,
    pub name: String,
    pub bases: Vec<String>,
    /// The bases as written (`workflow.WorkflowAction`), to resolve through module imports.
    pub base_paths: Vec<String>,
    pub body: Node<'t>,
}

/// What a domain is: an enum class, or a field's literal choices on a class.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Enum(usize),
    Choices(usize),
    /// A `str` field named like a state, on this class: its states are what it is set to.
    Open(usize),
}

pub(super) struct Index<'t> {
    pub files: &'t [SourceFile],
    pub classes: Vec<Class<'t>>,
    by_name: HashMap<String, Vec<usize>>,
    /// Module-level assignments: name → (file, value).
    module: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// Module-level functions with a return annotation: name → (file, annotation).
    returns: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// Per file: an imported name → the files it may come from.
    pub imports: Vec<HashMap<String, Import>>,
    /// Per class: its name and its project ancestors' names.
    families: Vec<Vec<String>>,
    lineages: Vec<Vec<usize>>,
}

pub(super) fn last(s: &str) -> &str {
    s.rsplit('.').next().unwrap_or(s)
}

/// The text of a plain string literal (no f-string parts).
pub(super) fn string(n: Node, src: &str) -> Option<String> {
    if n.kind() != "string" {
        return None;
    }
    let mut out = String::new();
    for c in named_children(n) {
        match c.kind() {
            "string_content" => out.push_str(text(c, src)),
            "interpolation" => return None,
            _ => {}
        }
    }
    Some(out)
}

/// The top-level `name = value` assignments of a block or module.
pub(super) fn assignments<'t>(block: Node<'t>) -> Vec<Node<'t>> {
    named_children(block)
        .into_iter()
        .filter(|s| s.kind() == "expression_statement")
        .filter_map(|s| named_children(s).into_iter().next())
        .filter(|a| a.kind() == "assignment")
        .collect()
}

fn unparen(mut n: Node) -> Node {
    while n.kind() == "parenthesized_expression" {
        match named_children(n).first() {
            Some(c) => n = *c,
            None => break,
        }
    }
    n
}

pub(super) fn enclosing<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cur = n.parent();
    while let Some(p) = cur {
        if p.kind() == kind {
            return Some(p);
        }
        cur = p.parent();
    }
    None
}

pub(super) fn name_of<'s>(n: Node, src: &'s str) -> &'s str {
    n.child_by_field_name("name").map(|v| text(v, src)).unwrap_or("")
}

impl<'t> Index<'t> {
    pub fn new(files: &'t [SourceFile]) -> Self {
        let mut classes = Vec::new();
        let mut module: HashMap<String, Vec<(usize, Node<'t>)>> = HashMap::new();
        let mut returns: HashMap<String, Vec<(usize, Node<'t>)>> = HashMap::new();
        for (fi, file) in files.iter().enumerate() {
            let src = file.text.as_str();
            for n in named_children(file.tree_root()) {
                let def = if n.kind() == "decorated_definition" { n.child_by_field_name("definition") } else { Some(n) };
                if let Some(def) = def.filter(|d| d.kind() == "function_definition")
                    && let Some(ty) = def.child_by_field_name("return_type")
                {
                    returns.entry(name_of(def, src).to_string()).or_default().push((fi, ty));
                }
            }
            for a in assignments(file.tree_root()) {
                if let (Some(l), Some(r)) = (a.child_by_field_name("left"), a.child_by_field_name("right"))
                    && l.kind() == "identifier"
                {
                    module.entry(text(l, src).to_string()).or_default().push((fi, r));
                }
            }
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "class_definition" {
                    return;
                }
                let Some(body) = n.child_by_field_name("body") else { return };
                let base_paths: Vec<String> = n
                    .child_by_field_name("superclasses")
                    .map(named_children)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|b| b.kind() != "keyword_argument")
                    .map(|b| text(b, src).split('[').next().unwrap_or("").trim().to_string())
                    .collect();
                let bases = base_paths.iter().map(|b| last(b).to_string()).collect();
                classes.push(Class { fi, name: name_of(n, src).to_string(), bases, base_paths, body });
            });
        }
        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, c) in classes.iter().enumerate() {
            by_name.entry(c.name.clone()).or_default().push(i);
        }
        let imports = files.iter().map(|f| imports(f, files)).collect();
        let mut ix = Index { files, classes, by_name, module, returns, imports, families: Vec::new(), lineages: Vec::new() };
        ix.families = (0..ix.classes.len()).map(|c| ix.ancestors(c)).collect();
        ix.lineages = (0..ix.classes.len()).map(|c| ix.resolved_ancestors(c)).collect();
        ix
    }

    /// A class and its project ancestors, nearest first, each base resolved from the file of
    /// the class that names it.
    fn resolved_ancestors(&self, ci: usize) -> Vec<usize> {
        let mut out = vec![ci];
        let mut i = 0;
        while i < out.len() && out.len() < 16 {
            let c = &self.classes[out[i]];
            for b in &c.base_paths {
                if let Some(p) = self.class(b, c.fi)
                    && !out.contains(&p)
                {
                    out.push(p);
                }
            }
            i += 1;
        }
        out
    }

    /// [`Self::resolved_ancestors`], computed once per class.
    pub fn lineage(&self, ci: usize) -> &[usize] {
        &self.lineages[ci]
    }

    pub fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The project class `name` means: the only one, or the one in this file.
    pub fn class(&self, name: &str, fi: usize) -> Option<usize> {
        let found = self.by_name.get(last(name))?;
        match found.as_slice() {
            [c] => Some(*c),
            many => {
                // `workflow.WorkflowAction`: the class in the module `workflow` is imported as.
                if let Some((module, _)) = name.rsplit_once('.')
                    && let Some(imp) = self.imports[fi].get(last(module))
                {
                    let hits: Vec<usize> = many.iter().copied().filter(|c| imp.modules.contains(&self.classes[*c].fi)).collect();
                    if hits.len() == 1 {
                        return Some(hits[0]);
                    }
                }
                many.iter().copied().find(|&c| self.classes[c].fi == fi).or_else(|| {
                    let from = self.imports[fi].get(last(name))?;
                    let hits: Vec<usize> = many.iter().copied().filter(|c| from.files.contains(&self.classes[*c].fi)).collect();
                    (hits.len() == 1).then(|| hits[0])
                })
            }
        }
    }

    pub fn is_enum(&self, ci: usize, depth: usize) -> bool {
        let c = &self.classes[ci];
        depth < 8
            && c.bases.iter().any(|b| ENUM_BASES.contains(&b.as_str()) || self.class(b, c.fi).is_some_and(|p| p != ci && self.is_enum(p, depth + 1)))
    }

    /// The class and its project ancestors, by name.
    pub fn family(&self, ci: usize) -> &[String] {
        &self.families[ci]
    }

    fn ancestors(&self, ci: usize) -> Vec<String> {
        let mut out = vec![self.classes[ci].name.clone()];
        let mut i = 0;
        while i < out.len() && out.len() < 16 {
            if let Some(c) = self.class(&out[i].clone(), self.classes[ci].fi) {
                for b in &self.classes[c].bases {
                    if !out.contains(b) {
                        out.push(b.clone());
                    }
                }
            }
            i += 1;
        }
        out
    }

    /// A string constant: a class attribute (of the class or its ancestors),
    /// else a module-level name in this file, else the one such name anywhere.
    fn constant(&self, fi: usize, class: Option<usize>, name: &str) -> Option<String> {
        if let Some(ci) = class {
            for c in self.family(ci).iter().filter_map(|n| self.class(n, self.classes[ci].fi)) {
                let src = self.src(self.classes[c].fi);
                for a in assignments(self.classes[c].body) {
                    if a.child_by_field_name("left").is_some_and(|l| text(l, src) == name) {
                        return a.child_by_field_name("right").and_then(|r| string(r, src));
                    }
                }
            }
        }
        let found = self.module.get(name)?;
        let here: Vec<&(usize, Node)> = found.iter().filter(|(f, _)| *f == fi).collect();
        let pick = match (here.as_slice(), found.as_slice()) {
            ([one], _) => **one,
            ([], [one]) => *one,
            _ => return None,
        };
        string(pick.1, self.src(pick.0))
    }

    /// The class a module-level function says it returns (`def get(...) -> Order`),
    /// for a function defined in one of `files`.
    fn returned(&self, files: &[usize], name: &str) -> Option<usize> {
        let mut found = self.returns.get(name)?.iter().filter(|(f, _)| files.contains(f)).filter_map(|&(f, ty)| {
            let class = returned_class(text(ty, self.src(f)))?;
            self.class(class, f).filter(|&c| !self.is_enum(c, 0))
        });
        let first = found.next()?;
        found.all(|c| c == first).then_some(first)
    }

    /// The class a project function `name`, called in file `fi` (defined
    /// there or imported), says it returns.
    pub fn returned_by(&self, fi: usize, name: &str) -> Option<usize> {
        match self.imports[fi].get(name) {
            Some(imp) => self.returned(&[vec![fi], imp.files.clone()].concat(), &imp.name),
            None => self.returned(&[fi], name),
        }
    }

    /// The value assigned to `name` in a class body, else at module level.
    fn definition(&self, fi: usize, class: Option<usize>, name: &str) -> Option<(usize, Node<'t>)> {
        if let Some(ci) = class {
            let src = self.src(self.classes[ci].fi);
            for a in assignments(self.classes[ci].body) {
                if a.child_by_field_name("left").is_some_and(|l| text(l, src) == name) {
                    return a.child_by_field_name("right").map(|r| (self.classes[ci].fi, r));
                }
            }
        }
        let found = self.module.get(name)?;
        found.iter().find(|(f, _)| *f == fi).or_else(|| (found.len() == 1).then(|| &found[0])).copied()
    }
}

/// A name a file imports: the files of the module it comes from, the files
/// it is when it is itself a module (`from . import views`), and its own name.
#[derive(Clone, Default)]
pub(super) struct Import {
    pub files: Vec<usize>,
    pub modules: Vec<usize>,
    pub name: String,
}

/// `from .enums import Status`, `from pkg.enums import Status as S`,
/// `from . import views` and `import pkg.views as views`: each name a file
/// imports, and where it may come from.
fn imports(file: &SourceFile, files: &[SourceFile]) -> HashMap<String, Import> {
    let src = file.text.as_str();
    let dir: Vec<&str> = file.rel.split('/').collect();
    let dir = &dir[..dir.len().saturating_sub(1)];
    // The files a dotted module may be: relative to this file's package, or ending a path.
    let find = |dots: usize, rest: &[&str]| -> Vec<usize> {
        let want: String = if dots > 0 {
            let base = &dir[..dir.len().saturating_sub(dots - 1)];
            base.iter().copied().chain(rest.iter().copied()).collect::<Vec<_>>().join("/")
        } else {
            rest.join("/")
        };
        files
            .iter()
            .enumerate()
            .filter(|(_, f)| {
                let path = f.rel.trim_end_matches(".py").trim_end_matches("/__init__");
                !want.is_empty() && (path == want || dots == 0 && path.ends_with(&format!("/{want}")))
            })
            .map(|(i, _)| i)
            .collect()
    };
    let mut out = HashMap::new();
    walk(file.tree_root(), &mut |n| match n.kind() {
        "import_from_statement" => {
            let Some(module) = n.child_by_field_name("module_name").map(|m| text(m, src)) else { return };
            let dots = module.chars().take_while(|c| *c == '.').count();
            let rest: Vec<&str> = module[dots..].split('.').filter(|p| !p.is_empty()).collect();
            let from = find(dots, &rest);
            for name in n.children_by_field_name("name", &mut n.walk()) {
                let (imported, local) = match name.kind() {
                    "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                    _ => (Some(name), Some(name)),
                };
                let (Some(imported), Some(local)) = (imported, local) else { continue };
                let original = text(imported, src);
                let sub: Vec<&str> = rest.iter().copied().chain(original.split('.')).collect();
                let modules = find(dots, &sub);
                if from.is_empty() && modules.is_empty() {
                    continue;
                }
                out.insert(last(text(local, src)).to_string(), Import { files: from.clone(), modules, name: last(original).to_string() });
            }
        }
        "import_statement" => {
            for name in n.children_by_field_name("name", &mut n.walk()) {
                let (dotted, local) = match name.kind() {
                    "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                    _ => (Some(name), Some(name)),
                };
                let (Some(dotted), Some(local)) = (dotted, local) else { continue };
                let parts: Vec<&str> = text(dotted, src).split('.').collect();
                let modules = find(0, &parts);
                if !modules.is_empty() {
                    out.insert(text(local, src).to_string(), Import { files: vec![], modules, name: parts.last().unwrap_or(&"").to_string() });
                }
            }
        }
        _ => {}
    });
    out
}

/// One domain in the making.
struct Machine {
    kind: Kind,
    domain: Domain,
    module: String,
}

/// A field that holds a domain: the class it is declared on, and its name.
struct Held {
    machine: usize,
    class: usize,
    field: String,
}

pub(crate) fn domains(files: &[SourceFile]) -> Vec<Domain> {
    let ix = Index::new(files);
    let mut machines: Vec<Machine> = Vec::new();
    let mut enum_machine: HashMap<usize, usize> = HashMap::new();
    for (ci, c) in ix.classes.iter().enumerate() {
        if !ix.is_enum(ci, 0) {
            continue;
        }
        let src = ix.src(c.fi);
        let values: Vec<String> = assignments(c.body)
            .into_iter()
            .filter_map(|a| a.child_by_field_name("left").filter(|l| l.kind() == "identifier").map(|l| text(l, src).to_string()))
            .filter(|n| !n.starts_with('_'))
            .collect();
        if values.len() < 2 {
            continue;
        }
        enum_machine.insert(ci, machines.len());
        let location = loc(&files[c.fi], c.body.parent().unwrap_or(c.body));
        machines.push(Machine {
            kind: Kind::Enum(ci),
            domain: new_domain(&c.name, Realm::Lang("python"), values, location),
            module: module_of(&files[c.fi].rel),
        });
    }

    // Holders: fields of other classes.
    let mut held: Vec<Held> = Vec::new();
    for (ci, c) in ix.classes.iter().enumerate() {
        if enum_machine.contains_key(&ci) || ix.is_enum(ci, 0) {
            continue;
        }
        let src = ix.src(c.fi);
        for a in assignments(c.body) {
            let Some(l) = a.child_by_field_name("left").filter(|l| l.kind() == "identifier") else { continue };
            let field = text(l, src).to_string();
            if field.starts_with('_') || field.chars().all(|ch| ch.is_ascii_uppercase() || ch == '_' || ch.is_ascii_digit()) {
                continue;
            }
            let right = a.child_by_field_name("right");
            let choices = right.filter(|r| r.kind() == "call").and_then(|r| keyword(r, "choices", src));
            // A literal choices list makes a machine of its own.
            let machine = match choices.and_then(|ch| literal_choices(&ix, c.fi, ci, ch)) {
                Some(values) => {
                    let name = format!("{}.{field}", c.name);
                    machines.push(Machine {
                        kind: Kind::Choices(ci),
                        domain: new_domain(&name, Realm::Lang("python"), values, loc(&files[c.fi], a)),
                        module: module_of(&files[c.fi].rel),
                    });
                    Some(machines.len() - 1)
                }
                None => {
                    // An enum named in the annotation or in the field's call.
                    let mut named: Vec<usize> = Vec::new();
                    let mut look = |n: Node| {
                        walk(n, &mut |x| {
                            if x.kind() == "identifier"
                                && let Some(e) = ix.class(text(x, src), c.fi).and_then(|e| enum_machine.get(&e))
                                && !named.contains(e)
                            {
                                named.push(*e);
                            }
                        })
                    };
                    if let Some(t) = a.child_by_field_name("type") {
                        look(t);
                    }
                    if let Some(r) = right {
                        look(r);
                    }
                    match named.as_slice() {
                        [m] => Some(*m),
                        [] if state_name(&field) && is_str(a, src) => {
                            machines.push(Machine {
                                kind: Kind::Open(ci),
                                domain: new_domain(&format!("{}.{field}", c.name), Realm::Lang("python"), vec![], loc(&files[c.fi], a)),
                                module: module_of(&files[c.fi].rel),
                            });
                            Some(machines.len() - 1)
                        }
                        _ => None,
                    }
                }
            };
            let Some(m) = machine else { continue };
            // The default: `default=` in the field's call, or the value itself.
            let default = right.and_then(|r| {
                // `server_default="open"` (SQLAlchemy) when there is no `default=`.
                let v = if r.kind() == "call" { keyword(r, "default", src).or_else(|| keyword(r, "server_default", src))? } else { r };
                state(&ix, &machines[m], v, c.fi, Some(ci))
            });
            if let Some(v) = &default
                && !machines[m].domain.initial.contains(v)
            {
                machines[m].domain.initial.push(v.clone());
            }
            machines[m].domain.holders.push(Holder {
                owner: c.name.clone(),
                field: field.clone(),
                location: loc(&files[c.fi], a),
                default,
                local: false,
            });
            held.push(Held { machine: m, class: ci, field });
        }
    }
    if held.is_empty() {
        return Vec::new();
    }

    let w = Writes { ix: &ix, machines: &machines, held: &held };
    let mut found: Vec<(usize, Transition)> = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        walk(file.tree_root(), &mut |n| match n.kind() {
            "assignment" => found.extend(w.assignment(fi, n)),
            "keyword_argument" => found.extend(w.keyword(fi, n)),
            _ => {}
        });
    }
    for (m, t) in found {
        let d = &mut machines[m].domain;
        if t.initial {
            for v in &t.to {
                if !d.initial.contains(v) {
                    d.initial.push(v.clone());
                }
            }
        }
        d.transitions.push(t);
    }

    // A `str` field's states are the values it is given and tested against. It
    // is a state only with two values and a write that moves an existing object.
    for m in machines.iter_mut().filter(|m| matches!(m.kind, Kind::Open(_))) {
        let mut values = m.domain.initial.clone();
        for t in &m.domain.transitions {
            for v in t.from.iter().chain(&t.to) {
                if v != "*" && !values.contains(v) {
                    values.push(v.clone());
                }
            }
        }
        m.domain.values = values;
    }
    // Held only; two machines with one name keep apart by module.
    let kept: Vec<Machine> = machines
        .into_iter()
        .filter(|m| !m.domain.holders.is_empty())
        .filter(|m| {
            !matches!(m.kind, Kind::Open(_)) || m.domain.values.len() >= 2 && m.domain.transitions.iter().any(|t| t.kind == WriteKind::Update)
        })
        .collect();
    let mut count: HashMap<String, usize> = HashMap::new();
    for m in &kept {
        *count.entry(m.domain.name.clone()).or_default() += 1;
    }
    kept.into_iter()
        .map(|mut m| {
            if count[&m.domain.name] > 1 {
                m.domain.id = format!("python:{}.{}", m.module, m.domain.name);
            }
            m.domain
        })
        .collect()
}

/// `pkg/orders/models.py` → `pkg.orders.models`
fn module_of(rel: &str) -> String {
    rel.trim_end_matches(".py").replace('/', ".")
}

/// The value of a keyword argument of a call.
pub(super) fn keyword<'t>(call: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
    keyword_arg_named(call, name, src).and_then(|a| a.child_by_field_name("value"))
}

/// The stored values of a literal `choices`: a tuple or list of pairs whose
/// first items are strings or constants, given inline or by name.
fn literal_choices(ix: &Index, fi: usize, ci: usize, ch: Node) -> Option<Vec<String>> {
    let src = ix.src(fi);
    let (vfi, list) = match ch.kind() {
        "identifier" => {
            if ix.class(text(ch, src), fi).is_some() {
                return None;
            }
            ix.definition(fi, Some(ci), text(ch, src))?
        }
        "tuple" | "list" => (fi, ch),
        _ => return None,
    };
    if !matches!(list.kind(), "tuple" | "list") {
        return None;
    }
    let vsrc = ix.src(vfi);
    let mut out = Vec::new();
    for item in named_children(list) {
        let item = unparen(item);
        if !matches!(item.kind(), "tuple" | "list") {
            return None;
        }
        let first = named_children(item).into_iter().next()?;
        let v = string(first, vsrc).or_else(|| (first.kind() == "identifier").then(|| ix.constant(vfi, Some(ci), text(first, vsrc))).flatten())?;
        if !out.contains(&v) {
            out.push(v);
        }
    }
    (out.len() >= 2).then_some(out)
}

/// The state a node names for a machine, if it names one.
fn state(ix: &Index, m: &Machine, n: Node, fi: usize, class: Option<usize>) -> Option<String> {
    let src = ix.src(fi);
    let n = unparen(n);
    let values = &m.domain.values;
    let v = match m.kind {
        // `TaskStatus.open`
        Kind::Enum(ci) => {
            if n.kind() != "attribute" {
                return None;
            }
            let object = n.child_by_field_name("object")?;
            if last(text(object, src)) != ix.classes[ci].name || ix.class(text(object, src), fi) != Some(ci) {
                return None;
            }
            text(n.child_by_field_name("attribute")?, src).to_string()
        }
        // Any word written: a literal or a string constant.
        Kind::Open(owner) => {
            let v = match n.kind() {
                "string" => string(n, src)?,
                "identifier" => ix.constant(fi, class, text(n, src)).or_else(|| ix.constant(fi, Some(owner), text(n, src)))?,
                "attribute" => {
                    let attr = text(n.child_by_field_name("attribute")?, src);
                    let object = n.child_by_field_name("object")?;
                    let on = (object.kind() == "identifier").then(|| ix.class(text(object, src), fi)).flatten();
                    on.and_then(|c| ix.constant(fi, Some(c), attr))?
                }
                _ => return None,
            };
            return word(&v).then_some(v);
        }
        // `"paused"`, `STATUS_DONE`, `self.STATUS_DONE`, `TaskState.STATUS_DONE`
        Kind::Choices(owner) => match n.kind() {
            "string" => string(n, src)?,
            "identifier" => ix.constant(fi, class, text(n, src)).or_else(|| ix.constant(fi, Some(owner), text(n, src)))?,
            "attribute" => {
                let attr = text(n.child_by_field_name("attribute")?, src);
                let object = n.child_by_field_name("object")?;
                let on = (object.kind() == "identifier").then(|| ix.class(text(object, src), fi)).flatten();
                on.and_then(|c| ix.constant(fi, Some(c), attr)).or_else(|| ix.constant(fi, Some(owner), attr))?
            }
            _ => return None,
        },
    };
    values.contains(&v).then_some(v)
}

struct Writes<'a, 't> {
    ix: &'a Index<'t>,
    machines: &'a [Machine],
    held: &'a [Held],
}

/// The field a write sets, the object it is on (`job`, `jobs[id]`; none for a
/// payload or queryset), and the written place's text (`job.status`).
struct Target<'s> {
    field: &'s str,
    object: Option<&'s str>,
    place: Option<&'s str>,
}

/// What a guard says about the state: the states named, whether it says the
/// state is *not* one of them, and whether the `if` body (`then`) and what
/// runs only when it fails (`otherwise`) may rely on it.
struct Test {
    values: Vec<String>,
    negated: bool,
    then: bool,
    otherwise: bool,
}

impl Writes<'_, '_> {
    /// `x.field = value`
    fn assignment(&self, fi: usize, n: Node) -> Option<(usize, Transition)> {
        let src = self.ix.src(fi);
        let left = n.child_by_field_name("left")?;
        let right = n.child_by_field_name("right")?;
        // `job.status = ...`, or `jobs[id]["status"] = ...` on a dict.
        let (field, object, keyed) = match left.kind() {
            "attribute" => (text(left.child_by_field_name("attribute")?, src).to_string(), left.child_by_field_name("object")?, false),
            "subscript" => (string(left.child_by_field_name("subscript")?, src)?, left.child_by_field_name("value")?, true),
            _ => return None,
        };
        let field = field.as_str();
        let func = enclosing(n, "function_definition")?;
        let class = enclosing(func, "class_definition").and_then(|c| self.ix.class(name_of(c, src), fi));
        let receiver = if keyed { None } else { self.receiver(fi, object, func) };
        let h = self.pick(fi, field, receiver, right, class)?;
        let m = &self.machines[self.held[h].machine];
        // A dict has no class to tell its machine: only an enum's member does.
        if keyed && !matches!(m.kind, Kind::Enum(_)) {
            return None;
        }
        let to = self.values(fi, right, m, class, func);
        if to.is_empty() {
            return None;
        }
        let made = !keyed && object.kind() == "identifier" && self.made_here(fi, text(object, src), func, n);
        let init = name_of(func, src) == "__init__" && text(object, src) == "self";
        let creates = made || init;
        // A model instance the function never stores is a stand-in, not a record.
        if made && self.is_model(self.held[h].class) && !self.stored(fi, text(object, src), func) {
            return None;
        }
        let target = Target { field, object: Some(text(object, src)), place: Some(text(left, src)) };
        Some((self.held[h].machine, self.transition(fi, n, func, m, &target, to, creates, class)))
    }

    /// `Model(status=X)`, `Model.objects.create(status=X)`, `...filter(...).update(status=X)`
    fn keyword(&self, fi: usize, n: Node) -> Option<(usize, Transition)> {
        let src = self.ix.src(fi);
        let field = text(n.child_by_field_name("name")?, src);
        let value = n.child_by_field_name("value")?;
        let call = n.parent().filter(|p| p.kind() == "argument_list").and_then(|a| a.parent()).filter(|c| c.kind() == "call")?;
        let function = call.child_by_field_name("function")?;
        let func = enclosing(n, "function_definition")?;
        let class = enclosing(func, "class_definition").and_then(|c| self.ix.class(name_of(c, src), fi));
        let (model, update, chain) = match function.kind() {
            "identifier" => {
                let model = self.ix.class(text(function, src), fi)?;
                // `x = Model(status=...)` that is never stored is a stand-in.
                let stand_in = call
                    .parent()
                    .filter(|p| p.kind() == "assignment")
                    .and_then(|a| a.child_by_field_name("left"))
                    .filter(|l| l.kind() == "identifier")
                    .is_some_and(|l| self.is_model(model) && !self.stored(fi, text(l, src), func));
                if stand_in {
                    return None;
                }
                // `CaseUpdate(status=...)`: a payload that changes a record, not a new one.
                let payload = ["Update", "Patch"].iter().any(|s| self.ix.classes[model].name.ends_with(s));
                (model, payload, None)
            }
            "attribute" => {
                let method = text(function.child_by_field_name("attribute")?, src);
                let object = function.child_by_field_name("object")?;
                let (model, chain) = self.queryset(fi, object, func)?;
                match method {
                    "create" => (model, false, None),
                    "update" => (model, true, Some(chain)),
                    _ => return None,
                }
            }
            _ => return None,
        };
        let family = self.ix.family(model);
        let h = (0..self.held.len()).find(|&h| self.held[h].field == field && family.contains(&self.ix.classes[self.held[h].class].name))?;
        let m = &self.machines[self.held[h].machine];
        let to = self.values(fi, value, m, class, func);
        if to.is_empty() {
            return None;
        }
        let target = Target { field, object: None, place: None };
        let mut t = self.transition(fi, n, func, m, &target, to, !update, class);
        if let Some(chain) = chain {
            // `filter(status=A)` or `exclude(status=A)` earlier in the chain.
            if let Some(from) = self.chain_guard(fi, chain, field, m, class) {
                t.from = from;
                t.from_source = FromSource::Guard;
                t.confidence = Confidence::High;
                t.guards =
                    vec![Guard { caller: None, text: one_line(text(chain, src), 80), about_state: true, location: loc(&self.ix.files[fi], chain) }];
                t.reason = Some("the queryset it updates is filtered on the state".into());
            }
        }
        Some((self.held[h].machine, t))
    }

    /// The model a queryset expression is on (`Check.objects.filter(...)`, or a
    /// local set to one), and the expression itself.
    fn queryset<'t>(&self, fi: usize, n: Node<'t>, func: Node<'t>) -> Option<(usize, Node<'t>)> {
        let src = self.ix.src(fi);
        if n.kind() == "identifier" {
            let value = self.locals(fi, text(n, src), func).into_iter().next()?;
            return self.queryset(fi, value, func).map(|(m, _)| (m, value));
        }
        let mut cur = n;
        loop {
            match cur.kind() {
                "call" => cur = cur.child_by_field_name("function")?,
                "attribute" => {
                    let object = cur.child_by_field_name("object")?;
                    if text(cur.child_by_field_name("attribute")?, src) == "objects" && object.kind() == "identifier" {
                        return self.ix.class(text(object, src), fi).map(|m| (m, n));
                    }
                    cur = object;
                }
                _ => return None,
            }
        }
    }

    /// The prior states a queryset's `filter`/`exclude` on the field allow.
    fn chain_guard(&self, fi: usize, chain: Node, field: &str, m: &Machine, class: Option<usize>) -> Option<Vec<String>> {
        let src = self.ix.src(fi);
        let mut cur = chain;
        while cur.kind() == "call" {
            let function = cur.child_by_field_name("function")?;
            let method = function.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or("");
            if matches!(method, "filter" | "exclude") {
                let values = match (keyword(cur, field, src), keyword(cur, &format!("{field}__in"), src)) {
                    (Some(v), _) => state(self.ix, m, v, fi, class).map(|v| vec![v]),
                    (None, Some(l)) => self.set(fi, l, m, class),
                    _ => None,
                };
                if let Some(v) = values {
                    return if method == "exclude" { complement(m, &v) } else { Some(v) };
                }
            }
            cur = function.child_by_field_name("object")?;
        }
        None
    }

    /// The holder a write to `field` goes to: on the receiver's class, else
    /// on the class the value names (`TaskState.STATUS_X`), else the one whose
    /// machine the value belongs to.
    fn pick(&self, fi: usize, field: &str, receiver: Option<usize>, value: Node, class: Option<usize>) -> Option<usize> {
        let src = self.ix.src(fi);
        let candidates: Vec<usize> = (0..self.held.len()).filter(|&h| self.held[h].field == field).collect();
        if candidates.is_empty() {
            return None;
        }
        let on = |c: usize| -> Vec<usize> {
            let family = self.ix.family(c);
            candidates.iter().copied().filter(|&h| family.contains(&self.ix.classes[self.held[h].class].name)).collect()
        };
        // A receiver of a known class settles it, even when that class has no such field.
        if let Some(r) = receiver {
            let found = on(r);
            return (found.len() == 1).then(|| found[0]);
        }
        let value = unparen(value);
        if value.kind() == "attribute"
            && let Some(o) = value.child_by_field_name("object").filter(|o| o.kind() == "identifier")
            && let Some(c) = self.ix.class(text(o, src), fi)
            && !self.ix.is_enum(c, 0)
        {
            let found = on(c);
            if found.len() == 1 {
                return Some(found[0]);
            }
        }
        let fits: Vec<usize> = candidates
            .into_iter()
            .filter(|&h| {
                let m = &self.machines[self.held[h].machine];
                // A `str` field takes any word: only its own object's class can name it.
                if matches!(m.kind, Kind::Open(_)) {
                    return false;
                }
                state(self.ix, m, value, fi, class).is_some()
                    || matches!(value.kind(), "identifier" | "conditional_expression") && {
                        enclosing(value, "function_definition").is_some_and(|f| !self.values(fi, value, m, class, f).is_empty())
                    }
            })
            .collect();
        // Several fields of one machine (an enum on two models) still name one machine.
        let machine = fits.first().map(|&h| self.held[h].machine)?;
        fits.iter().all(|&h| self.held[h].machine == machine).then(|| fits[0])
    }

    /// The class of the object written: `self`, a parameter annotated with a
    /// class, or a local made from one (`Check(...)`, `Check.objects.get(...)`,
    /// `get_object_or_404(Check, ...)`).
    fn receiver(&self, fi: usize, object: Node, func: Node) -> Option<usize> {
        let src = self.ix.src(fi);
        if object.kind() != "identifier" {
            return None;
        }
        let name = text(object, src);
        if name == "self" {
            return enclosing(func, "class_definition").and_then(|c| self.ix.class(name_of(c, src), fi));
        }
        for p in func.child_by_field_name("parameters").map(named_children).unwrap_or_default() {
            let (pname, ty) = match p.kind() {
                "typed_parameter" => (named_children(p).into_iter().find(|c| c.kind() == "identifier"), p.child_by_field_name("type")),
                "typed_default_parameter" => (p.child_by_field_name("name"), p.child_by_field_name("type")),
                _ => continue,
            };
            if pname.is_some_and(|v| text(v, src) == name)
                && let Some(t) = ty
            {
                return self.ix.class(text(t, src).trim_matches('"'), fi);
            }
        }
        for value in self.locals(fi, name, func) {
            if let Some(c) = self.made_from(fi, value, func) {
                return Some(c);
            }
        }
        None
    }

    /// The class a value is an instance of, when it says: a constructor, a
    /// queryset, or a project function annotated to return the class
    /// (`get_order(...)`, `crud.get_order(...)` for `def get_order(...) -> Order`).
    fn made_from(&self, fi: usize, value: Node, func: Node) -> Option<usize> {
        let src = self.ix.src(fi);
        if value.kind() != "call" {
            return None;
        }
        let function = value.child_by_field_name("function")?;
        match function.kind() {
            "identifier" if text(function, src) == "get_object_or_404" => {
                let first = named_children(value.child_by_field_name("arguments")?).into_iter().next()?;
                self.ix.class(text(first, src), fi)
            }
            "identifier" => {
                let name = text(function, src);
                self.ix.class(name, fi).or_else(|| {
                    // Defined in this file, or imported by name.
                    let mut files = vec![fi];
                    files.extend(self.ix.imports[fi].get(name).map(|i| i.files.clone()).unwrap_or_default());
                    self.ix.returned(&files, name)
                })
            }
            "attribute" => self.queryset(fi, function, func).map(|(m, _)| m).or_else(|| {
                // A function of an imported module.
                let module = function.child_by_field_name("object").filter(|o| o.kind() == "identifier")?;
                let name = function.child_by_field_name("attribute")?;
                let import = self.ix.imports[fi].get(text(module, src))?;
                self.ix.returned(&import.modules, text(name, src))
            }),
            _ => None,
        }
    }

    /// Is `name` a local this function set to a new object before `at`?
    fn made_here(&self, fi: usize, name: &str, func: Node, at: Node) -> bool {
        let src = self.ix.src(fi);
        let mut made = false;
        walk(func, &mut |a| {
            if a.kind() != "assignment" || a.start_byte() >= at.start_byte() {
                return;
            }
            if a.child_by_field_name("left").is_some_and(|l| l.kind() == "identifier" && text(l, src) == name)
                && let Some(r) = a.child_by_field_name("right")
            {
                made = r.kind() == "call"
                    && r.child_by_field_name("function").is_some_and(|f| match f.kind() {
                        // `Order(...)`, `models.Order(...)`, `self.get_class()(...)`
                        "identifier" | "attribute" => last(text(f, src)).chars().next().is_some_and(|c| c.is_ascii_uppercase()),
                        "call" => true,
                        _ => false,
                    });
            }
        });
        made
    }

    /// Is the class a database model (Django's `models.Model`, Flask-SQLAlchemy's `db.Model`)?
    fn is_model(&self, ci: usize) -> bool {
        self.ix.family(ci).iter().any(|b| b == "Model")
    }

    /// Does the function store the object in `name`: `name.save()`, `return name`,
    /// or pass it to a call (`session.add(name)`)? A keyword (`Flip(owner=name)`)
    /// does not count.
    fn stored(&self, fi: usize, name: &str, func: Node) -> bool {
        let src = self.ix.src(fi);
        let mut stored = false;
        walk(func, &mut |n| {
            let is_name = |x: Node| x.kind() == "identifier" && text(x, src) == name;
            stored |= match n.kind() {
                "call" => {
                    n.child_by_field_name("function").is_some_and(|f| {
                        f.kind() == "attribute"
                            && f.child_by_field_name("object").is_some_and(is_name)
                            && f.child_by_field_name("attribute").is_some_and(|a| text(a, src) == "save")
                    }) || n.child_by_field_name("arguments").is_some_and(|a| named_children(a).into_iter().any(is_name))
                }
                "return_statement" | "yield" => named_children(n).into_iter().any(is_name),
                _ => false,
            };
        });
        stored
    }

    /// Every value a function assigns to a local name.
    fn locals<'t>(&self, fi: usize, name: &str, func: Node<'t>) -> Vec<Node<'t>> {
        let src = self.ix.src(fi);
        let mut out = Vec::new();
        walk(func, &mut |a| {
            if a.kind() == "assignment"
                && a.child_by_field_name("left").is_some_and(|l| l.kind() == "identifier" && text(l, src) == name)
                && let Some(r) = a.child_by_field_name("right")
            {
                out.push(r);
            }
        });
        out
    }

    /// The states a written value can be: a state, either side of `A if c else B`,
    /// or a local every assignment of which is one of those.
    fn values(&self, fi: usize, n: Node, m: &Machine, class: Option<usize>, func: Node) -> Vec<String> {
        self.values_at(fi, n, m, class, func, 0)
    }

    fn values_at(&self, fi: usize, n: Node, m: &Machine, class: Option<usize>, func: Node, depth: usize) -> Vec<String> {
        // A local defined through itself (`s = s if c else B`) is not followed forever.
        if depth > 4 {
            return vec![];
        }
        let src = self.ix.src(fi);
        let n = unparen(n);
        if let Some(v) = state(self.ix, m, n, fi, class) {
            return vec![v];
        }
        let mut out: Vec<String> = Vec::new();
        match n.kind() {
            "conditional_expression" => {
                let parts = named_children(n);
                let (Some(a), Some(b)) = (parts.first(), parts.get(2)) else { return vec![] };
                for side in [*a, *b] {
                    let vs = self.values_at(fi, side, m, class, func, depth + 1);
                    if vs.is_empty() {
                        return vec![];
                    }
                    out.extend(vs);
                }
            }
            "identifier" => {
                let assigned = self.locals(fi, text(n, src), func);
                if assigned.is_empty() {
                    return vec![];
                }
                for r in assigned {
                    if r.kind() == "identifier" && text(r, src) == text(n, src) {
                        return vec![];
                    }
                    let vs = match unparen(r).kind() {
                        "conditional_expression" => self.values_at(fi, r, m, class, func, depth + 1),
                        _ => state(self.ix, m, r, fi, class).into_iter().collect(),
                    };
                    if vs.is_empty() {
                        return vec![];
                    }
                    out.extend(vs);
                }
            }
            _ => {}
        }
        out.sort();
        out.dedup();
        out
    }

    /// Is the written place assigned between two points of the function?
    fn rewritten(&self, fi: usize, func: Node, after: usize, before: usize, target: &Target) -> bool {
        let Some(place) = target.place else { return false };
        let src = self.ix.src(fi);
        let mut found = false;
        walk(func, &mut |a| {
            found |= a.kind() == "assignment"
                && a.start_byte() >= after
                && a.start_byte() < before
                && a.child_by_field_name("left").is_some_and(|l| text(l, src) == place);
        });
        found
    }

    /// `(A, B)`, `[A, B]`, `{A, B}` or a constant naming one.
    fn set(&self, fi: usize, n: Node, m: &Machine, class: Option<usize>) -> Option<Vec<String>> {
        let n = unparen(n);
        let items = match n.kind() {
            "tuple" | "list" | "set" => named_children(n),
            _ => return state(self.ix, m, n, fi, class).map(|v| vec![v]),
        };
        let out: Vec<String> = items.iter().filter_map(|i| state(self.ix, m, *i, fi, class)).collect();
        (!out.is_empty() && out.len() == items.len()).then_some(out)
    }

    /// Does `n` read the written field of the written object (`job.status`)?
    fn reads(&self, fi: usize, n: Node, target: &Target) -> bool {
        let src = self.ix.src(fi);
        let n = unparen(n);
        let (key, object) = match n.kind() {
            "attribute" => (n.child_by_field_name("attribute").map(|a| text(a, src).to_string()), n.child_by_field_name("object")),
            "subscript" => (n.child_by_field_name("subscript").and_then(|k| string(k, src)), n.child_by_field_name("value")),
            _ => return false,
        };
        key.as_deref() == Some(target.field) && target.object.is_none_or(|o| object.is_some_and(|x| text(x, src) == o))
    }

    fn tested(&self, fi: usize, cond: Node, target: &Target, m: &Machine, class: Option<usize>) -> Option<Test> {
        let src = self.ix.src(fi);
        let cond = unparen(cond);
        match cond.kind() {
            "not_operator" => {
                let t = self.tested(fi, cond.child_by_field_name("argument")?, target, m, class)?;
                Some(Test { negated: !t.negated, then: t.otherwise, otherwise: t.then, ..t })
            }
            "boolean_operator" => {
                let op = text(cond.child_by_field_name("operator")?, src);
                let l = self.tested(fi, cond.child_by_field_name("left")?, target, m, class);
                let r = self.tested(fi, cond.child_by_field_name("right")?, target, m, class);
                match (op, l, r) {
                    // `A and other`: the body still knows A; failing says nothing.
                    ("and", Some(t), None) | ("and", None, Some(t)) => Some(Test { otherwise: false, ..t }),
                    ("or", Some(t), None) | ("or", None, Some(t)) => Some(Test { then: false, ..t }),
                    ("and", Some(a), Some(b)) if a.negated && b.negated => {
                        Some(Test { values: union(a.values, b.values), negated: true, then: a.then && b.then, otherwise: a.otherwise && b.otherwise })
                    }
                    ("and", Some(a), Some(b)) => {
                        let (p, q) = if a.negated { (b, a) } else { (a, b) };
                        let values: Vec<String> = p
                            .values
                            .into_iter()
                            .filter(|v| !q.negated || !q.values.contains(v))
                            .filter(|v| q.negated || q.values.contains(v))
                            .collect();
                        Some(Test { values, negated: false, then: p.then && q.then, otherwise: false })
                    }
                    ("or", Some(a), Some(b)) if !a.negated && !b.negated => Some(Test {
                        values: union(a.values, b.values),
                        negated: false,
                        then: a.then && b.then,
                        otherwise: a.otherwise && b.otherwise,
                    }),
                    _ => None,
                }
            }
            "comparison_operator" => {
                let parts = named_children(cond);
                let [l, r] = parts.as_slice() else { return None };
                let op: String = src[l.end_byte()..r.start_byte()].split_whitespace().collect::<Vec<_>>().join(" ");
                let (value, flipped) = if self.reads(fi, *l, target) {
                    (*r, false)
                } else if self.reads(fi, *r, target) {
                    (*l, true)
                } else {
                    return None;
                };
                let one = |v: Option<String>| v.map(|v| vec![v]);
                let (values, negated) = match op.as_str() {
                    "==" | "is" => (one(state(self.ix, m, value, fi, class))?, false),
                    "!=" | "is not" => (one(state(self.ix, m, value, fi, class))?, true),
                    "in" if !flipped => (self.set(fi, value, m, class)?, false),
                    "not in" if !flipped => (self.set(fi, value, m, class)?, true),
                    _ => return None,
                };
                Some(Test { values, negated, then: true, otherwise: true })
            }
            _ => None,
        }
    }

    /// The prior states at `write`: from the `if` around it, or an earlier
    /// `if ...: raise/return` in an enclosing block.
    fn guard<'t>(
        &self,
        fi: usize,
        write: Node<'t>,
        func: Node<'t>,
        target: &Target,
        m: &Machine,
        class: Option<usize>,
    ) -> Option<(Vec<String>, Node<'t>)> {
        // A guard read before another write to the same place no longer holds.
        let fresh = |cond: Node| !self.rewritten(fi, func, cond.end_byte(), write.start_byte(), target);
        let mut cur = write;
        while let Some(p) = cur.parent() {
            if p.id() == func.id() {
                break;
            }
            match p.kind() {
                "if_statement" | "elif_clause" if p.child_by_field_name("consequence").is_some_and(|c| c.id() == cur.id()) => {
                    let cond = p.child_by_field_name("condition")?;
                    if let Some(t) = self.tested(fi, cond, target, m, class).filter(|t| t.then && fresh(cond))
                        && let Some(from) = if t.negated { complement(m, &t.values) } else { Some(t.values) }
                    {
                        return Some((from, cond));
                    }
                }
                "else_clause" => {
                    if let Some(i) = p.parent().filter(|i| i.kind() == "if_statement")
                        && named_children(i).iter().filter(|c| c.kind() == "elif_clause").count() == 0
                        && let Some(cond) = i.child_by_field_name("condition")
                        && let Some(t) = self.tested(fi, cond, target, m, class).filter(|t| t.otherwise && fresh(cond))
                        && let Some(from) = if t.negated { Some(t.values) } else { complement(m, &t.values) }
                    {
                        return Some((from, cond));
                    }
                }
                "block" => {
                    let earlier: Vec<Node> = named_children(p).into_iter().take_while(|s| s.end_byte() <= cur.start_byte()).collect();
                    for s in earlier.into_iter().rev() {
                        if s.kind() != "if_statement"
                            || s.child_by_field_name("alternative").is_some()
                            || !s.child_by_field_name("consequence").is_some_and(exits)
                        {
                            continue;
                        }
                        let Some(cond) = s.child_by_field_name("condition") else { continue };
                        if let Some(t) = self.tested(fi, cond, target, m, class).filter(|t| t.otherwise && fresh(cond))
                            && let Some(from) = if t.negated { Some(t.values) } else { complement(m, &t.values) }
                        {
                            return Some((from, cond));
                        }
                    }
                }
                _ => {}
            }
            cur = p;
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn transition(
        &self,
        fi: usize,
        n: Node,
        func: Node,
        m: &Machine,
        target: &Target,
        to: Vec<String>,
        creates: bool,
        class: Option<usize>,
    ) -> Transition {
        let file = &self.ix.files[fi];
        let src = self.ix.src(fi);
        let (from, from_source, guards) = if creates {
            (vec![], FromSource::None, vec![])
        } else {
            match self.guard(fi, n, func, target, m, class) {
                Some((mut from, cond)) => {
                    from.sort();
                    (
                        from,
                        FromSource::Guard,
                        vec![Guard { caller: None, text: one_line(text(cond, src), 80), about_state: true, location: loc(file, cond) }],
                    )
                }
                None => (vec!["*".to_string()], FromSource::Unknown, vec![]),
            }
        };
        let mut statement = n;
        while let Some(p) = statement.parent().filter(|p| !p.kind().ends_with("statement") && p.kind() != "block") {
            statement = p;
        }
        let statement = statement.parent().filter(|p| p.kind().ends_with("statement")).unwrap_or(statement);
        let reason = match from_source {
            FromSource::Guard => format!("the write is guarded by a check of `{}`", target.field),
            FromSource::None => "set when the object is created".to_string(),
            _ => "no check of the state guards this write".to_string(),
        };
        Transition {
            from,
            to,
            initial: creates,
            trigger: name_of(func, src).to_string(),
            owner: crate::syntax::owner_type(func, src),
            kind: if creates { WriteKind::Create } else { WriteKind::Update },
            from_source,
            guards,
            excludes_self_loop: false,
            event: None,
            write: loc(file, n),
            code: one_line(text(statement, src), 100),
            confidence: if from_source == FromSource::Unknown { Confidence::Medium } else { Confidence::High },
            reason: Some(reason),
            rule: None,
        }
    }
}

/// A keyword argument of a call by name.
fn keyword_arg_named<'t>(call: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
    named_children(call.child_by_field_name("arguments")?)
        .into_iter()
        .find(|a| a.kind() == "keyword_argument" && a.child_by_field_name("name").is_some_and(|n| text(n, src) == name))
}

/// Does running this block always leave (`raise`, `return`, `continue`, `break`)?
fn exits(block: Node) -> bool {
    named_children(block)
        .last()
        .is_some_and(|s| matches!(s.kind(), "raise_statement" | "return_statement" | "continue_statement" | "break_statement"))
}

fn union(mut a: Vec<String>, b: Vec<String>) -> Vec<String> {
    for v in b {
        if !a.contains(&v) {
            a.push(v);
        }
    }
    a
}

/// Every state of the machine but these; unknown while a `str` field's states are still being read.
fn complement(m: &Machine, values: &[String]) -> Option<Vec<String>> {
    if matches!(m.kind, Kind::Open(_)) {
        return None;
    }
    Some(m.domain.values.iter().filter(|v| !values.contains(v)).cloned().collect())
}

/// A value that can name a state: a word, not a sentence or a path.
fn word(v: &str) -> bool {
    v.len() <= 40 && v.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// A field name that says it holds a state.
fn state_name(name: &str) -> bool {
    matches!(name, "status" | "state" | "stage" | "phase") || ["_status", "_state", "_stage", "_phase"].iter().any(|s| name.ends_with(s))
}

/// A field declared as text: `x: str`, `Optional[str]`, `str | None`,
/// `Mapped[str]`, `CharField(...)`, `Column(String)` or `Column("name", String(16))`.
fn is_str(a: Node, src: &str) -> bool {
    if let Some(t) = a.child_by_field_name("type") {
        return str_type(&text(t, src).chars().filter(|c| !c.is_whitespace()).collect::<String>());
    }
    let Some(call) = a.child_by_field_name("right").filter(|r| r.kind() == "call") else { return false };
    let function = call.child_by_field_name("function").map(|f| last(text(f, src)).to_string()).unwrap_or_default();
    match function.as_str() {
        "CharField" | "TextField" => true,
        // The type is the first positional argument after an optional column name.
        "Column" | "mapped_column" => call
            .child_by_field_name("arguments")
            .and_then(|args| named_children(args).into_iter().find(|x| !matches!(x.kind(), "keyword_argument" | "string")))
            .is_some_and(|ty| {
                let name = text(ty, src).split('(').next().unwrap_or("");
                matches!(last(name), "String" | "Text" | "Unicode" | "UnicodeText" | "VARCHAR")
            }),
        _ => false,
    }
}

/// Is an annotation a single string, under `Mapped[...]`, `Optional[...]`, `Final[...]` or `| None`?
fn str_type(t: &str) -> bool {
    let t = t.trim_matches('"').trim_matches('\'');
    for wrapper in ["Mapped[", "Optional[", "Final[", "Annotated["] {
        if let Some(inner) = t.strip_prefix(wrapper).and_then(|x| x.strip_suffix(']')) {
            // `Annotated[str, ...]`: the type is the first part.
            let inner = if wrapper == "Annotated[" { top_level(inner, ',').into_iter().next().unwrap_or("") } else { inner };
            return str_type(inner);
        }
    }
    let parts: Vec<&str> = match t.strip_prefix("Union[").and_then(|x| x.strip_suffix(']')) {
        Some(inner) => top_level(inner, ','),
        None => top_level(t, '|'),
    };
    let parts: Vec<&str> = parts.into_iter().filter(|p| *p != "None").collect();
    matches!(parts.as_slice(), ["str"])
}

/// The one class a return annotation names: `Order`, `"Order"`, `models.Order`,
/// `Optional[Order]` or `Order | None`. Anything else (a list, a union of two
/// classes, a builtin) names none.
fn returned_class(t: &str) -> Option<&str> {
    let t = t.trim().trim_matches('"').trim_matches('\'');
    if let Some(inner) = t.strip_prefix("Optional[").and_then(|x| x.strip_suffix(']')) {
        return returned_class(inner);
    }
    let parts: Vec<&str> = match t.strip_prefix("Union[").and_then(|x| x.strip_suffix(']')) {
        Some(inner) => top_level(inner, ','),
        None => top_level(t, '|'),
    };
    let parts: Vec<&str> = parts.into_iter().map(str::trim).filter(|p| *p != "None").collect();
    match parts.as_slice() {
        [one] if one.chars().next().is_some_and(|c| c.is_ascii_uppercase() || c == '_') || one.contains('.') => {
            one.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.').then_some(*one)
        }
        _ => None,
    }
}

/// Split on a separator outside brackets.
fn top_level(s: &str, sep: char) -> Vec<&str> {
    let (mut depth, mut start, mut out) = (0i32, 0, Vec::new());
    for (i, c) in s.char_indices() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}
