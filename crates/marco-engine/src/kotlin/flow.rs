//! Kotlin flow: HTTP routes (Spring `@GetMapping` and the rest, Ktor
//! `routing { route("/api") { get("/x") { } } }`) and HTTP client calls
//! (`RestTemplate`, `WebClient`/`RestClient`, Feign and Retrofit interfaces,
//! OkHttp, the JDK's `HttpRequest`, and the Ktor client).
//!
//! URLs are read as in the Java adapter: string templates (`"$base/orders/${id}"`),
//! `+`, constants (`const val`, also in objects and companions), locals,
//! properties, `@Value("\${orders.url}")` properties and constructor
//! parameters, `@ConfigurationProperties` classes, `System.getenv`,
//! `environment.getProperty` and `UriComponentsBuilder`. A client's base URL
//! comes from where it is built, or from the `@Bean` function that builds
//! an injected one. Calls between functions are in `calls.rs`.

use std::collections::{BTreeSet, HashMap};

use marco_graph::Graph;
use tree_sitter::Node;

use super::calls;
use super::scope::{Scope, class_of, dotted, trigger_of};
use crate::feign::{self, Declared, Interface, Method, Names, Parameter, UNKNOWN_PATH, overloads};
use crate::java::{MAPPINGS, REST_TEMPLATE, VERBS, format_spec, join, placeholders, service, spring_path};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{children, loc, named_children, one_line, text, walk};

pub(super) const CLASSES: [&str; 2] = ["class_declaration", "object_declaration"];
const HTTP_VERBS: [&str; 7] = ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"];
/// Spring Cloud Gateway predicates: a route's `.uri(...)`, not a client's.
const PREDICATES: [&str; 8] = ["and", "or", "path", "host", "header", "query", "predicate", "remoteAddr"];

pub(super) fn child<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    named_children(n).into_iter().find(|c| c.kind() == kind)
}

/// A declaration's name: the `type_identifier` of a class, the `simple_identifier` of a function.
pub(super) fn name_of<'s>(n: Node, src: &'s str) -> &'s str {
    let kind = if CLASSES.contains(&n.kind()) { "type_identifier" } else { "simple_identifier" };
    child(n, kind).map(|c| text(c, src)).unwrap_or("")
}

fn is_interface(n: Node) -> bool {
    n.kind() == "class_declaration" && children(n).iter().any(|c| c.kind() == "interface")
}

/// The values in `(a, name = b)`, each with its name if it has one.
pub(super) fn arguments<'t>(list: Node<'t>, src: &str) -> Vec<(Option<String>, Node<'t>)> {
    let mut args = Vec::new();
    for a in named_children(list).into_iter().filter(|a| a.kind() == "value_argument") {
        let parts = named_children(a);
        let named = children(a).iter().any(|c| c.kind() == "=");
        match (named, parts.as_slice()) {
            (true, [key, .., value]) => args.push((Some(text(*key, src).to_string()), *value)),
            (_, [.., value]) => args.push((None, *value)),
            _ => {}
        }
    }
    args
}

/// A call's callee name, receiver, arguments (name, value) and trailing lambda.
pub(super) struct Call<'t> {
    pub(super) name: String,
    pub(super) receiver: Option<Node<'t>>,
    pub(super) args: Vec<(Option<String>, Node<'t>)>,
    pub(super) lambda: Option<Node<'t>>,
}

impl<'t> Call<'t> {
    pub(super) fn of(n: Node<'t>, src: &str) -> Option<Call<'t>> {
        if n.kind() != "call_expression" {
            return None;
        }
        let callee = n.named_child(0)?;
        let (name, receiver) = match callee.kind() {
            "simple_identifier" => (text(callee, src).to_string(), None),
            "navigation_expression" => {
                let suffix = child(callee, "navigation_suffix")?;
                (child(suffix, "simple_identifier").map(|s| text(s, src).to_string())?, callee.named_child(0))
            }
            // `Request.Builder()` is a call of a navigation; `URI(x)` of a name.
            _ => return None,
        };
        let suffix = child(n, "call_suffix")?;
        let args = child(suffix, "value_arguments").map(|list| arguments(list, src)).unwrap_or_default();
        let lambda = child(suffix, "annotated_lambda").and_then(|l| child(l, "lambda_literal"));
        Some(Call { name, receiver, args, lambda })
    }

    fn arg(&self, i: usize, key: &str) -> Option<Node<'t>> {
        self.args.iter().find(|(k, _)| k.as_deref() == Some(key)).or_else(|| self.args.iter().filter(|(k, _)| k.is_none()).nth(i)).map(|(_, v)| *v)
    }
}

/// Arguments, each with its name when it is given as `name = value`.
type Args<'t> = Vec<(Option<String>, Node<'t>)>;

/// The annotations on a declaration or parameter: name and arguments.
pub(super) fn annotations<'t>(decl: Node<'t>, src: &str) -> Vec<(String, Args<'t>)> {
    let mut out = Vec::new();
    let mods: Vec<Node> = if matches!(decl.kind(), "modifiers" | "parameter_modifiers") {
        vec![decl]
    } else {
        named_children(decl).into_iter().filter(|c| matches!(c.kind(), "modifiers" | "parameter_modifiers")).collect()
    };
    for mods in mods {
        for a in named_children(mods).into_iter().filter(|a| a.kind() == "annotation") {
            let Some(inner) = a.named_child(0) else { continue };
            let (ty, args) = match inner.kind() {
                "constructor_invocation" => (child(inner, "user_type"), child(inner, "value_arguments")),
                "user_type" => (Some(inner), None),
                _ => continue,
            };
            let Some(ty) = ty else { continue };
            let name = text(ty, src).rsplit('.').next().unwrap_or("").to_string();
            let mut values = Vec::new();
            for v in args.map(named_children).unwrap_or_default().into_iter().filter(|v| v.kind() == "value_argument") {
                let parts = named_children(v);
                let named = children(v).iter().any(|c| c.kind() == "=");
                let (key, value) = match (named, parts.as_slice()) {
                    (true, [key, .., value]) => (Some(text(*key, src).to_string()), *value),
                    (_, [.., value]) => (None, *value),
                    _ => continue,
                };
                // `["/a", "/b"]` and `arrayOf(...)` open up.
                if value.kind() == "collection_literal" {
                    values.extend(named_children(value).into_iter().map(|x| (key.clone(), x)));
                } else {
                    values.push((key, value));
                }
            }
            out.push((name, values));
        }
    }
    out
}

