//! Configuration a codebase deploys with: docker-compose files, `.env` files,
//! Helm charts, Kubernetes manifests, Dockerfiles, and the package manifests that mark where a
//! service's code starts. Read as text and never run. Every value keeps the
//! line it was set on, so a link resolved through it can show where a URL came
//! from.

use std::collections::{BTreeSet, HashMap};

use ast_grep_core::tree_sitter::LanguageExt;
use ast_grep_language::SupportLang;
use tree_sitter::Node;

use crate::syntax::{named_children, text};

/// A configuration file, by path relative to the workspace root.
pub(crate) struct ConfigFile {
    pub rel: String,
    pub text: String,
}

/// What a configuration file is, from its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Compose,
    Env,
    /// A Helm `Chart.yaml`.
    Chart,
    /// A `values*.yaml`; only read beside a `Chart.yaml`.
    Values,
    Dockerfile,
    /// A package or build manifest: where a module's code starts.
    Manifest,
    /// A Spring Boot `application*.yml` or `.properties` (also `bootstrap*`).
    Spring,
    /// A file in a folder of `src/main/resources`, which a Spring Cloud Config
    /// server may hand to the service it is named after (`shared/orders.yml`).
    Shared,
    /// A `*.conf`, which may be a proxy's (nginx, Apache): its text says.
    Proxy,
    /// Any other YAML file, which may hold Kubernetes objects: its text says
    /// (`kubernetes`).
    Yaml,
}

const MANIFESTS: [&str; 11] = [
    "package.json",
    "pom.xml",
    "build.gradle",
    "build.gradle.kts",
    "pyproject.toml",
    "requirements.txt",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "go.mod",
    "Cargo.toml",
];

pub(crate) fn kind(rel: &str) -> Option<Kind> {
    if !crate::source::is_excluded(rel) {
        return named(rel);
    }
    // A `build` folder may also hold what the project is deployed with (`drop_copies`).
    let outside = rel.split('/').filter(|p| !p.eq_ignore_ascii_case("build")).collect::<Vec<_>>().join("/");
    if crate::source::is_excluded(&outside) {
        return None;
    }
    named(&outside).filter(|k| matches!(k, Kind::Compose | Kind::Env))
}

/// `kind`, for a path that is not excluded.
fn named(rel: &str) -> Option<Kind> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let lower = name.to_ascii_lowercase();
    let yaml = lower.ends_with(".yml") || lower.ends_with(".yaml");
    if yaml && (lower.starts_with("docker-compose") || lower.starts_with("compose")) {
        return Some(Kind::Compose);
    }
    if lower == ".env"
        || lower.starts_with(".env.")
        || matches!(lower.as_str(), "env.template" | "env.example" | "env.sample")
        || (lower.ends_with(".env") && !lower.starts_with('.'))
    {
        return Some(Kind::Env);
    }
    if matches!(name, "Chart.yaml" | "Chart.yml") {
        return Some(Kind::Chart);
    }
    if yaml && lower.starts_with("values") {
        return Some(Kind::Values);
    }
    if lower == "dockerfile" || lower.starts_with("dockerfile.") || lower.ends_with(".dockerfile") {
        return Some(Kind::Dockerfile);
    }
    if [".conf", ".conf.template", ".conf.tmpl"].iter().any(|e| lower.ends_with(e)) {
        return Some(Kind::Proxy);
    }
    if MANIFESTS.contains(&name) {
        return Some(Kind::Manifest);
    }
    if spring_profile(rel).is_some() && !rel.split('/').any(|p| p == "test" || p.starts_with("test-") || p.ends_with("Test")) {
        return Some(Kind::Spring);
    }
    if (yaml || lower.ends_with(".properties"))
        && !lower.starts_with("messages")
        && let Some((_, inside)) = rel.split_once("src/main/resources/")
        && inside.contains('/')
        && !["i18n/", "static/", "templates/"].iter().any(|w| inside.contains(w))
        // Migrations, wherever the path says so.
        && !["changelog", "liquibase", "migration", "flyway"].iter().any(|w| rel.to_ascii_lowercase().contains(w))
    {
        return Some(Kind::Shared);
    }
    let test = rel.split('/').any(|p| p == "test" || p == "testdata");
    (yaml && !test && !rel.contains("src/main/resources/") && lower != "pnpm-lock.yaml").then_some(Kind::Yaml)
}

