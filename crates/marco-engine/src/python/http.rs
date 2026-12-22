//! Python HTTP clients: `requests`, `httpx` and `aiohttp` calls, and the URL
//! each one names, so a call can be matched to the route another service
//! declares.
//!
//! Clients are the library modules themselves (`requests.get(url)`,
//! `httpx.post(url)`) and the sessions they make (`requests.Session()`,
//! `httpx.Client(base_url=...)`, `aiohttp.ClientSession(base_url=...)`) bound
//! to a local, a `with ... as` name, a module global or `self.attr`.
//!
//! URLs are read without running anything: string literals and f-strings,
//! `+`, locals and module constants (also imported ones), and environment
//! reads, which become `{env:NAME}` placeholders that the service's
//! configuration fills in later (`os.environ["NAME"]`, `os.getenv("NAME",
//! default)`, and fields of a pydantic `BaseSettings` class read through a
//! settings object). Anything else stays a placeholder: `{name}`, or `{?}`.

use std::collections::HashMap;

use tree_sitter::Node;

use super::domains::{assignments, enclosing, keyword, last, string};
use super::flow::{Cx, Def, Locals, fn_id, locals};
use crate::lang::Flow;
use crate::syntax::{loc, named_children, one_line, text, walk};

const LIBRARIES: [&str; 3] = ["requests", "httpx", "aiohttp"];
const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];
/// Session and client classes, whose instances make calls with a shared base URL.
const SESSIONS: [&str; 5] = ["Session", "session", "Client", "AsyncClient", "ClientSession"];

/// What a file imports from the HTTP libraries.
#[derive(Default)]
struct Imports {
    /// A local module name (`requests`, `httpx as hx`) → its library.
    modules: HashMap<String, &'static str>,
    /// A local name imported from a library (`from httpx import AsyncClient`) → (library, name).
    names: HashMap<String, (&'static str, String)>,
}

fn library(module: &str) -> Option<&'static str> {
    LIBRARIES.iter().copied().find(|l| module == *l || module.starts_with(&format!("{l}.")))
}

fn http_imports(root: Node, src: &str) -> Imports {
    let mut out = Imports::default();
    walk(root, &mut |n| match n.kind() {
        "import_statement" => {
            for name in n.children_by_field_name("name", &mut n.walk()) {
                let (dotted, local) = match name.kind() {
                    "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                    _ => (Some(name), Some(name)),
                };
                if let (Some(d), Some(l)) = (dotted, local)
                    && let Some(lib) = library(text(d, src))
                {
                    out.modules.insert(text(l, src).to_string(), lib);
                }
            }
        }
        "import_from_statement" => {
            let Some(lib) = n.child_by_field_name("module_name").and_then(|m| library(text(m, src))) else { return };
            for name in n.children_by_field_name("name", &mut n.walk()) {
                let (imported, local) = match name.kind() {
                    "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                    _ => (Some(name), Some(name)),
                };
                if let (Some(i), Some(l)) = (imported, local) {
                    out.names.insert(text(l, src).to_string(), (lib, text(i, src).to_string()));
                }
            }
        }
        _ => {}
    });
    out
}

/// The positional arguments of a call, and one keyword argument's value.
pub(super) fn positional<'t>(call: Node<'t>, i: usize) -> Option<Node<'t>> {
    call.child_by_field_name("arguments")
        .and_then(|a| named_children(a).into_iter().filter(|x| !matches!(x.kind(), "keyword_argument" | "comment")).nth(i))
}

/// A value with no placeholders left in it.
fn known(v: &str) -> bool {
    !v.contains(['{', '}'])
}

fn env_marker(name: &str, default: Option<String>) -> String {
    match default.filter(|d| known(d) && !d.is_empty()) {
        Some(d) => format!("{{env:{name}={d}}}"),
        None => format!("{{env:{name}}}"),
    }
}