/// The values an annotation gives for any of `keys` (`value` also takes the unnamed ones).
fn ann_values<'t>(values: &[(Option<String>, Node<'t>)], keys: &[&str]) -> Vec<Node<'t>> {
    values.iter().filter(|(k, _)| k.as_deref().map_or(keys.contains(&"value"), |k| keys.contains(&k))).map(|(_, v)| *v).collect()
}

/// A string literal with no templates: its text, `\$` unescaped.
fn literal(n: Node, src: &str) -> Option<String> {
    if !matches!(n.kind(), "string_literal" | "multiline_string_literal") {
        return None;
    }
    let mut out = String::new();
    for c in named_children(n) {
        match c.kind() {
            "string_content" | "escape_sequence" => out.push_str(&unescape(text(c, src))),
            _ => return None,
        }
    }
    Some(out)
}

fn unescape(s: &str) -> String {
    s.replace("\\$", "$").replace("\\\"", "\"").replace("\\\\", "\\")
}

/// `HttpMethod.POST`, `"POST"`, `HttpMethod.Post` (Ktor) → `POST`.
fn verb(n: Option<Node>, src: &str) -> String {
    let Some(n) = n else { return "{?}".into() };
    let v = text(n, src).rsplit('.').next().unwrap_or("").trim_matches('"').to_ascii_uppercase();
    if HTTP_VERBS.contains(&v.as_str()) { v } else { "{?}".into() }
}

/// A type's text without nullability or type arguments: `WebClient.Builder`, `RestTemplate`.
fn type_text(n: Node, src: &str) -> String {
    text(n, src).split('<').next().unwrap_or("").trim_end_matches('?').trim().to_string()
}

fn last(ty: &str) -> &str {
    ty.rsplit('.').next().unwrap_or(ty)
}

/// What a name is bound to where it is read.
struct Bound<'t> {
    fi: usize,
    /// The declaration, for its annotations.
    decl: Node<'t>,
    ty: Option<String>,
    init: Option<Node<'t>>,
}

/// A `@Bean` function: the bean's name and what it returns.
struct Bean<'t> {
    fi: usize,
    name: String,
    returns: Node<'t>,
}

struct Cx<'t> {
    files: &'t [SourceFile],
    /// Every class, interface and object: (file, node).
    decls: Vec<(usize, Node<'t>)>,
    by_name: HashMap<&'t str, Vec<usize>>,
    /// Class → its `@ConfigurationProperties` prefix.
    props: HashMap<usize, String>,
    beans: HashMap<String, Vec<Bean<'t>>>,
    /// (Feign or Retrofit interface, function) → requests it sends, each with
    /// its function's parameters.
    declared: Declared,
}