/// Leave out what a build put in its `build` folder. The compose files of a folder
/// there are written by hand, unless one may be a copy: a file of its name outside
/// declares one of its services. An `.env` file there is only read when it is in
/// or under the folder of such compose files, or one of them names it.
pub(crate) fn drop_copies(files: &mut Vec<ConfigFile>) {
    let output = |f: &ConfigFile| crate::source::is_excluded(&f.rel);
    if !files.iter().any(output) {
        return;
    }
    let name = |f: &ConfigFile| f.rel.rsplit('/').next().unwrap_or_default().to_string();
    let services = |f: &ConfigFile| -> BTreeSet<String> {
        yaml(&f.text).iter().filter_map(|doc| doc.get("services")).flat_map(Yaml::entries).map(|(k, _)| k.clone()).collect()
    };
    let (inside, outside): (Vec<&ConfigFile>, Vec<&ConfigFile>) =
        files.iter().filter(|f| kind(&f.rel) == Some(Kind::Compose)).partition(|f| output(f));
    let copied: BTreeSet<&str> =
        inside.iter().filter(|f| outside.iter().any(|o| name(o) == name(f) && !services(o).is_disjoint(&services(f)))).map(|f| dir(&f.rel)).collect();
    let kept: Vec<&ConfigFile> = inside.into_iter().filter(|f| !copied.contains(dir(&f.rel)) && !kubernetes(&f.text)).collect();
    let folders: BTreeSet<String> = kept.iter().map(|f| format!("{}/", dir(&f.rel))).collect();
    let mut wanted: BTreeSet<String> = kept.iter().map(|f| f.rel.clone()).collect();
    for f in &kept {
        for doc in yaml(&f.text) {
            for (_, service) in doc.get("services").map(Yaml::entries).unwrap_or_default() {
                wanted.extend(env_files(service).into_iter().filter_map(|path| join(dir(&f.rel), path)));
            }
        }
    }
    files.retain(|f| {
        let env = || kind(&f.rel) == Some(Kind::Env) && folders.iter().any(|d| f.rel.starts_with(d));
        !output(f) || wanted.contains(&f.rel) || env()
    });
}

/// The files a compose service's `env_file` names, as written.
pub(crate) fn env_files(service: &Yaml) -> Vec<&str> {
    let Some(named) = service.get("env_file") else { return Vec::new() };
    let list = if named.str().is_some() { std::slice::from_ref(named) } else { named.items() };
    list.iter().filter_map(|f| f.str().or_else(|| f.get("path").and_then(Yaml::str))).collect()
}

/// Does a YAML file hold Kubernetes objects? A Helm template does not until it is
/// rendered; an alert with `{{ $labels.pod }}` in its text is none.
pub(crate) fn kubernetes(text: &str) -> bool {
    let has = |key: &str| text.lines().any(|l| l.trim_start_matches(['-', ' ']).starts_with(key));
    let helm = [".Values", ".Release", ".Chart", "include "];
    let template = text.lines().any(|l| {
        // An alert's text quotes `{{ template "title" . }}`; a chart fills a value with it.
        let word = |t: &str| t.trim_start_matches('-').trim_start().to_string();
        l.match_indices("{{").any(|(i, _)| {
            let tag = l[i + 2..].split("}}").next().unwrap_or_default();
            let bare = l[..i].trim_end().ends_with(':') && word(tag).starts_with("template ");
            helm.iter().any(|h| tag.contains(h)) || bare || (i == 0 && word(tag).starts_with("define "))
        })
    });
    has("apiVersion:") && has("kind:") && !template
}

/// The folders Spring Cloud Config servers in the workspace serve from their
/// classpath (`search-locations: classpath:/shared`), each with the file that
/// says so. `files` are (path, text).
pub(crate) fn served_folders<'a>(files: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<(String, &'a str)> {
    let mut out: Vec<(String, &str)> = Vec::new();
    for (rel, text) in files.filter(|(rel, text)| text.contains("classpath:") && kind(rel) == Some(Kind::Spring)) {
        let Some(at) = rel.find("src/main/resources/").map(|i| i + "src/main/resources".len()) else { continue };
        for p in spring_properties(rel, text) {
            let key = p.key.replace(['-', '_'], "").to_ascii_lowercase();
            if !key.starts_with("spring.cloud.config.server.native.searchlocations") {
                continue;
            }
            for place in p.value.split(',') {
                let folder = place.trim().strip_prefix("classpath:").and_then(|f| join(&rel[..at], f.trim_matches('/')));
                // The root of the classpath holds the server's own configuration.
                if let Some(f) = folder.filter(|f| f.len() > at && !out.iter().any(|(o, _)| o == f)) {
                    out.push((f, rel));
                }
            }
        }
    }
    out
}

/// The application and profile a served file's name stands for: `orders`, or
/// `orders-docker` when `docker` is one of the `profiles`. `known` names are
/// applications whatever they end in.
pub(crate) fn application<'s>(stem: &'s str, known: impl Fn(&str) -> bool, profiles: &BTreeSet<String>) -> (&'s str, &'s str) {
    if let Some(profile) = stem.strip_prefix("application-") {
        return ("application", profile);
    }
    if known(stem) {
        return (stem, "");
    }
    let mut parts = stem.match_indices('-').map(|(i, _)| (&stem[..i], &stem[i + 1..]));
    parts.find(|(name, profile)| !name.is_empty() && profiles.contains(*profile)).unwrap_or((stem, ""))
}

/// Is this a Maven or Gradle build file?
pub(crate) fn jvm_build(rel: &str) -> bool {
    matches!(rel.rsplit('/').next(), Some("pom.xml" | "build.gradle" | "build.gradle.kts"))
}