/// Where a value is read: its file, the class of the method it is in, and
/// that method's locals (with the byte the read happens at).
#[derive(Clone, Copy)]
pub(super) struct Scope<'s, 't> {
    pub fi: usize,
    pub class: Option<usize>,
    pub locals: Option<&'s Locals<'t>>,
    pub at: usize,
}

impl<'t> Cx<'_, 't> {
    /// HTTP calls made through `requests`, `httpx` and `aiohttp`.
    pub(super) fn http_clients(&self, flow: &mut Flow) {
        let imports: Vec<Imports> = self.ix.files.iter().map(|f| http_imports(f.tree_root(), &f.text)).collect();
        for def in &self.defs.all {
            let fi = def.fi;
            if imports[fi].modules.is_empty() && imports[fi].names.is_empty() && !self.uses_session(def) {
                continue;
            }
            let file = &self.ix.files[fi];
            let src = file.text.as_str();
            let locals = locals(def.node, src);
            let mut calls = Vec::new();
            walk(def.node, &mut |n| {
                if n.kind() == "call" && enclosing(n, "function_definition").is_some_and(|f| f.id() == def.node.id()) {
                    calls.push(n);
                }
            });
            for call in calls {
                let Some(f) = call.child_by_field_name("function") else { continue };
                let (lib, verb, base) = match f.kind() {
                    "attribute" => {
                        let (Some(object), Some(attr)) = (f.child_by_field_name("object"), f.child_by_field_name("attribute")) else { continue };
                        let verb = text(attr, src);
                        if !VERBS.contains(&verb) && verb != "request" {
                            continue;
                        }
                        match imports[fi].modules.get(text(object, src)).filter(|_| object.kind() == "identifier") {
                            Some(lib) => (*lib, verb, None),
                            None => match self.session(&imports, def, object, &locals, call.start_byte()) {
                                Some((lib, base)) => (lib, verb, base),
                                None => continue,
                            },
                        }
                    }
                    "identifier" => match imports[fi].names.get(text(f, src)) {
                        Some((lib, name)) if VERBS.contains(&name.as_str()) || name == "request" => (*lib, name.as_str(), None),
                        _ => continue,
                    },
                    _ => continue,
                };
                let scope = Scope { fi, class: def.class, locals: Some(&locals), at: call.start_byte() };
                let (method, url) = if verb == "request" {
                    let method = positional(call, 0)
                        .or_else(|| keyword(call, "method", src))
                        .map(|m| self.value(scope, m, 0).to_uppercase())
                        .filter(|m| known(m))
                        .unwrap_or_else(|| "{?}".into());
                    (method, positional(call, 1).or_else(|| keyword(call, "url", src)))
                } else {
                    (verb.to_uppercase(), positional(call, 0).or_else(|| keyword(call, "url", src)))
                };
                let mut url = url.map(|u| self.value(scope, u, 0)).unwrap_or_else(|| "{?}".into());
                if let Some(base) = base
                    && !url.contains("://")
                {
                    url = format!("{}/{}", base.trim_end_matches('/'), url.trim_start_matches('/'));
                }
                let from = fn_id(file, def);
                flow.function(&from, &self.display(def), loc(file, def.node));
                flow.http_call(&from, &method, &url, loc(file, call), lib, one_line(text(call, src), 100));
            }
        }
    }

    /// Does a method read `self.<attr>` that some method of its class sets to a session?
    fn uses_session(&self, def: &Def<'t>) -> bool {
        def.class.is_some() && text(def.node, self.src(def.fi)).contains("self.")
    }

    /// The session `object` is, with the base URL it was made with:
    /// a local, a `with ... as` name, a module global (also imported), or `self.attr`.
    fn session(
        &self,
        imports: &[Imports],
        def: &Def<'t>,
        object: Node<'t>,
        locals: &Locals<'t>,
        at: usize,
    ) -> Option<(&'static str, Option<String>)> {
        let fi = def.fi;
        let src = self.src(fi);
        let made = |f: usize, value: Node<'t>, scope: Scope<'_, 't>| -> Option<(&'static str, Option<String>)> {
            let value = if value.kind() == "await" { value.named_child(0)? } else { value };
            if value.kind() != "call" {
                return None;
            }
            let callee = value.child_by_field_name("function")?;
            let fsrc = self.src(f);
            let lib = match callee.kind() {
                "attribute" => {
                    let object = callee.child_by_field_name("object")?;
                    let attr = text(callee.child_by_field_name("attribute")?, fsrc);
                    imports[f].modules.get(text(object, fsrc)).copied().filter(|_| SESSIONS.contains(&attr))?
                }
                "identifier" => imports[f].names.get(text(callee, fsrc)).filter(|(_, n)| SESSIONS.contains(&n.as_str())).map(|(l, _)| *l)?,
                _ => return None,
            };
            Some((lib, keyword(value, "base_url", fsrc).map(|b| self.value(scope, b, 0))))
        };
        let here = Scope { fi, class: def.class, locals: Some(locals), at };
        match object.kind() {
            "identifier" => {
                let name = text(object, src);
                if let Some((_, v, false)) = locals.get(name).and_then(|b| b.iter().rev().find(|b| b.0 <= at)) {
                    return made(fi, *v, here);
                }
                // `with httpx.Client(...) as client:` / `async with ... as session:`
                let mut found = None;
                walk(def.node, &mut |n| {
                    if found.is_none()
                        && n.kind() == "as_pattern"
                        && n.start_byte() < at
                        && n.child_by_field_name("alias").is_some_and(|a| text(a, src) == name)
                    {
                        found = n.named_child(0);
                    }
                });
                if let Some(v) = found {
                    return made(fi, v, here);
                }
                if let Some(v) = self.globals[fi].get(name) {
                    return made(fi, *v, Scope { fi, class: None, locals: None, at: v.start_byte() });
                }
                let imp = self.ix.imports[fi].get(name)?;
                imp.files.iter().find_map(|&f| {
                    let v = self.globals[f].get(imp.name.as_str())?;
                    made(f, *v, Scope { fi: f, class: None, locals: None, at: v.start_byte() })
                })
            }
            "attribute" => {
                object.child_by_field_name("object").filter(|o| text(*o, src) == "self")?;
                let attr = text(object.child_by_field_name("attribute")?, src);
                let class = def.class?;
                self.self_assignments(class, attr)
                    .into_iter()
                    .find_map(|(m, v)| made(m.fi, v, Scope { fi: m.fi, class: Some(class), locals: None, at: v.start_byte() }))
            }
            _ => None,
        }
    }

    /// `self.<attr> = value` in the methods of a class: (method, value).
    pub(super) fn self_assignments(&self, class: usize, attr: &str) -> Vec<(&Def<'t>, Node<'t>)> {
        let want = format!("self.{attr}");
        let mut out = Vec::new();
        for m in self.defs.all.iter().filter(|d| d.class == Some(class)) {
            let src = self.src(m.fi);
            walk(m.node, &mut |n| {
                if n.kind() == "assignment"
                    && n.child_by_field_name("left").is_some_and(|l| text(l, src) == want)
                    && let Some(r) = n.child_by_field_name("right")
                {
                    out.push((m, r));
                }
            });
        }
        out
    }

    /// The text a URL expression builds, with placeholders for what is not known.
    pub(super) fn value(&self, scope: Scope<'_, 't>, n: Node<'t>, depth: usize) -> String {
        if depth > 12 {
            return "{?}".into();
        }
        let src = self.src(scope.fi);
        match n.kind() {
            "string" => {
                let mut out = String::new();
                for c in named_children(n) {
                    match c.kind() {
                        "string_content" | "escape_sequence" => out.push_str(text(c, src)),
                        "interpolation" => {
                            let Some(expr) = c.child_by_field_name("expression") else { continue };
                            let v = self.value(scope, expr, depth + 1);
                            if v == "{?}" && matches!(expr.kind(), "identifier" | "attribute") {
                                out.push_str(&format!("{{{}}}", text(expr, src)));
                            } else {
                                out.push_str(&v);
                            }
                        }
                        _ => {}
                    }
                }
                out
            }
            "concatenated_string" => named_children(n).into_iter().map(|c| self.value(scope, c, depth + 1)).collect(),
            "parenthesized_expression" => n.named_child(0).map(|c| self.value(scope, c, depth + 1)).unwrap_or_else(|| "{?}".into()),
            "binary_operator" if n.child_by_field_name("operator").is_some_and(|o| text(o, src) == "+") => {
                let side = |f: &str| n.child_by_field_name(f).map(|c| self.value(scope, c, depth + 1)).unwrap_or_else(|| "{?}".into());
                format!("{}{}", side("left"), side("right"))
            }
            "identifier" => self.name_value(scope, text(n, src), depth).unwrap_or_else(|| "{?}".into()),
            "subscript" => {
                // `os.environ["NAME"]`
                let reads_env = n.child_by_field_name("value").is_some_and(|v| last(text(v, src)) == "environ");
                match n.child_by_field_name("subscript").and_then(|s| string(s, src)) {
                    Some(name) if reads_env => env_marker(&name, None),
                    _ => "{?}".into(),
                }
            }
            "call" => {
                let callee = n.child_by_field_name("function").map(|f| text(f, src)).unwrap_or("");
                let name = positional(n, 0).and_then(|a| string(a, src));
                let default = || positional(n, 1).or_else(|| keyword(n, "default", src)).map(|d| self.value(scope, d, depth + 1));
                if callee.ends_with("environ.get") || last(callee) == "getenv" {
                    return name.map(|v| env_marker(&v, default())).unwrap_or_else(|| "{?}".into());
                }
                if callee == "str" {
                    return positional(n, 0).map(|a| self.value(scope, a, depth + 1)).unwrap_or_else(|| "{?}".into());
                }
                "{?}".into()
            }
            "attribute" => {
                let (Some(object), Some(attr)) = (n.child_by_field_name("object"), n.child_by_field_name("attribute")) else { return "{?}".into() };
                let attr = text(attr, src);
                let class = if text(object, src) == "self" { scope.class } else { self.class_of_value(scope, object, depth) };
                class.and_then(|c| self.class_attr(c, attr, depth)).unwrap_or_else(|| "{?}".into())
            }
            _ => "{?}".into(),
        }
    }

    /// What a name is bound to where it is read: a local before the read, a
    /// module global, or a global another module exports.
    fn name_value(&self, scope: Scope<'_, 't>, name: &str, depth: usize) -> Option<String> {
        if let Some(locals) = scope.locals
            && let Some(bindings) = locals.get(name)
        {
            return match bindings.iter().rev().find(|b| b.0 <= scope.at) {
                Some((at, v, false)) => Some(self.value(Scope { at: *at, ..scope }, *v, depth + 1)),
                _ => None,
            };
        }
        if let Some(v) = self.globals[scope.fi].get(name) {
            return Some(self.value(Scope { fi: scope.fi, class: None, locals: None, at: v.start_byte() }, *v, depth + 1));
        }
        let imp = self.ix.imports[scope.fi].get(name)?;
        imp.files.iter().find_map(|&f| {
            let v = self.globals[f].get(imp.name.as_str())?;
            Some(self.value(Scope { fi: f, class: None, locals: None, at: v.start_byte() }, *v, depth + 1))
        })
    }

    /// The project class an expression is or makes: `Settings`, `settings`
    /// where `settings = Settings()`, also imported.
    pub(super) fn class_of_value(&self, scope: Scope<'_, 't>, n: Node<'t>, depth: usize) -> Option<usize> {
        if depth > 12 {
            return None;
        }
        let src = self.src(scope.fi);
        match n.kind() {
            "identifier" => {
                let name = text(n, src);
                if let Some(c) = self.ix.class(name, scope.fi) {
                    return Some(c);
                }
                let (f, v) = if let Some(v) = scope.locals.and_then(|l| l.get(name)).and_then(|b| b.iter().rev().find(|b| b.0 <= scope.at)) {
                    (scope.fi, v.1)
                } else if let Some(v) = self.globals[scope.fi].get(name) {
                    (scope.fi, *v)
                } else {
                    let imp = self.ix.imports[scope.fi].get(name)?;
                    imp.files.iter().find_map(|&f| self.globals[f].get(imp.name.as_str()).map(|v| (f, *v)))?
                };
                self.class_of_value(Scope { fi: f, class: None, locals: None, at: v.start_byte() }, v, depth + 1)
            }
            "call" => {
                let callee = n.child_by_field_name("function")?;
                let name = text(callee, src);
                self.ix.class(name, scope.fi).or_else(|| self.ix.returned_by(scope.fi, name))
            }
            _ => None,
        }
    }

    /// A class attribute's value (also from its project ancestors). A field
    /// of a pydantic `BaseSettings` class is read from the environment
    /// variable of its name (with the class's `env_prefix`), its default as the fallback.
    fn class_attr(&self, class: usize, attr: &str, depth: usize) -> Option<String> {
        let settings = self.ix.family(class).iter().any(|b| b == "BaseSettings");
        let home = self.ix.classes[class].fi;
        let mut chain = vec![class];
        chain.extend(self.ix.family(class).iter().skip(1).filter_map(|b| self.ix.class(b, home)));
        for c in chain {
            let fi = self.ix.classes[c].fi;
            let src = self.src(fi);
            for a in assignments(self.ix.classes[c].body) {
                if a.child_by_field_name("left").is_none_or(|l| text(l, src) != attr) {
                    continue;
                }
                let scope = Scope { fi, class: Some(c), locals: None, at: a.start_byte() };
                let right = a.child_by_field_name("right");
                if !settings {
                    return right.map(|r| self.value(scope, r, depth + 1));
                }
                // `url: str = Field("http://...", env="ORDERS_URL")`
                let field = right.filter(|r| r.kind() == "call" && r.child_by_field_name("function").is_some_and(|f| last(text(f, src)) == "Field"));
                let (default, env) = match field {
                    Some(call) => (
                        positional(call, 0).or_else(|| keyword(call, "default", src)).map(|d| self.value(scope, d, depth + 1)),
                        ["env", "validation_alias", "alias"].iter().find_map(|k| keyword(call, k, src).and_then(|v| string(v, src))),
                    ),
                    None => (right.map(|r| self.value(scope, r, depth + 1)), None),
                };
                let name = env.unwrap_or_else(|| format!("{}{attr}", self.env_prefix(class)));
                return Some(env_marker(&name, default));
            }
            if let Some((m, v)) = self.self_assignments(c, attr).into_iter().next() {
                return Some(self.value(Scope { fi: m.fi, class: Some(c), locals: None, at: v.start_byte() }, v, depth + 1));
            }
        }
        None
    }

    /// A settings class's `env_prefix` (`model_config = SettingsConfigDict(env_prefix="APP_")`
    /// or `class Config: env_prefix = "APP_"`).
    fn env_prefix(&self, class: usize) -> String {
        let c = &self.ix.classes[class];
        let src = self.src(c.fi);
        let mut found = None;
        walk(c.body, &mut |n| {
            if found.is_some() {
                return;
            }
            let value = match n.kind() {
                "keyword_argument" if n.child_by_field_name("name").is_some_and(|k| text(k, src) == "env_prefix") => n.child_by_field_name("value"),
                "assignment" if n.child_by_field_name("left").is_some_and(|k| text(k, src) == "env_prefix") => n.child_by_field_name("right"),
                _ => None,
            };
            found = value.and_then(|v| string(v, src));
        });
        found.unwrap_or_default()
    }
}