impl<'t> Cx<'t> {
    fn new(files: &'t [SourceFile]) -> Self {
        let mut decls = Vec::new();
        for (fi, f) in files.iter().enumerate() {
            walk(f.tree_root(), &mut |n| {
                if CLASSES.contains(&n.kind()) {
                    decls.push((fi, n));
                }
            });
        }
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, (fi, n)) in decls.iter().enumerate() {
            by_name.entry(name_of(*n, &files[*fi].text)).or_default().push(i);
        }
        let mut cx = Cx { files, decls, by_name, props: HashMap::new(), beans: HashMap::new(), declared: HashMap::new() };
        for i in 0..cx.decls.len() {
            let (fi, n) = cx.decls[i];
            let src = cx.src(fi);
            for (ann, values) in annotations(n, src) {
                if ann == "ConfigurationProperties"
                    && let Some(prefix) = ann_values(&values, &["value", "prefix"]).first().and_then(|v| literal(*v, src))
                {
                    cx.props.insert(i, prefix);
                }
            }
            for f in cx.members(n, "function_declaration") {
                let anns = annotations(f, src);
                if !anns.iter().any(|(a, _)| a == "Bean") {
                    continue;
                }
                let (Some(ty), Some(returns)) = (child(f, "user_type").map(|t| type_text(t, src)), returned(f)) else { continue };
                if let Some((_, values)) = anns.iter().find(|(a, _)| a == "ConfigurationProperties")
                    && let Some(prefix) = ann_values(values, &["value", "prefix"]).first().and_then(|v| literal(*v, src))
                    && let Some(class) = cx.class(last(&ty))
                {
                    cx.props.entry(class).or_insert(prefix);
                }
                let name = anns
                    .iter()
                    .find(|(a, _)| a == "Bean")
                    .and_then(|(_, v)| ann_values(v, &["value", "name"]).first().and_then(|x| literal(*x, src)))
                    .unwrap_or_else(|| name_of(f, src).to_string());
                cx.beans.entry(last(&ty).to_string()).or_default().push(Bean { fi, name, returns });
            }
        }
        cx.declared_clients();
        cx
    }

    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The members of a class body of one kind.
    fn members(&self, class: Node<'t>, kind: &str) -> Vec<Node<'t>> {
        child(class, "class_body").map(named_children).unwrap_or_default().into_iter().filter(|m| m.kind() == kind).collect()
    }

    /// The one declared class, interface or object of a name.
    fn class(&self, name: &str) -> Option<usize> {
        match self.by_name.get(name).map(Vec::as_slice) {
            Some([one]) => Some(*one),
            _ => None,
        }
    }

    /// What `name` is bound to where `at` is: a local, a parameter, a
    /// property or constructor parameter of the class around it, a property
    /// of its companion, or a top-level property of the file.
    fn binding(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Bound<'t>> {
        let src = self.src(fi);
        let property = |p: Node<'t>| -> Option<Bound<'t>> {
            let v = child(p, "variable_declaration")?;
            if child(v, "simple_identifier").is_none_or(|s| text(s, src) != name) {
                return None;
            }
            let ty = named_children(v).into_iter().find(|t| matches!(t.kind(), "user_type" | "nullable_type")).map(|t| type_text(t, src));
            let init = named_children(p).into_iter().skip_while(|c| c.id() != v.id()).nth(1).filter(|c| c.kind() != "property_delegate");
            Some(Bound { fi, decl: p, ty, init })
        };
        let mut cur = at.parent();
        while let Some(scope) = cur {
            match scope.kind() {
                "function_declaration" | "anonymous_function" | "secondary_constructor" => {
                    let mut local = None;
                    walk(scope, &mut |d| {
                        if d.kind() == "property_declaration" && d.end_byte() <= at.start_byte() && d.start_byte() > scope.start_byte() {
                            local = property(d).or(local.take());
                        }
                    });
                    if local.is_some() {
                        return local;
                    }
                    if let Some(params) = child(scope, "function_value_parameters") {
                        let list = named_children(params);
                        for (i, p) in list.iter().enumerate().filter(|(_, p)| p.kind() == "parameter") {
                            if child(*p, "simple_identifier").is_some_and(|s| text(s, src) == name) {
                                let ty = named_children(*p)
                                    .into_iter()
                                    .find(|t| matches!(t.kind(), "user_type" | "nullable_type"))
                                    .map(|t| type_text(t, src));
                                // Annotations sit in the `parameter_modifiers` just before it.
                                let decl = i.checked_sub(1).map(|j| list[j]).filter(|m| m.kind() == "parameter_modifiers").unwrap_or(*p);
                                return Some(Bound { fi, decl, ty, init: None });
                            }
                        }
                    }
                }
                k if CLASSES.contains(&k) => {
                    if let Some(ctor) = child(scope, "primary_constructor") {
                        for p in named_children(ctor).into_iter().filter(|p| p.kind() == "class_parameter") {
                            if child(p, "simple_identifier").is_some_and(|s| text(s, src) == name) {
                                let ty = named_children(p)
                                    .into_iter()
                                    .find(|t| matches!(t.kind(), "user_type" | "nullable_type"))
                                    .map(|t| type_text(t, src));
                                return Some(Bound { fi, decl: p, ty, init: None });
                            }
                        }
                    }
                    for m in self.members(scope, "property_declaration") {
                        if let Some(b) = property(m) {
                            return Some(b);
                        }
                    }
                    for c in self.members(scope, "companion_object") {
                        for m in self.members(c, "property_declaration") {
                            if let Some(b) = property(m) {
                                return Some(b);
                            }
                        }
                    }
                }
                "source_file" => {
                    for m in named_children(scope).into_iter().filter(|m| m.kind() == "property_declaration") {
                        if let Some(b) = property(m) {
                            return Some(b);
                        }
                    }
                }
                _ => {}
            }
            cur = scope.parent();
        }
        None
    }

    /// The `{env:...}` marker of a `@Value` on a declaration.
    fn value_marker(&self, b: &Bound<'t>) -> Option<String> {
        let src = self.src(b.fi);
        let (_, values) = annotations(b.decl, src).into_iter().find(|(n, _)| n == "Value")?;
        Some(placeholders(&literal(*ann_values(&values, &["value"]).first()?, src)?))
    }

    /// A constant `Object.NAME` (an `object`, or a class's companion).
    fn constant(&self, object: &str, name: &str, depth: usize) -> Option<String> {
        let (fi, decl) = self.decls[self.class(object)?];
        let mut scopes = vec![decl];
        scopes.extend(self.members(decl, "companion_object"));
        for s in scopes {
            for p in self.members(s, "property_declaration") {
                let src = self.src(fi);
                let Some(v) = child(p, "variable_declaration") else { continue };
                if child(v, "simple_identifier").is_some_and(|x| text(x, src) == name) {
                    let init = named_children(p).into_iter().skip_while(|c| c.id() != v.id()).nth(1)?;
                    return Some(self.url(fi, init, depth + 1));
                }
            }
        }
        None
    }

    /// The text a URL expression builds, with placeholders for what is not known.
    fn url(&self, fi: usize, n: Node<'t>, depth: usize) -> String {
        if depth > 12 {
            return "{?}".into();
        }
        let src = self.src(fi);
        match n.kind() {
            "string_literal" | "multiline_string_literal" => {
                let mut out = String::new();
                for c in named_children(n) {
                    match c.kind() {
                        "string_content" | "escape_sequence" => out.push_str(&unescape(text(c, src))),
                        "interpolated_identifier" => out.push_str(&self.name(fi, c, text(c, src), depth)),
                        "interpolated_expression" => {
                            let v = c.named_child(0).map(|e| self.url(fi, e, depth + 1)).unwrap_or_else(|| "{?}".into());
                            out.push_str(if v == "{?}" { "{?}" } else { &v });
                            if v == "{?}" {
                                // `${order.id}` reads as a named placeholder, like a variable.
                                out.truncate(out.len() - 3);
                                out.push_str(&format!("{{{}}}", text(c, src).rsplit('.').next().unwrap_or("?")));
                            }
                        }
                        _ => {}
                    }
                }
                out
            }
            "parenthesized_expression" => n.named_child(0).map(|c| self.url(fi, c, depth + 1)).unwrap_or_else(|| "{?}".into()),
            "additive_expression" if children(n).iter().any(|c| c.kind() == "+") => {
                named_children(n).into_iter().map(|c| self.url(fi, c, depth + 1)).collect()
            }
            "simple_identifier" => self.name(fi, n, text(n, src), depth),
            "navigation_expression" => {
                let (Some(object), Some(suffix)) = (n.named_child(0), child(n, "navigation_suffix")) else { return "{?}".into() };
                let field = child(suffix, "simple_identifier").map(|s| text(s, src)).unwrap_or("");
                if object.kind() == "this_expression" {
                    return self.name(fi, n, field, depth);
                }
                if object.kind() == "simple_identifier"
                    && text(object, src).starts_with(|c: char| c.is_ascii_uppercase())
                    && let Some(v) = self.constant(text(object, src), field, depth)
                {
                    return v;
                }
                match self.property(fi, n, 0) {
                    Some(key) => format!("{{env:{key}}}"),
                    None => format!("{{{field}}}"),
                }
            }
            "call_expression" => self.invocation(fi, n, depth),
            _ => "{?}".into(),
        }
    }

    fn name(&self, fi: usize, at: Node<'t>, name: &str, depth: usize) -> String {
        match self.binding(fi, at, name) {
            Some(b) => match (self.value_marker(&b), b.init) {
                (Some(m), _) => m,
                (None, Some(init)) => self.url(b.fi, init, depth + 1),
                (None, None) => format!("{{{name}}}"),
            },
            None => format!("{{{name}}}"),
        }
    }

    fn invocation(&self, fi: usize, n: Node<'t>, depth: usize) -> String {
        let src = self.src(fi);
        // `URI(x)`, `URL(x)`, and other constructor-like calls of a bare name.
        if let Some(callee) = n.named_child(0).filter(|c| c.kind() == "simple_identifier") {
            let Some(call) = Call::of(n, src) else { return "{?}".into() };
            return match text(callee, src) {
                "URI" | "URL" => call.arg(0, "").map(|a| self.url(fi, a, depth + 1)).unwrap_or_else(|| "{?}".into()),
                _ => "{?}".into(),
            };
        }
        let Some(call) = Call::of(n, src) else { return "{?}".into() };
        let on = call.receiver.map(|r| text(r, src)).unwrap_or("");
        let of = |i: usize| call.arg(i, "").map(|a| self.url(fi, a, depth + 1));
        let inner = || call.receiver.map(|r| self.url(fi, r, depth + 1)).unwrap_or_else(|| "{?}".into());
        let lit = |i: usize| call.arg(i, "").and_then(|a| literal(a, src));
        match call.name.as_str() {
            "getenv" if on == "System" => lit(0).map(|v| format!("{{env:{v}}}")).unwrap_or_else(|| "{?}".into()),
            "getProperty" | "getRequiredProperty" => match lit(0) {
                Some(key) => match lit(1).filter(|d| !d.is_empty()) {
                    Some(d) => format!("{{env:{key}={d}}}"),
                    None => format!("{{env:{key}}}"),
                },
                None => "{?}".into(),
            },
            "format" if on == "String" => {
                let mut values = (1..call.args.len()).map(|i| of(i).unwrap_or_default());
                format_spec(&of(0).unwrap_or_else(|| "{?}".into()), &mut values)
            }
            "format" => {
                let mut values = (0..call.args.len()).map(|i| of(i).unwrap_or_default());
                format_spec(&inner(), &mut values)
            }
            "create" if on == "URI" => of(0).unwrap_or_else(|| "{?}".into()),
            "parse" | "get" if on == "HttpUrl" => of(0).unwrap_or_else(|| "{?}".into()),
            "fromHttpUrl" | "fromUriString" | "fromUri" | "fromPath" => of(0).unwrap_or_else(|| "{?}".into()),
            "path" | "addPathSegment" | "addPathSegments" | "addEncodedPathSegments" if call.receiver.is_some() => {
                join(&inner(), &of(0).unwrap_or_default())
            }
            "pathSegment" if call.receiver.is_some() => (0..call.args.len()).fold(inner(), |acc, i| join(&acc, &of(i).unwrap_or_default())),
            "toUriString" | "toString" | "build" | "encode" | "toUri" | "buildAndExpand" | "expand" | "queryParam" | "queryParams" | "trim"
            | "toHttpUrl" | "toHttpUrlOrNull" | "newBuilder" | "addQueryParameter" | "setQueryParameter" | "removeSuffix"
                if call.receiver.is_some() =>
            {
                inner()
            }
            _ => match self.property(fi, n, 0) {
                Some(key) => format!("{{env:{key}}}"),
                None => "{?}".into(),
            },
        }
    }

    /// The property a `@ConfigurationProperties` class's member reads:
    /// `props.baseUrl`, `props.getBaseUrl()`, `props.orders.url`.
    fn property(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<String> {
        if depth > 6 {
            return None;
        }
        let src = self.src(fi);
        match n.kind() {
            "simple_identifier" => {
                let b = self.binding(fi, n, text(n, src))?;
                self.props.get(&self.class(last(b.ty.as_deref()?))?).cloned()
            }
            "navigation_expression" => {
                let prefix = self.property(fi, n.named_child(0)?, depth + 1)?;
                let field = text(child(child(n, "navigation_suffix")?, "simple_identifier")?, src);
                Some(format!("{prefix}.{field}"))
            }
            "call_expression" => {
                let call = Call::of(n, src)?;
                if !call.args.is_empty() {
                    return None;
                }
                let prefix = self.property(fi, call.receiver?, depth + 1)?;
                let prop = call.name.strip_prefix("get").filter(|p| p.starts_with(|c: char| c.is_ascii_uppercase())).unwrap_or(&call.name);
                let mut chars = prop.chars();
                let first = chars.next()?.to_ascii_lowercase();
                Some(format!("{prefix}.{first}{}", chars.as_str()))
            }
            _ => None,
        }
    }

    /// The declared or built type of a receiver: `RestTemplate`, `WebClient`, `HttpClient`.
    fn receiver_type(&self, fi: usize, n: Node<'t>) -> Option<String> {
        let src = self.src(fi);
        let name = match n.kind() {
            "simple_identifier" => text(n, src),
            "navigation_expression" if n.named_child(0).is_some_and(|o| o.kind() == "this_expression") => {
                text(child(child(n, "navigation_suffix")?, "simple_identifier")?, src)
            }
            "call_expression" => return n.named_child(0).map(|c| text(c, src).to_string()),
            _ => return None,
        };
        let b = self.binding(fi, n, name)?;
        b.ty.or_else(|| b.init.map(|i| text(i, self.src(b.fi)).split(['(', '{']).next().unwrap_or("").trim().to_string()))
    }

    /// Which client a receiver is, and the base URL it was built with:
    /// `WebClient.create(url)`, `builder.baseUrl(url).build()`,
    /// `HttpClient { defaultRequest { url(base) } }`, a property or local set
    /// to one of those, or the `@Bean` that makes an injected one.
    fn fluent(&self, fi: usize, n: Node<'t>, depth: usize) -> (&'static str, Option<String>) {
        let src = self.src(fi);
        let library = |t: &str| {
            if t.contains("RestClient") {
                "restclient"
            } else if t.contains("WebClient") {
                "webclient"
            } else if t.contains("RestTemplate") {
                "resttemplate"
            } else if t.contains("HttpClient") {
                "ktor"
            } else {
                "http-client"
            }
        };
        if depth > 8 {
            return ("http-client", None);
        }
        match n.kind() {
            "call_expression" => {
                let Some(call) = Call::of(n, src) else {
                    return (library(text(n, src)), None);
                };
                let first = call.arg(0, "").map(|u| self.url(fi, u, 0));
                match call.name.as_str() {
                    "baseUrl" | "rootUri" => (library(text(n, src)), first),
                    "create" if call.receiver.is_some_and(|r| matches!(text(r, src), "WebClient" | "RestClient")) => (library(text(n, src)), first),
                    "HttpClient" => {
                        // `HttpClient(CIO) { defaultRequest { url("http://orders") } }`
                        let mut base = None;
                        if let Some(l) = call.lambda {
                            walk(l, &mut |c| {
                                if base.is_none()
                                    && let Some(inner) = Call::of(c, src)
                                    && inner.name == "url"
                                    && let Some(u) = inner.arg(0, "")
                                {
                                    base = Some(self.url(fi, u, 0));
                                }
                            });
                        }
                        ("ktor", base)
                    }
                    _ => match call.receiver {
                        Some(r) => {
                            let (l, base) = self.fluent(fi, r, depth + 1);
                            (if l == "http-client" { library(text(n, src)) } else { l }, base)
                        }
                        None => (library(text(n, src)), None),
                    },
                }
            }
            "simple_identifier" | "navigation_expression" => {
                let name = match n.kind() {
                    "navigation_expression" => {
                        child(n, "navigation_suffix").and_then(|s| child(s, "simple_identifier")).map(|s| text(s, src)).unwrap_or("")
                    }
                    _ => text(n, src),
                };
                let Some(b) = self.binding(fi, n, name) else { return ("http-client", None) };
                let ty = b.ty.clone().unwrap_or_default();
                let (l, base) = match b.init {
                    Some(init) => self.fluent(b.fi, init, depth + 1),
                    None => match self.bean(last(&ty), self.qualifier(&b), name) {
                        Some(bean) => self.fluent(bean.fi, bean.returns, depth + 1),
                        None => ("http-client", None),
                    },
                };
                (if l == "http-client" { library(&ty) } else { l }, base)
            }
            _ => ("http-client", None),
        }
    }

    fn qualifier(&self, b: &Bound<'t>) -> Option<String> {
        let src = self.src(b.fi);
        let (_, values) = annotations(b.decl, src).into_iter().find(|(n, _)| n == "Qualifier")?;
        literal(*ann_values(&values, &["value"]).first()?, src)
    }

    /// The `@Bean` an injection point of type `ty` gets: the only one of the
    /// type, else the one its `@Qualifier`, then its name, names.
    fn bean(&self, ty: &str, qualifier: Option<String>, name: &str) -> Option<&Bean<'t>> {
        let all = self.beans.get(ty)?;
        let pick = |want: &str| {
            let mut found = all.iter().filter(|b| b.name == want);
            let one = found.next()?;
            found.next().is_none().then_some(one)
        };
        match (all.as_slice(), qualifier) {
            (_, Some(q)) => pick(&q),
            ([one], None) => Some(one),
            _ => pick(name),
        }
    }

    /// A client URL put on its client's base URL; a relative URL whose base
    /// is not found gets an unknown prefix.
    fn based(url: String, base: Option<String>) -> String {
        match base {
            Some(base) if !url.contains("://") => join(&base, &url),
            None if url.starts_with('/') => format!("{{?}}{url}"),
            _ => url,
        }
    }

    /// Feign interfaces (`@FeignClient`, whose functions may be those of an
    /// interface it extends) and Retrofit interfaces (`@GET("users/{id}")`).
    fn declared_clients(&mut self) {
        let mut retrofit = Vec::new();
        for i in 0..self.decls.len() {
            let (fi, decl) = self.decls[i];
            if !is_interface(decl) {
                continue;
            }
            let src = self.src(fi);
            let anns = annotations(decl, src);
            let feign = anns.iter().find(|(a, _)| a == "FeignClient").map(|(_, v)| {
                let attr =
                    |keys: &[&str]| ann_values(v, keys).first().and_then(|x| literal(*x, src)).map(|s| placeholders(&s)).filter(|s| !s.is_empty());
                let base = match (attr(&["url"]), attr(&["name", "value", "serviceId"])) {
                    (Some(u), _) if u.contains("://") || u.starts_with('{') => u,
                    (Some(u), _) => format!("http://{u}"),
                    (None, Some(n)) => format!("http://{n}"),
                    (None, None) => String::new(),
                };
                let path = ann_values(v, &["path"]).first().map(|x| path(*x, src)).unwrap_or_default();
                if base.is_empty() { base } else { join(&base, &path) }
            });
            if let Some(base) = feign.filter(|b| !b.is_empty()) {
                for (name, params, request) in feign::requests(&base, i, |i| self.interface(i)) {
                    self.declared.entry((i, name)).or_default().push((params, request));
                }
                continue;
            }
            for f in self.members(decl, "function_declaration") {
                let fname = name_of(f, src).to_string();
                for (ann, values) in annotations(f, src) {
                    let (verb, path) = match ann.as_str() {
                        a if HTTP_VERBS.contains(&a) => (ann.clone(), ann_values(&values, &["value"]).first().and_then(|x| literal(*x, src))),
                        "HTTP" => (
                            ann_values(&values, &["method"]).first().and_then(|x| literal(*x, src)).unwrap_or_else(|| "{?}".into()),
                            ann_values(&values, &["path"]).first().and_then(|x| literal(*x, src)),
                        ),
                        _ => continue,
                    };
                    let dynamic = text(f, src).contains("@Url");
                    let Some(path) = path.or_else(|| dynamic.then(String::new)) else { continue };
                    retrofit.push((i, fname.clone(), parameters(f, src), verb, if dynamic { "{?}".to_string() } else { path }));
                }
            }
        }
        if retrofit.is_empty() {
            return;
        }
        // `retrofit.create(Api::class.java)`, `retrofit.create<Api>()`: each interface's base URL.
        let mut bases: HashMap<usize, BTreeSet<Option<String>>> = HashMap::new();
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                let Some(call) = Call::of(n, src).filter(|c| c.name == "create") else { return };
                let named = call.arg(0, "").map(|a| text(a, src).split("::").next().unwrap_or("").to_string()).or_else(|| {
                    child(n, "call_suffix").and_then(|s| child(s, "type_arguments")).map(|t| text(t, src).trim_matches(['<', '>']).to_string())
                });
                let Some(class) = named.and_then(|t| self.class(last(&t))) else { return };
                bases.entry(class).or_default().insert(call.receiver.and_then(|r| self.fluent(fi, r, 0).1));
            });
        }
        for (class, f, params, verb, path) in retrofit {
            let base = match bases.get(&class).map(|b| b.iter().collect::<Vec<_>>()) {
                Some(b) if b.len() == 1 => b[0].clone(),
                _ => None,
            };
            let url = if path == "{?}" { path } else { Self::based(format!("/{}", path.trim_start_matches('/')), base) };
            self.declared.entry((class, f)).or_default().push((params, (verb, url, "retrofit")));
        }
    }

    /// An interface as a Feign client inherits it.
    fn interface(&self, class: usize) -> Interface {
        let (fi, decl) = self.decls[class];
        let src = self.src(fi);
        let paths = |values: &Args<'t>| -> Vec<String> { ann_values(values, &["value", "path"]).iter().map(|x| path(*x, src)).collect() };
        let prefix = annotations(decl, src).into_iter().find(|(a, _)| a == "RequestMapping").map(|(_, v)| paths(&v)).unwrap_or_default();
        let methods = self.members(decl, "function_declaration").into_iter().map(|f| {
            let mut mappings = Vec::new();
            for (ann, values) in annotations(f, src) {
                let Some((_, v)) = MAPPINGS.iter().find(|(m, _)| *m == ann) else { continue };
                let mut verbs = vec![v.to_string()];
                if v.is_empty() {
                    verbs = ann_values(&values, &["method"]).iter().map(|x| verb(Some(*x), src)).collect();
                    if verbs.is_empty() {
                        verbs.push("GET".into());
                    }
                }
                let mut paths = paths(&values);
                if paths.is_empty() {
                    paths.push(String::new());
                }
                mappings.push((verbs, paths));
            }
            Method {
                name: name_of(f, src).to_string(),
                parameters: parameters(f, src),
                generics: generics(f, src),
                body: child(f, "function_body").is_some(),
                mappings,
            }
        });
        Interface { prefix, generics: generics(decl, src), parents: self.parents(class), methods: methods.collect() }
    }

    /// The interfaces an interface extends.
    fn parents(&self, class: usize) -> Vec<Option<usize>> {
        // The classes around a declaration, the outermost first.
        let around = |i: usize| {
            let (fi, decl) = self.decls[i];
            let mut out: Vec<String> =
                std::iter::successors(class_of(decl), |c| class_of(*c)).map(|c| name_of(c, self.src(fi)).to_string()).collect();
            out.reverse();
            out
        };
        let (fi, decl) = self.decls[class];
        let src = self.src(fi);
        let Scope { package, imports, stars } = Scope::of(&self.files[fi]);
        let names = Names { package, around: around(class), imports, stars };
        let module = |i: usize| service(&self.files[self.decls[i].0].rel);
        let full = |i: usize| {
            let (fi, decl) = self.decls[i];
            let outer = around(i).iter().fold(Scope::of(&self.files[fi]).package, |full, c| dotted(&full, c));
            dotted(&outer, name_of(decl, self.src(fi)))
        };
        let supers = named_children(decl).into_iter().filter(|s| s.kind() == "delegation_specifier").filter_map(|s| child(s, "user_type"));
        supers
            .map(|t| {
                let written: String = type_text(t, src).split_whitespace().collect();
                // An alias (`import shop.CardApi as Api`) stands for another name.
                let imported = names.imports.iter().find(|(n, _)| *n == written).map_or(written.as_str(), |(_, full)| full);
                let named = self.by_name.get(last(imported))?.iter().filter(|&&i| i != class && is_interface(self.decls[i].1));
                let all: Vec<_> = named.map(|&i| (i, full(i), module(i))).collect();
                feign::meant(&written, &names, module(class), &all)
            })
            .collect()
    }

    /// Spring routes and Ktor routes.
    fn routes(&self, flow: &mut Flow) {
        #[allow(clippy::type_complexity)]
        let mut found: Vec<(String, String, marco_graph::Location, Result<String, Node<'t>>, usize, &str)> = Vec::new();
        for &(fi, decl) in self.decls.iter().filter(|(_, d)| !is_interface(*d)) {
            let src = self.src(fi);
            let anns = annotations(decl, src);
            if anns.iter().any(|(a, _)| a == "FeignClient") {
                continue;
            }
            let prefixes: Vec<String> = anns
                .iter()
                .find(|(a, _)| a == "RequestMapping")
                .map(|(_, v)| ann_values(v, &["value", "path"]).iter().filter_map(|x| literal(*x, src)).collect())
                .filter(|p: &Vec<String>| !p.is_empty())
                .unwrap_or_else(|| vec![String::new()]);
            for f in self.members(decl, "function_declaration") {
                for (ann, values) in annotations(f, src) {
                    let Some((_, v)) = MAPPINGS.iter().find(|(m, _)| *m == ann) else { continue };
                    let verbs: Vec<String> = if v.is_empty() {
                        let given: Vec<String> = ann_values(&values, &["method"]).iter().map(|x| verb(Some(*x), src)).collect();
                        if given.is_empty() { vec!["*".into()] } else { given }
                    } else {
                        vec![v.to_string()]
                    };
                    let mut paths: Vec<String> = ann_values(&values, &["value", "path"]).iter().filter_map(|x| literal(*x, src)).collect();
                    if paths.is_empty() {
                        paths.push(String::new());
                    }
                    let Some(name) = child(f, "simple_identifier") else { continue };
                    let Some(handler) = caller(&self.files[fi], name, flow) else { continue };
                    for prefix in &prefixes {
                        for path in &paths {
                            for verb in &verbs {
                                found.push((verb.clone(), spring_path(prefix, path), loc(&self.files[fi], f), Ok(handler.clone()), fi, "spring"));
                            }
                        }
                    }
                }
            }
        }
        // Ktor: `get("/x") { ... }` inside `routing { route("/api") { ... } }`, or inside a
        // `fun Route.x()` that such a block calls.
        let ktor = Ktor::new(self.files);
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            if !src.contains("routing") && !src.contains("Route.") {
                continue;
            }
            walk(file.tree_root(), &mut |n| {
                let Some(call) = Call::of(n, src) else { return };
                let (Some(path), Some(lambda)) = (route_path(&call, src), call.lambda) else { return };
                for prefix in ktor.prefixes(fi, n, 0) {
                    found.push((call.name.to_ascii_uppercase(), spring_path(&prefix, &path), loc(file, n), Err(lambda), fi, "ktor"));
                }
            });
        }
        let services: BTreeSet<Option<&str>> = found.iter().map(|r| service(&self.files[r.4].rel)).collect();
        let qualify = services.len() > 1;
        for (verb, path, at, handler, fi, framework) in found {
            let handler = match handler {
                Ok(h) => h,
                Err(n) => caller(&self.files[fi], n, flow).unwrap_or_default(),
            };
            flow.http_route(&verb, &path, at, &handler, framework, service(&self.files[fi].rel).filter(|_| qualify));
        }
    }

    /// HTTP client calls.
    fn clients(&self, flow: &mut Flow) {
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            let mut found: Vec<(Node, String, String, &str)> = Vec::new();
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "call_expression" {
                    return;
                }
                // OkHttp `Request.Builder().url(u).post(b).build()` and the JDK's `HttpRequest.newBuilder()...`
                let callee = n.named_child(0).map(|c| text(c, src)).unwrap_or("");
                if callee == "Request.Builder" || callee == "HttpRequest.newBuilder" {
                    let okhttp = callee == "Request.Builder";
                    let first = Call::of(n, src).and_then(|c| c.arg(0, ""));
                    let mut url = first.map(|u| self.url(fi, u, 0));
                    let mut method = "GET".to_string();
                    let mut cur = n;
                    while let Some(nav) = cur.parent().filter(|p| p.kind() == "navigation_expression" && p.named_child(0) == Some(cur))
                        && let Some(call) = nav.parent().filter(|p| p.kind() == "call_expression")
                        && let Some(c) = Call::of(call, src)
                    {
                        match c.name.as_str() {
                            "url" | "uri" => url = c.arg(0, "").map(|u| self.url(fi, u, 0)),
                            "method" => method = verb(c.arg(0, ""), src),
                            m if HTTP_VERBS.contains(&m.to_ascii_uppercase().as_str()) && (okhttp || m == m.to_ascii_uppercase()) => {
                                method = m.to_ascii_uppercase()
                            }
                            _ => {}
                        }
                        cur = call;
                    }
                    if let Some(url) = url {
                        found.push((cur, method, url, if okhttp { "okhttp" } else { "java-http" }));
                    }
                    return;
                }
                let Some(call) = Call::of(n, src) else { return };
                let Some(receiver) = call.receiver else { return };
                // `restTemplate.getForObject(url, ...)`
                if let Some((_, v)) = REST_TEMPLATE.iter().find(|(m, _)| *m == call.name)
                    && self.receiver_type(fi, receiver).is_some_and(|t| t.contains("RestTemplate"))
                    && let Some(u) = call.arg(0, "url")
                {
                    let method = if v.is_empty() { verb(call.arg(1, "method"), src) } else { v.to_string() };
                    let url = Self::based(self.url(fi, u, 0), self.fluent(fi, receiver, 0).1);
                    found.push((n, method, url, "resttemplate"));
                    return;
                }
                // `client.get().uri("/orders/{id}", id)`
                if call.name == "uri"
                    && let Some(inner) = Call::of(receiver, src)
                    && let Some(base_receiver) = inner.receiver
                {
                    let method = if VERBS.contains(&inner.name.as_str()) && inner.args.is_empty() {
                        inner.name.to_ascii_uppercase()
                    } else if inner.name == "method" {
                        verb(inner.arg(0, ""), src)
                    } else {
                        return;
                    };
                    let mut chain = Some(base_receiver);
                    while let Some(c) = chain.and_then(|c| Call::of(c, src)) {
                        if PREDICATES.contains(&c.name.as_str()) {
                            return; // a Spring Cloud Gateway route forwards requests; it does not make this one
                        }
                        chain = c.receiver;
                    }
                    let Some(first) = call.arg(0, "") else { return };
                    let url = if first.kind() == "lambda_literal" || first.kind() == "annotated_lambda" {
                        self.uri_lambda(fi, first)
                    } else {
                        self.url(fi, first, 0)
                    };
                    let (library, base) = self.fluent(fi, base_receiver, 0);
                    found.push((n, method, Self::based(url, base), library));
                    return;
                }
                // Ktor: `client.get("http://orders/x")`, `client.request(url) { method = HttpMethod.Post }`
                if (VERBS.contains(&call.name.as_str()) || call.name == "request")
                    && self.receiver_type(fi, receiver).is_some_and(|t| last(&t) == "HttpClient" || t.starts_with("HttpClient"))
                {
                    let mut method = if call.name == "request" { "GET".to_string() } else { call.name.to_ascii_uppercase() };
                    let mut url = call.arg(0, "urlString").map(|u| self.url(fi, u, 0));
                    if let Some(l) = call.lambda {
                        walk(l, &mut |c| {
                            if c.kind() == "assignment" && text(c, src).trim_start().starts_with("method") {
                                method = verb(named_children(c).last().copied(), src);
                            }
                            if url.is_none()
                                && let Some(inner) = Call::of(c, src)
                                && inner.name == "url"
                                && inner.receiver.is_none()
                            {
                                url = inner.arg(0, "").map(|u| self.url(fi, u, 0));
                            }
                        });
                    }
                    let Some(url) = url else { return };
                    let (_, base) = self.fluent(fi, receiver, 0);
                    found.push((n, method, Self::based(url, base), "ktor"));
                    return;
                }
                // A Feign or Retrofit interface's function.
                if let Some(ty) = self.receiver_type(fi, receiver)
                    && let Some(class) = self.class(last(&ty))
                    && let Some(requests) = self.declared.get(&(class, call.name.clone()))
                {
                    let given = call.args.len() + usize::from(call.lambda.is_some());
                    let named: Vec<&str> = call.args.iter().filter_map(|(k, _)| k.as_deref()).collect();
                    for (method, url, library) in overloads(requests, given, &named) {
                        found.push((n, method.clone(), url.clone(), library));
                    }
                }
            });
            for (n, method, url, library) in found {
                let Some(from) = caller(file, n, flow) else { continue };
                flow.http_call(&from, &method, &url, loc(file, n), library, one_line(text(n, src), 100));
            }
        }
    }

    /// `{ it.path("/orders/{id}").build(id) }`: the paths a URI builder lambda adds.
    fn uri_lambda(&self, fi: usize, lambda: Node<'t>) -> String {
        let src = self.src(fi);
        let mut paths = Vec::new();
        walk(lambda, &mut |n| {
            if let Some(c) = Call::of(n, src)
                && matches!(c.name.as_str(), "path" | "pathSegment")
                && let Some(p) = c.arg(0, "")
            {
                paths.push((n.end_byte(), self.url(fi, p, 0)));
            }
        });
        paths.sort_by_key(|p| p.0);
        paths.into_iter().fold(String::new(), |acc, (_, p)| join(&acc, &p))
    }
}