/// Gradle, Java or Kotlin code without its comments, every line kept. Quoted text is no comment
/// (`"**/*.java"`).
pub(crate) fn uncommented(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (quote, c, chars.peek()) {
            (None, '/', Some('*')) => {
                chars.next();
                let mut star = false;
                for c in chars.by_ref() {
                    if star && c == '/' {
                        break;
                    }
                    star = c == '*';
                    if c == '\n' {
                        out.push(c);
                    }
                }
                continue;
            }
            (None, '/', Some('/')) => {
                while chars.next_if(|c| *c != '\n').is_some() {}
                continue;
            }
            (None, '"' | '\'', _) => {
                // `"""` runs over lines, to the next `"""`.
                let mut rest = chars.clone();
                if rest.next() == Some(c) && rest.next() == Some(c) {
                    let mut run = 0;
                    out.push(c);
                    chars.nth(1);
                    for q in chars.by_ref() {
                        out.push(q);
                        run = if q == c { run + 1 } else { 0 };
                        if run == 3 {
                            break;
                        }
                    }
                    continue;
                }
                quote = Some(c);
            }
            (Some(_), '\\', Some(_)) => {
                out.push(c);
                out.extend(chars.next());
                continue;
            }
            (Some(q), _, _) if c == q || c == '\n' => quote = None,
            _ => {}
        }
        out.push(c);
    }
    out
}

/// The libraries a Maven or Gradle build file declares, by artifact name, each
/// with its line. Commented ones, managed versions, and what
/// tests and build plugins use are left out.
pub(crate) fn libraries(rel: &str, text: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    if rel.ends_with("pom.xml") {
        // Blank a region but keep its lines.
        let mut text = text.to_string();
        for (open, close) in
            [("<!--", "-->"), ("<dependencyManagement>", "</dependencyManagement>"), ("<exclusions>", "</exclusions>"), ("<build>", "</build>")]
        {
            while let Some(i) = text.find(open) {
                let end = text[i..].find(close).map_or(text.len(), |e| i + e + close.len());
                let blank: String = text[i..end].chars().filter(|c| *c == '\n').collect();
                text.replace_range(i..end, &blank);
            }
        }
        for (i, _) in text.match_indices("<dependency>") {
            let body = &text[i..text[i..].find("</dependency>").map_or(text.len(), |e| i + e)];
            if body.contains("<scope>test</scope>") {
                continue;
            }
            let Some((before, rest)) = body.split_once("<artifactId>") else { continue };
            let Some((name, _)) = rest.split_once("</artifactId>") else { continue };
            let line = text[..i + before.len()].matches('\n').count() + 1;
            out.push((name.trim().to_string(), line));
        }
    } else if jvm_build(rel) {
        for (n, line) in uncommented(text).lines().enumerate() {
            let line = line.trim();
            let word = line.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
            if !matches!(word, "compile" | "implementation" | "api" | "runtime" | "runtimeOnly") {
                continue;
            }
            // `implementation("group:artifact:version")`
            let quoted = line.split(['"', '\'']).nth(1).unwrap_or_default();
            // Not `project(":module")`.
            if let Some(name) = quoted.split(':').nth(1).filter(|_| !quoted.starts_with(':')) {
                out.push((name.to_string(), n + 1));
            }
        }
    }
    out
}

/// The Spring profiles a workspace uses: the usual names, and those its
/// `application-<profile>` files are for.
pub(crate) fn profiles<'a>(files: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let usual =
        ["default", "dev", "development", "docker", "k8s", "kubernetes", "local", "prod", "production", "qa", "stage", "staging", "test", "uat"];
    let named = files.filter_map(spring_profile).filter(|p| !p.is_empty());
    usual.into_iter().chain(named).map(str::to_string).collect()
}

/// A file's name without its folder and extension.
pub(crate) fn stem(rel: &str) -> &str {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

/// For a Spring Boot configuration file, the profile it is for: `""` for
/// `application.yml`, `docker` for `application-docker.properties`.
pub(crate) fn spring_profile(rel: &str) -> Option<&str> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let stem = [".yml", ".yaml", ".properties"].iter().find_map(|e| name.strip_suffix(e))?;
    ["application", "bootstrap"].iter().find_map(|b| match stem.strip_prefix(b)? {
        "" => Some(""),
        rest => rest.strip_prefix('-').filter(|p| !p.is_empty()),
    })
}

/// Hidden files worth reading: `.env` and its variants. Other hidden files and
/// folders are not walked.
pub(crate) fn hidden_wanted(name: &str) -> bool {
    name == ".env" || name.starts_with(".env.")
}

/// The folder a path is in (`""` at the root).
pub(crate) fn dir(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

/// `base` joined with a relative path, `.` and `..` resolved. `None` when the
/// path leaves the workspace or is absolute.
pub(crate) fn join(base: &str, path: &str) -> Option<String> {
    if path.starts_with('/') || path.contains("://") {
        return None;
    }
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for p in path.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(p),
        }
    }
    Some(parts.join("/"))
}

// YAML ------------------------------------------------------------------------

/// A YAML value with the line and column (1-based) it starts at.
#[derive(Clone, Debug, Default)]
pub(crate) struct Yaml {
    pub line: usize,
    pub column: usize,
    pub value: Value,
}

#[derive(Clone, Debug, Default)]
pub(crate) enum Value {
    Map(Vec<(String, Yaml)>),
    List(Vec<Yaml>),
    Str(String),
    #[default]
    Null,
}