/// A path given in an annotation.
fn path(v: Node, src: &str) -> String {
    literal(v, src).map_or_else(|| UNKNOWN_PATH.into(), |p| placeholders(&p))
}

/// A function's parameters.
fn parameters(f: Node, src: &str) -> Vec<Parameter> {
    let mut out: Vec<Parameter> = Vec::new();
    let mut rest = false;
    for c in child(f, "function_value_parameters").map(children).unwrap_or_default() {
        match c.kind() {
            "parameter_modifiers" => rest = text(c, src).split_whitespace().any(|w| w == "vararg"),
            "parameter" => {
                let ty = named_children(c).last().map(|t| text(*t, src).to_string()).unwrap_or_default();
                out.push(Parameter { name: name_of(c, src).to_string(), ty, optional: false, rest: std::mem::take(&mut rest) });
            }
            // `size: Int = 20`
            "=" => out.iter_mut().last().into_iter().for_each(|p| p.optional = true),
            _ => {}
        }
    }
    out
}

/// The names of a declaration's type parameters: `T` of `<T : Card>`.
fn generics(decl: Node, src: &str) -> Vec<String> {
    let list = child(decl, "type_parameters").map(named_children).unwrap_or_default();
    list.into_iter().filter_map(|t| child(t, "type_identifier")).map(|t| text(t, src).to_string()).collect()
}