impl Yaml {
    pub fn get(&self, key: &str) -> Option<&Yaml> {
        match &self.value {
            Value::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match &self.value {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn entries(&self) -> &[(String, Yaml)] {
        match &self.value {
            Value::Map(entries) => entries,
            _ => &[],
        }
    }

    pub fn items(&self) -> &[Yaml] {
        match &self.value {
            Value::List(items) => items,
            _ => &[],
        }
    }
}

/// The documents of a YAML file. Anchors, aliases and `<<` merge keys are
/// followed; tags are ignored.
pub(crate) fn yaml(src: &str) -> Vec<Yaml> {
    let grep = SupportLang::Yaml.ast_grep(src);
    let root = grep.root().get_inner_node();
    let mut anchors = HashMap::new();
    named_children(root)
        .into_iter()
        .filter(|d| d.kind() == "document")
        .filter_map(|d| named_children(d).into_iter().find(|c| matches!(c.kind(), "block_node" | "flow_node")))
        .map(|n| convert(n, src, &mut anchors, 0))
        .collect()
}

fn at(n: Node, value: Value) -> Yaml {
    let p = n.start_position();
    Yaml { line: p.row + 1, column: p.column + 1, value }
}

fn convert(n: Node, src: &str, anchors: &mut HashMap<String, Yaml>, depth: usize) -> Yaml {
    if depth > 64 {
        return at(n, Value::Null);
    }
    match n.kind() {
        "block_node" | "flow_node" => {
            let mut anchor = None;
            let mut out = at(n, Value::Null);
            for c in named_children(n) {
                match c.kind() {
                    "anchor" => anchor = c.named_child(0).map(|a| text(a, src).to_string()),
                    "tag" => {}
                    _ => out = convert(c, src, anchors, depth + 1),
                }
            }
            if let Some(a) = anchor {
                anchors.insert(a, out.clone());
            }
            out
        }
        "alias" => {
            let name = n.named_child(0).map(|a| text(a, src)).unwrap_or("");
            anchors
                .get(name)
                .cloned()
                .map(|mut v| {
                    let p = n.start_position();
                    (v.line, v.column) = (p.row + 1, p.column + 1);
                    v
                })
                .unwrap_or_else(|| at(n, Value::Null))
        }
        "block_mapping" | "flow_mapping" => {
            let mut entries: Vec<(String, Yaml)> = Vec::new();
            let mut merged: Vec<(String, Yaml)> = Vec::new();
            for pair in named_children(n).into_iter().filter(|p| matches!(p.kind(), "block_mapping_pair" | "flow_pair")) {
                let Some(key) = pair.child_by_field_name("key") else { continue };
                let key = match convert(key, src, anchors, depth + 1).value {
                    Value::Str(s) => s,
                    _ => continue,
                };
                let value = match pair.child_by_field_name("value") {
                    Some(v) => convert(v, src, anchors, depth + 1),
                    None => at(pair, Value::Null),
                };
                if key == "<<" {
                    let maps = match &value.value {
                        Value::List(items) => items.clone(),
                        _ => vec![value],
                    };
                    for m in maps {
                        merged.extend(m.entries().iter().cloned());
                    }
                } else {
                    entries.retain(|(k, _)| *k != key);
                    entries.push((key, value));
                }
            }
            // Keys the mapping sets itself win over merged ones; earlier merges win over later.
            for (k, v) in merged {
                if !entries.iter().any(|(e, _)| *e == k) {
                    entries.push((k, v));
                }
            }
            at(n, Value::Map(entries))
        }
        "block_sequence" => at(
            n,
            Value::List(
                named_children(n)
                    .into_iter()
                    .filter(|i| i.kind() == "block_sequence_item")
                    .filter_map(|i| i.named_child(0))
                    .map(|v| convert(v, src, anchors, depth + 1))
                    .collect(),
            ),
        ),
        "flow_sequence" => at(
            n,
            Value::List(named_children(n).into_iter().filter(|i| i.kind() == "flow_node").map(|v| convert(v, src, anchors, depth + 1)).collect()),
        ),
        "plain_scalar" => match n.named_child(0) {
            Some(c) if c.kind() == "null_scalar" => at(n, Value::Null),
            _ => at(n, Value::Str(text(n, src).trim().to_string())),
        },
        "double_quote_scalar" => {
            let raw = text(n, src);
            let s = serde_json::from_str::<String>(raw).unwrap_or_else(|_| raw.trim_matches('"').to_string());
            at(n, Value::Str(s))
        }
        "single_quote_scalar" => {
            let raw = text(n, src);
            at(n, Value::Str(raw[1..raw.len().saturating_sub(1).max(1)].replace("''", "'")))
        }
        "block_scalar" => at(n, Value::Str(block_scalar(text(n, src)))),
        _ => at(n, Value::Null),
    }
}

/// A `|` or `>` block: its lines dedented; folded blocks join lines with spaces.
fn block_scalar(raw: &str) -> String {
    let mut lines = raw.lines();
    let header = lines.next().unwrap_or("");
    let body: Vec<&str> = lines.collect();
    let indent = body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
    let body: Vec<&str> = body.iter().map(|l| l.get(indent..).unwrap_or("")).collect();
    if header.starts_with('>') { body.join(" ").trim().to_string() } else { body.join("\n").trim_end().to_string() }
}

// .env and Dockerfiles --------------------------------------------------------

/// One `KEY=value` setting and the line (1-based) it is on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Line {
    pub key: String,
    pub value: String,
    pub line: usize,
}

/// The settings of a `.env` file: `KEY=value`, `export KEY=value`, quoted
/// values, and `#` comments.
pub(crate) fn dotenv(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let l = raw.trim();
        let l = l.strip_prefix("export ").unwrap_or(l).trim_start();
        if l.starts_with('#') {
            continue;
        }
        let Some((key, value)) = l.split_once('=') else { continue };
        let key = key.trim();
        if !env_name(key) {
            continue;
        }
        out.push(Line { key: key.into(), value: unquote_env(value.trim()), line: i + 1 });
    }
    out
}

/// A plausible environment variable name.
pub(crate) fn env_name(key: &str) -> bool {
    !key.is_empty()
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-')
        && !key.starts_with(|c: char| c.is_ascii_digit())
}

fn unquote_env(v: &str) -> String {
    for q in ['"', '\''] {
        if let Some(rest) = v.strip_prefix(q)
            && let Some(end) = rest.find(q)
        {
            return rest[..end].to_string();
        }
    }
    // An unquoted value ends at a comment.
    match v.find(" #") {
        Some(i) => v[..i].trim_end().to_string(),
        None => v.to_string(),
    }
}

/// `ENV` settings in a Dockerfile: `ENV KEY=value OTHER=x` and the older
/// `ENV KEY value`.
pub(crate) fn dockerfile_env(src: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for (i, raw) in src.lines().enumerate() {
        let l = raw.trim();
        let Some(rest) = l.strip_prefix("ENV ").or_else(|| l.strip_prefix("env ")) else { continue };
        let rest = rest.trim().trim_end_matches('\\').trim();
        if rest.contains('=') {
            for word in split_words(rest) {
                if let Some((k, v)) = word.split_once('=')
                    && env_name(k)
                {
                    out.push(Line { key: k.into(), value: v.into(), line: i + 1 });
                }
            }
        } else if let Some((k, v)) = rest.split_once(char::is_whitespace)
            && env_name(k)
        {
            out.push(Line { key: k.into(), value: unquote_env(v.trim()), line: i + 1 });
        }
    }
    out
}

/// Words separated by spaces, with double or single quotes kept together and removed.
fn split_words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    for c in s.chars() {
        match (quote, c) {
            (None, '"' | '\'') => quote = Some(c),
            (Some(q), c) if c == q => quote = None,
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

// Spring Boot ------------------------------------------------------------------

/// A property a Spring configuration file sets: its key in dotted form
/// (`orders.base-url`, `clients[0].url`), its value, the line it is on, and
/// the profile the file or YAML document is for (`""` for every profile).
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Property {
    pub key: String,
    pub value: String,
    pub line: usize,
    pub profile: String,
}

/// The properties of an `application*.yml` or `application*.properties`.
pub(crate) fn spring_properties(rel: &str, src: &str) -> Vec<Property> {
    let file_profile = spring_profile(rel).unwrap_or("").to_string();
    let mut out = Vec::new();
    if rel.ends_with(".properties") {
        for (key, value, line) in java_properties(src) {
            out.push(Property { key, value, line, profile: file_profile.clone() });
        }
        return out;
    }
    for doc in yaml(src) {
        let mut flat = Vec::new();
        flatten(&doc, String::new(), &mut flat, 0);
        // `spring.config.activate.on-profile: docker` (or the older `spring.profiles`) scopes a document.
        let profile = flat
            .iter()
            .find(|(k, _, _)| k == "spring.config.activate.on-profile" || k == "spring.profiles")
            .map(|(_, v, _)| v.clone())
            .unwrap_or_else(|| file_profile.clone());
        for (key, value, line) in flat {
            out.push(Property { key, value, line, profile: profile.clone() });
        }
    }
    out
}

fn flatten(y: &Yaml, prefix: String, out: &mut Vec<(String, String, usize)>, depth: usize) {
    if depth > 32 {
        return;
    }
    match &y.value {
        Value::Map(entries) => {
            for (k, v) in entries {
                let key = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                flatten(v, key, out, depth + 1);
            }
        }
        Value::List(items) => {
            for (i, v) in items.iter().enumerate() {
                flatten(v, format!("{prefix}[{i}]"), out, depth + 1);
            }
        }
        Value::Str(s) if !prefix.is_empty() => out.push((prefix, s.clone(), y.line)),
        _ => {}
    }
}

/// `key=value`, `key: value` and `key value` lines, with `#` and `!` comments,
/// `\` continuations and escapes.
fn java_properties(src: &str) -> Vec<(String, String, usize)> {
    let mut out = Vec::new();
    let mut lines = src.lines().enumerate();
    while let Some((i, raw)) = lines.next() {
        let mut l = raw.trim_start().to_string();
        if l.is_empty() || l.starts_with('#') || l.starts_with('!') {
            continue;
        }
        while l.ends_with('\\') && !l.ends_with("\\\\") {
            l.pop();
            match lines.next() {
                Some((_, next)) => l.push_str(next.trim_start()),
                None => break,
            }
        }
        let split = l.char_indices().find(|&(j, c)| matches!(c, '=' | ':' | ' ' | '\t') && !l[..j].ends_with('\\'));
        let (key, value) = match split {
            Some((j, _)) => {
                let rest = l[j..].trim_start_matches([' ', '\t']);
                let rest = rest.strip_prefix(['=', ':']).unwrap_or(rest);
                (&l[..j], rest.trim_start())
            }
            None => (l.as_str(), ""),
        };
        let unescape = |s: &str| s.replace("\\:", ":").replace("\\=", "=").replace("\\ ", " ");
        out.push((unescape(key), unescape(value.trim_end()), i + 1));
    }
    out
}

/// The environment variable Spring's relaxed binding reads for a property:
/// `orders.base-url` → `ORDERS_BASEURL`, `clients[0].url` → `CLIENTS_0_URL`.
pub(crate) fn spring_env_name(key: &str) -> String {
    key.replace(['.', '['], "_").replace([']', '-'], "").to_ascii_uppercase()
}

/// Spring placeholders: `${name}` and `${name:default}`, nested ones too,
/// looked up with `lookup`. A name with no value and no default is left as written.
pub(crate) fn spring_interpolate(value: &str, lookup: &mut dyn FnMut(&str) -> Option<String>, depth: usize) -> String {
    if depth > 8 {
        return value.to_string();
    }
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let body = &rest[i + 2..];
        // The matching brace, past any nested `${...}` in a default.
        let mut level = 1;
        let mut end = None;
        let bytes = body.as_bytes();
        let mut j = 0;
        while j < bytes.len() {
            if bytes[j] == b'$' && bytes.get(j + 1) == Some(&b'{') {
                level += 1;
                j += 1;
            } else if bytes[j] == b'}' {
                level -= 1;
                if level == 0 {
                    end = Some(j);
                    break;
                }
            }
            j += 1;
        }
        let Some(end) = end else {
            out.push_str(&rest[i..]);
            return out;
        };
        let inner = &body[..end];
        let (name, default) = match inner.split_once(':') {
            Some((n, d)) => (n.trim(), Some(d)),
            None => (inner.trim(), None),
        };
        match lookup(name) {
            Some(v) => out.push_str(&spring_interpolate(&v, lookup, depth + 1)),
            None => match default {
                Some(d) => out.push_str(&spring_interpolate(d, lookup, depth + 1)),
                None => out.push_str(&format!("${{{inner}}}")),
            },
        }
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Compose-style interpolation: `${VAR}`, `${VAR:-default}`, `${VAR-default}`
/// and `$VAR`, looked up with `lookup`. A variable with no value and no
/// default is left as written.
pub(crate) fn interpolate(value: &str, lookup: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(stripped) = after.strip_prefix('$') {
            out.push('$');
            rest = stripped;
        } else if let Some(body) = after.strip_prefix('{')
            && let Some(end) = closing(body)
        {
            let inner = &body[..end];
            let (name, default) = match inner.find([':', '-', '?']) {
                Some(j) => {
                    let d = inner[j..].trim_start_matches(':');
                    (&inner[..j], d.strip_prefix('-'))
                }
                None => (inner, None),
            };
            // A default can hold variables of its own: `${URL:-http://${HOST:-db}}`.
            match lookup(name).or_else(|| default.map(|d| interpolate(d, lookup))) {
                Some(v) => out.push_str(&v),
                None => out.push_str(&format!("${{{inner}}}")),
            }
            rest = &body[end + 1..];
        } else {
            let len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
            if len == 0 {
                out.push('$');
            } else {
                match lookup(&after[..len]) {
                    Some(v) => out.push_str(&v),
                    None => out.push_str(&rest[i..i + 1 + len]),
                }
            }
            rest = &after[len..];
        }
    }
    out.push_str(rest);
    out
}

/// Where the `}` that closes a `${` is, past any nested `${…}`.
fn closing(body: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in body.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some(i),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_files_declare_libraries() {
        let pom = "<project>\n<artifactId>self</artifactId>\n<!-- <dependency><artifactId>old</artifactId></dependency>\n-->\n<dependencyManagement><dependencies><dependency><artifactId>managed</artifactId></dependency></dependencies></dependencyManagement>\n<dependencies>\n<dependency>\n<groupId>g</groupId>\n<artifactId>used</artifactId>\n<exclusions><exclusion><artifactId>left-out</artifactId></exclusion></exclusions>\n</dependency>\n<dependency><artifactId>checks</artifactId><scope>test</scope></dependency>\n</dependencies>\n<build><plugins><plugin><dependencies><dependency><artifactId>tool</artifactId></dependency></dependencies></plugin></plugins></build></project>";
        assert_eq!(libraries("a/pom.xml", pom), [("used".to_string(), 9)]);
        let gradle = "bootJar { requiresUnpack = ['g:unpacked'] }\ndependencies { exclude '**/*.x'\n  compile 'g:one:1'\n  implementation(\"g:two\")\n  testImplementation 'g:three'\n  // api 'g:four'\n  implementation project(':five')\n  /*\n  api 'g:six'\n  */\n  /* mq */ api 'g:seven' // it's needed\n  foo { /* off:\n  api 'g:eight'\n */ }\n  api 'g:nine'\n}";
        assert_eq!(
            libraries("build.gradle", gradle),
            [("one".to_string(), 3), ("two".to_string(), 4), ("seven".to_string(), 11), ("nine".to_string(), 15)]
        );
        let text = "description = \"\"\"\n reads src/*\n\"\"\"\ndependencies {\n  api 'g:a'\n  api('g:b') { because '' }\n  api 'g:c'\n}";
        let names: Vec<String> = libraries("build.gradle", text).into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["a", "b", "c"]);
        // Malformed: no panic, nothing made up.
        for text in ["<!-- <dependency>", "<dependency><artifactId>é", "<dependency>\r\n</dependency>", "<build>"] {
            assert!(libraries("pom.xml", text).is_empty());
        }
        assert!(libraries("package.json", "{}").is_empty());
    }

    #[test]
    fn yaml_follows_anchors_merges_and_both_styles() {
        let src = "x-env: &env\n  A: \"1\"\n  B: two\nservices:\n  web:\n    <<: *env\n    B: three\n    build: ./web\n    environment:\n      - KEY=v\n      - 'Q=it''s'\n    ports: [\"8000:80\", 9000]\n    labels: {a: b, \"c\": d}\n    empty:\n    cmd: >\n      folded\n      text\n";
        let doc = &yaml(src)[0];
        let web = doc.get("services").and_then(|s| s.get("web")).unwrap();
        assert_eq!(web.get("A").and_then(Yaml::str), Some("1"));
        assert_eq!(web.get("B").and_then(Yaml::str), Some("three"));
        assert_eq!(web.get("build").and_then(Yaml::str), Some("./web"));
        let env: Vec<&str> = web.get("environment").unwrap().items().iter().filter_map(Yaml::str).collect();
        assert_eq!(env, ["KEY=v", "Q=it's"]);
        assert_eq!(web.get("environment").unwrap().items()[0].line, 10);
        let ports: Vec<&str> = web.get("ports").unwrap().items().iter().filter_map(Yaml::str).collect();
        assert_eq!(ports, ["8000:80", "9000"]);
        assert_eq!(web.get("labels").and_then(|l| l.get("c")).and_then(Yaml::str), Some("d"));
        assert!(matches!(web.get("empty").unwrap().value, Value::Null));
        assert_eq!(web.get("cmd").and_then(Yaml::str), Some("folded text"));
    }

    #[test]
    fn dotenv_and_dockerfile_settings() {
        let env = dotenv("# c\nexport API_URL=http://api:8000 # note\nQUOTED=\"a # b\"\nnot a line\n1BAD=x\nEMPTY=\n");
        let keys: Vec<(&str, &str, usize)> = env.iter().map(|l| (l.key.as_str(), l.value.as_str(), l.line)).collect();
        assert_eq!(keys, [("API_URL", "http://api:8000", 2), ("QUOTED", "a # b", 3), ("EMPTY", "", 6)]);
        let docker = dockerfile_env("FROM x\nENV A=1 B=\"two words\"\nENV OLD value here\n");
        let keys: Vec<(&str, &str)> = docker.iter().map(|l| (l.key.as_str(), l.value.as_str())).collect();
        assert_eq!(keys, [("A", "1"), ("B", "two words"), ("OLD", "value here")]);
    }

    #[test]
    fn compose_interpolation() {
        let look = |k: &str| (k == "HOST").then(|| "orders".to_string());
        assert_eq!(interpolate("http://${HOST}:${PORT:-8000}/x", &look), "http://orders:8000/x");
        assert_eq!(interpolate("$HOST/$$/${MISSING}", &look), "orders/$/${MISSING}");
        // Defaults nest, and keep what they cannot fill.
        assert_eq!(interpolate("${URL:-http://${USER:-app}:${PASS}@${HOST}:1}/x", &look), "http://app:${PASS}@orders:1/x");
    }

    #[test]
    fn kinds_by_name() {
        assert_eq!(kind("docker-compose.override.yml"), Some(Kind::Compose));
        assert_eq!(kind("deploy/compose.yaml"), Some(Kind::Compose));
        assert_eq!(kind("svc/.env.example"), Some(Kind::Env));
        assert_eq!(kind("svc/env.template"), Some(Kind::Env));
        assert_eq!(kind("svc/.envrc"), None);
        assert_eq!(kind("charts/api/Chart.yaml"), Some(Kind::Chart));
        assert_eq!(kind("charts/api/values-prod.yaml"), Some(Kind::Values));
        assert_eq!(kind("svc/Dockerfile"), Some(Kind::Dockerfile));
        assert_eq!(kind("svc/api.Dockerfile"), Some(Kind::Dockerfile));
        assert_eq!(kind("svc/pyproject.toml"), Some(Kind::Manifest));
        assert_eq!(kind("tests/fixtures/docker-compose.yml"), None);
        assert_eq!(kind("build/docker/docker-compose.yml"), Some(Kind::Compose));
        assert_eq!(kind("build/docker/.env"), Some(Kind::Env));
        assert_eq!(kind("build/docker/Dockerfile"), None);
        assert_eq!(kind("build/values.yaml"), None);
        assert_eq!(kind("tests/build/docker-compose.yml"), None);
        assert_eq!(kind("dist/build/docker-compose.yml"), None);
        assert_eq!(join("deploy", "../services/order"), Some("services/order".into()));
        assert_eq!(join("", "../x"), None);
        assert_eq!(kind("orders/src/main/resources/application.yml"), Some(Kind::Spring));
        assert_eq!(kind("orders/src/main/resources/application-docker.properties"), Some(Kind::Spring));
        assert_eq!(kind("orders/src/main/resources/bootstrap.yaml"), Some(Kind::Spring));
        assert_eq!(kind("orders/src/test/resources/application.yml"), None);
        assert_eq!(kind("deploy/orders.yaml"), Some(Kind::Yaml));
        assert!(kubernetes("---\napiVersion: v1\nkind: Service\n") && !kubernetes("openapi: 3.0.0\n"));
        assert!(!kubernetes("apiVersion: v1\nkind: Service\nmetadata:\n  name: {{ .Values.name }}\n"));
        assert!(kubernetes("apiVersion: v1\nkind: ConfigMap\ndata:\n  alert: \"{{ $labels.pod }} is down\"\n"));
        assert_eq!(kind("orders/src/main/resources/applications.yml"), None);
        assert_eq!(kind("config/src/main/resources/shared/orders.yml"), Some(Kind::Shared));
        assert_eq!(kind("config/src/main/resources/shared/application.yml"), Some(Kind::Spring));
        assert_eq!(kind("orders/src/main/resources/db/changelog/001.yaml"), None);
        assert_eq!(spring_profile("a/application-docker.yml"), Some("docker"));
    }

    #[test]
    fn copies_in_build_folders_are_left_out() {
        let kept = |list: &[(&str, &str)]| {
            let mut files: Vec<ConfigFile> = list.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect();
            drop_copies(&mut files);
            files.into_iter().map(|f| f.rel).collect::<Vec<_>>()
        };
        let api = "services:\n  api:\n    image: api\n    env_file: [../env/api.env]\n";
        // Written by hand, with the settings under its folder and those it names.
        let own = [("build/docker/docker-compose.yml", api), ("build/docker/.env", ""), ("build/docker/env/x.env", ""), ("build/env/api.env", "")];
        assert_eq!(kept(&own), own.map(|f| f.0));
        assert_eq!(kept(&[("build/.env", ""), ("build/dockers/.env", ""), ("build/env/other.env", ""), own[0]]), [own[0].0]);
        // What Gradle copied from the resources, and what is beside it.
        let source = "api/src/main/resources/docker-compose.yml";
        let copies = [
            (source, api),
            ("api/build/resources/main/docker-compose.yml", api),
            ("api/build/resources/main/docker-compose.override.yml", api),
            ("api/build/resources/main/.env", ""),
        ];
        assert_eq!(kept(&copies), [source]);
        // The same name for other services.
        let dev = ("dev/docker-compose.yml", "services:\n  mail:\n    image: mailhog\n");
        assert_eq!(kept(&[dev, own[0]]), [dev.0, own[0].0]);
        // Manifests in a file named like a compose file.
        assert!(kept(&[("build/compose-api.yaml", "apiVersion: v1\nkind: Service\n"), ("build/.env", "")]).is_empty());
    }

    #[test]
    fn spring_yaml_and_properties() {
        let y = spring_properties(
            "r/application.yml",
            "spring:\n  application:\n    name: orders\nclients:\n  payments:\n    url: ${PAYMENTS_URL:http://localhost:8082}\n---\nspring:\n  config:\n    activate:\n      on-profile: docker\nclients.payments.url: http://payments:8082\n",
        );
        let got: Vec<(&str, &str, usize, &str)> = y.iter().map(|p| (p.key.as_str(), p.value.as_str(), p.line, p.profile.as_str())).collect();
        assert_eq!(
            got,
            [
                ("spring.application.name", "orders", 3, ""),
                ("clients.payments.url", "${PAYMENTS_URL:http://localhost:8082}", 6, ""),
                ("spring.config.activate.on-profile", "docker", 11, "docker"),
                ("clients.payments.url", "http://payments:8082", 12, "docker"),
            ]
        );
        let p = spring_properties("r/application-k8s.properties", "# c\nserver.port=8081\norders.url : http://orders\\:80/\\\n  api\nflag\n");
        let got: Vec<(&str, &str, usize, &str)> = p.iter().map(|p| (p.key.as_str(), p.value.as_str(), p.line, p.profile.as_str())).collect();
        assert_eq!(got, [("server.port", "8081", 2, "k8s"), ("orders.url", "http://orders:80/api", 3, "k8s"), ("flag", "", 5, "k8s")]);
    }

    #[test]
    fn served_files_name_an_application_and_a_profile() {
        let profiles = profiles(["orders/src/main/resources/application-blue.yml"].into_iter());
        let of = |stem: &'static str| application(stem, |n| n == "orders-dev", &profiles);
        assert_eq!(of("orders"), ("orders", ""));
        assert_eq!(of("orders-docker"), ("orders", "docker"));
        assert_eq!(of("orders-blue"), ("orders", "blue"));
        assert_eq!(of("orders-history"), ("orders-history", ""));
        assert_eq!(of("orders-dev"), ("orders-dev", ""));
        assert_eq!(of("application-anything"), ("application", "anything"));
    }

    #[test]
    fn spring_placeholders() {
        let mut look = |k: &str| match k {
            "HOST" => Some("orders".to_string()),
            "base" => Some("http://${HOST}:${PORT:8080}".to_string()),
            _ => None,
        };
        assert_eq!(spring_interpolate("${base}/x", &mut look, 0), "http://orders:8080/x");
        assert_eq!(spring_interpolate("${MISSING:${HOST}}/${NONE}", &mut look, 0), "orders/${NONE}");
        assert_eq!(spring_env_name("clients.payments.base-url"), "CLIENTS_PAYMENTS_BASEURL");
    }
}