/// What a function returns: its expression body, or its last `return`.
fn returned(f: Node) -> Option<Node> {
    let body = child(f, "function_body")?;
    let first = body.named_child(0)?;
    if first.kind() != "statements" {
        return Some(first);
    }
    let mut found = None;
    walk(first, &mut |n| {
        if n.kind() == "jump_expression" && n.child(0).is_some_and(|c| c.kind() == "return") {
            found = n.named_child(0).or(found);
        }
    });
    found
}

/// The function a node sits in, as a flow function: a named one, a Ktor
/// route's handler, or what runs when an object is made.
pub(super) fn caller(file: &SourceFile, n: Node, flow: &mut Flow) -> Option<String> {
    let src = file.text.as_str();
    let mut cur = n.parent();
    while let Some(p) = cur {
        let runs = matches!(p.kind(), "function_declaration" | "secondary_constructor" | "anonymous_initializer");
        if runs || route_name(p, src).is_some() {
            let (name, owner) = trigger_of(n, src);
            let id = crate::lang::fn_id(&file.rel, owner.as_deref(), &name);
            flow.function(&id, &owner.map_or_else(|| name.clone(), |o| format!("{o}.{name}")), loc(file, p));
            return Some(id);
        }
        cur = p.parent();
    }
    None
}

/// The path of a call that has the form of a Ktor route: `get("/x") { ... }`, `get { ... }`.
fn route_path(call: &Call, src: &str) -> Option<String> {
    if call.receiver.is_some() || call.lambda.is_none() || !VERBS.contains(&call.name.as_str()) {
        return None;
    }
    call.arg(0, "path").and_then(|a| literal(a, src)).or_else(|| call.args.is_empty().then(String::new))
}

/// What a Ktor route's handler is called: `POST /orders/:id`, with the path as far as its own function shows it.
pub(super) fn route_name(n: Node, src: &str) -> Option<String> {
    let call = Call::of(n, src)?;
    let path = route_path(&call, src)?;
    let mut segments = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if let Some(outer) = Call::of(p, src).filter(|c| c.receiver.is_none() && c.lambda.is_some()) {
            match outer.name.as_str() {
                "route" => segments.extend(outer.arg(0, "path").and_then(|a| literal(a, src))),
                "routing" => break,
                // `get("key") { }` in a handler asks a cache or a client.
                _ if route_path(&outer, src).is_some() => return None,
                _ => {}
            }
        }
        if p.kind() == "function_declaration" && Ktor::extends_route(p, src) {
            break;
        }
        cur = p.parent();
    }
    cur?;
    Some(format!("{} {}", call.name.to_ascii_uppercase(), spring_path(&Ktor::joined(String::new(), &segments), &path)))
}

pub(super) fn flow(files: &[SourceFile], graph: &Graph) -> Flow {
    let mut flow = Flow::default();
    let cx = Cx::new(files);
    cx.routes(&mut flow);
    cx.clients(&mut flow);
    calls::calls(files, &mut flow);
    flow.prune(graph);
    flow
}

/// Where Ktor routes sit: `routing` blocks, and the `fun Route.x()` functions called in them.
struct Ktor<'t> {
    files: &'t [SourceFile],
    /// Name of a `Route` extension function → the receiver-less calls of it: (file, call).
    calls: HashMap<String, Vec<(usize, Node<'t>)>>,
}

impl<'t> Ktor<'t> {
    fn new(files: &'t [SourceFile]) -> Self {
        let mut names = BTreeSet::new();
        for file in files {
            let src = file.text.as_str();
            if !src.contains("Route.") {
                continue;
            }
            walk(file.tree_root(), &mut |n| {
                if n.kind() == "function_declaration" && Self::extends_route(n, src) {
                    names.insert(name_of(n, src).to_string());
                }
            });
        }
        let mut calls: HashMap<String, Vec<(usize, Node<'t>)>> = HashMap::new();
        if !names.is_empty() {
            for (fi, file) in files.iter().enumerate() {
                let src = file.text.as_str();
                walk(file.tree_root(), &mut |n| {
                    if let Some(c) = Call::of(n, src).filter(|c| c.receiver.is_none() && names.contains(&c.name)) {
                        calls.entry(c.name).or_default().push((fi, n));
                    }
                });
            }
        }
        Ktor { files, calls }
    }

    fn extends_route(f: Node, src: &str) -> bool {
        child(f, "receiver_type").is_some_and(|r| matches!(text(r, src).trim(), "Route" | "Routing"))
    }

    /// The path prefixes a route at `n` is served under; none when it is not in a routing tree.
    fn prefixes(&self, fi: usize, n: Node<'t>, depth: usize) -> Vec<String> {
        let src = self.files[fi].text.as_str();
        let mut segments = Vec::new();
        let mut cur = n.parent();
        while let Some(p) = cur {
            if let Some(outer) = Call::of(p, src).filter(|c| c.receiver.is_none() && c.lambda.is_some()) {
                match outer.name.as_str() {
                    "route" => segments.extend(outer.arg(0, "path").and_then(|a| literal(a, src))),
                    "routing" => return vec![Self::joined(String::new(), &segments)],
                    _ if route_path(&outer, src).is_some() => return Vec::new(),
                    _ => {}
                }
            }
            if p.kind() == "function_declaration" && Self::extends_route(p, src) {
                let sites = self.calls.get(name_of(p, src)).map(Vec::as_slice).unwrap_or_default();
                // Called nowhere we can see (or too deep): served from the root.
                if sites.is_empty() || depth >= 8 {
                    return vec![Self::joined(String::new(), &segments)];
                }
                let mut out: Vec<String> = sites
                    .iter()
                    .filter(|(sf, site)| !(*sf == fi && site.id() == n.id()))
                    .flat_map(|(sf, site)| self.prefixes(*sf, *site, depth + 1))
                    .map(|outer| Self::joined(outer, &segments))
                    .collect();
                out.sort();
                out.dedup();
                return out;
            }
            cur = p.parent();
        }
        Vec::new()
    }

    /// `outer` followed by `segments`, which were gathered innermost first.
    fn joined(outer: String, segments: &[String]) -> String {
        segments.iter().rev().fold(outer, |acc, s| join(&acc, s))
    }
}
