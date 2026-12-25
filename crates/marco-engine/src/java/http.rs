//! Java HTTP clients: Spring's `RestTemplate`, the fluent `WebClient` and
//! `RestClient`, declarative `@FeignClient` interfaces, and the JDK's
//! `HttpRequest` builder, with the URL each call names, so a call can be
//! matched to the route another service declares.
//!
//! URLs are read without running anything: string literals, `+`, constants,
//! locals, fields set where they are declared or in a constructor,
//! `String.format`, `UriComponentsBuilder` chains, and methods of the same
//! class that return a URL. Configuration reads
//! become `{env:NAME}` placeholders that the calling service's configuration
//! fills in later: `@Value("${orders.url}")` on a field or constructor
//! parameter, getters of a `@ConfigurationProperties` class, `System.getenv`
//! and `environment.getProperty`. Anything else stays a placeholder: `{name}`
//! for a variable, `{?}` otherwise.

use std::collections::HashMap;

use tree_sitter::Node;

use super::constants::{Constants, classes_of};
use super::domains::package_of;
use super::flow::{Class, DECLS, MAPPINGS, caller, declaration, simple_type, type_of};
use super::gateway::Forward;
use super::{annotations, arguments};
use crate::feign::{self, Declared, Interface, Method, Names, Parameter, Request, UNKNOWN_PATH, overloads};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};
use marco_graph::Location;

/// `RestTemplate` methods and the HTTP method each sends (`""`: given as an argument).
pub(crate) const REST_TEMPLATE: [(&str, &str); 12] = [
    ("getForObject", "GET"),
    ("getForEntity", "GET"),
    ("postForObject", "POST"),
    ("postForEntity", "POST"),
    ("postForLocation", "POST"),
    ("put", "PUT"),
    ("patchForObject", "PATCH"),
    ("delete", "DELETE"),
    ("headForHeaders", "HEAD"),
    ("optionsForAllow", "OPTIONS"),
    ("exchange", ""),
    ("execute", ""),
];
const TEMPLATES: [&str; 5] = ["RestTemplate", "TestRestTemplate", "OAuth2RestTemplate", "RestOperations", "OAuth2RestOperations"];
/// The verbs of the fluent clients: `webClient.get().uri(...)`.
pub(crate) const VERBS: [&str; 7] = ["get", "post", "put", "patch", "delete", "head", "options"];

/// Spring placeholders in an annotation value as `{env:...}` markers:
/// `${orders.url}` → `{env:orders.url}`, `${orders.url:http://x}` → `{env:orders.url=http://x}`.
pub(crate) fn placeholders(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let body = &rest[i + 2..];
        let mut level = 1;
        let mut end = None;
        for (j, c) in body.char_indices() {
            match c {
                '{' => level += 1,
                '}' => {
                    level -= 1;
                    if level == 0 {
                        end = Some(j);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else {
            out.push_str(&rest[i..]);
            return out;
        };
        let inner = &body[..end];
        match inner.split_once(':') {
            Some((n, d)) if !d.is_empty() && !d.contains("${") => out.push_str(&format!("{{env:{}={d}}}", n.trim())),
            Some((n, _)) => out.push_str(&format!("{{env:{}}}", n.trim())),
            None => out.push_str(&format!("{{env:{}}}", inner.trim())),
        }
        rest = &body[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Spring Cloud Gateway predicates: `r.path("/orders/**").and().method("POST").uri(...)`.
const PREDICATES: [&str; 8] = ["and", "or", "path", "host", "header", "query", "predicate", "remoteAddr"];

/// Is a receiver chain a gateway route's predicates rather than an HTTP client?
fn gateway(mut n: Node, src: &str) -> bool {
    while n.kind() == "method_invocation" {
        if PREDICATES.contains(&method_name(n, src)) {
            return true;
        }
        let Some(o) = n.child_by_field_name("object") else { return false };
        n = o;
    }
    false
}

/// `base` and `path` joined by one slash; an empty side adds nothing.
pub(crate) fn join(base: &str, path: &str) -> String {
    match (base.is_empty(), path.is_empty()) {
        (true, _) => path.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/')),
    }
}

/// The HTTP method an argument names: `HttpMethod.POST`, `"POST"`.
fn verb_arg(n: Option<Node>, src: &str) -> String {
    let Some(n) = n else { return "{?}".into() };
    let v = text(n, src).rsplit('.').next().unwrap_or("").trim_matches('"').to_ascii_uppercase();
    if ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS"].contains(&v.as_str()) { v } else { "{?}".into() }
}

fn args(n: Node) -> Vec<Node> {
    n.child_by_field_name("arguments").map(named_children).unwrap_or_default()
}

fn method_name<'s>(n: Node, src: &'s str) -> &'s str {
    n.child_by_field_name("name").map(|v| text(v, src)).unwrap_or("")
}

/// A method's parameters.
fn parameters(method: Node, src: &str) -> Vec<Parameter> {
    let list = method.child_by_field_name("parameters").map(named_children).unwrap_or_default();
    let list = list.into_iter().filter(|p| matches!(p.kind(), "formal_parameter" | "spread_parameter"));
    list.map(|p| {
        let rest = p.kind() == "spread_parameter";
        let ty = p.child_by_field_name("type").or_else(|| named_children(p).into_iter().find(|c| c.kind() != "modifiers"));
        Parameter { name: String::new(), ty: ty.map(|t| text(t, src).to_string()).unwrap_or_default(), optional: false, rest }
    })
    .collect()
}

/// The names of a declaration's type parameters: `T` of `<T extends Card>`.
fn generics(decl: Node, src: &str) -> Vec<String> {
    let list = named_children(decl).into_iter().find(|c| c.kind() == "type_parameters").map(named_children).unwrap_or_default();
    list.into_iter().filter_map(|t| named_children(t).into_iter().find(|c| c.kind() == "type_identifier")).map(|t| text(t, src).to_string()).collect()
}

pub(super) struct Http<'a, 't> {
    files: &'t [SourceFile],
    classes: &'a [Class<'t>],
    consts: &'a Constants<'t>,
    by_name: HashMap<&'a str, Vec<usize>>,
    decls: Vec<(&'a str, &'a str)>,
    packages: Vec<String>,
    /// Class → its `@ConfigurationProperties` prefix.
    props: HashMap<usize, String>,
    declared: Declared,
    /// `@Bean` methods by the simple type they return.
    beans: HashMap<String, Vec<Bean<'t>>>,
}

/// A `@Bean` method: the bean's name and what the method returns.
struct Bean<'t> {
    fi: usize,
    name: String,
    returns: Node<'t>,
}

/// What a method returns: every `return`, outside nested lambdas and classes.
fn returns(method: Node) -> Vec<Node> {
    fn visit<'t>(n: Node<'t>, found: &mut Vec<Node<'t>>) {
        for c in named_children(n) {
            match c.kind() {
                "lambda_expression" | "class_body" | "class_declaration" => {}
                "return_statement" => found.extend(c.named_child(0)),
                _ => visit(c, found),
            }
        }
    }
    let mut found = Vec::new();
    if let Some(body) = method.child_by_field_name("body") {
        visit(body, &mut found);
    }
    found
}

/// The last `return` of a method.
fn returned(method: Node) -> Option<Node> {
    returns(method).pop()
}

/// `{name}` placeholders replaced by the values given for them, once each.
fn fill(url: &str, values: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut rest = url;
    while let Some(i) = rest.find('{') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest.find('}').map_or(rest.len(), |e| e + 1);
        let name = rest[..end].trim_matches(['{', '}']);
        out.push_str(values.iter().find(|(n, _)| *n == name).map_or(&rest[..end], |(_, v)| v));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

impl<'a, 't> Http<'a, 't> {
    pub fn new(files: &'t [SourceFile], classes: &'a [Class<'t>], consts: &'a Constants<'t>) -> Self {
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, c) in classes.iter().enumerate() {
            by_name.entry(c.name.as_str()).or_default().push(i);
        }
        let mut http = Http {
            files,
            classes,
            consts,
            by_name,
            decls: classes.iter().map(|c| (c.package.as_str(), c.name.as_str())).collect(),
            packages: files.iter().map(package_of).collect(),
            props: HashMap::new(),
            declared: HashMap::new(),
            beans: HashMap::new(),
        };
        for (i, c) in classes.iter().enumerate() {
            let file = &files[c.file];
            let src = file.text.as_str();
            for m in c.ordered() {
                let Some((_, a)) = annotations(m, src).into_iter().find(|(n, _)| n == "Bean") else { continue };
                let (Some(ty), Some(returns)) = (m.child_by_field_name("type").and_then(|t| simple_type(text(t, src))), returned(m)) else {
                    continue;
                };
                let name = arguments(a, &["value", "name"], src)
                    .first()
                    .and_then(|v| consts.value(c.file, *v))
                    .unwrap_or_else(|| method_name(m, src).to_string());
                // `@Bean @ConfigurationProperties(prefix = "clients.orders") OrdersProps ordersProps()`
                if let Some((_, cp)) = annotations(m, src).into_iter().find(|(n, _)| n == "ConfigurationProperties")
                    && let Some(prefix) = arguments(cp, &["prefix", "value"], src).first().and_then(|v| consts.value(c.file, *v))
                    && let Some(class) = http.resolve(c.file, &ty)
                {
                    http.props.entry(class).or_insert(prefix);
                }
                http.beans.entry(ty).or_default().push(Bean { fi: c.file, name, returns });
            }
            let Some(decl) = declaration(file, c) else { continue };
            for (ann, a) in annotations(decl, src) {
                match ann.as_str() {
                    "ConfigurationProperties" => {
                        if let Some(prefix) = arguments(a, &["prefix", "value"], src).first().and_then(|v| consts.value(c.file, *v)) {
                            http.props.insert(i, prefix);
                        }
                    }
                    "FeignClient" if c.interface => http.feign_client(i, a),
                    _ => {}
                }
            }
        }
        http.retrofit();
        http
    }

    fn src(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The requests a call to a Feign or Retrofit interface's method sends.
    pub fn declared(&self, class: usize, method: &str, call: Node) -> Option<impl Iterator<Item = &Request>> {
        let given = args(call).iter().filter(|a| !a.kind().ends_with("comment")).count();
        self.declared.get(&(class, method.to_string())).map(|requests| overloads(requests, given, &[]))
    }

    /// Retrofit interfaces: `@GET("users/{id}")` on each method, and the base
    /// URL of the `Retrofit` that makes them (`builder.baseUrl(url)...create(Api.class)`).
    fn retrofit(&mut self) {
        let mut found = Vec::new();
        for (i, c) in self.classes.iter().enumerate().filter(|(_, c)| c.interface) {
            let file = &self.files[c.file];
            let src = file.text.as_str();
            let Some(decl) = declaration(file, c) else { continue };
            let Some(body) = decl.child_by_field_name("body") else { continue };
            for m in named_children(body).into_iter().filter(|m| m.kind() == "method_declaration") {
                for (ann, a) in annotations(m, src) {
                    let (verb, path) = match ann.as_str() {
                        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" => {
                            (ann.clone(), arguments(a, &["value"], src).first().and_then(|v| self.consts.value(c.file, *v)))
                        }
                        "HTTP" => (
                            arguments(a, &["method"], src).first().and_then(|v| self.consts.value(c.file, *v)).unwrap_or_else(|| "{?}".into()),
                            arguments(a, &["path"], src).first().and_then(|v| self.consts.value(c.file, *v)),
                        ),
                        _ => continue,
                    };
                    // JAX-RS uses `@GET` too, without a path; a Retrofit method names one or takes `@Url`.
                    let dynamic = text(m, src).contains("@Url");
                    let Some(path) = path.or_else(|| dynamic.then(String::new)) else { continue };
                    found.push((i, method_name(m, src).to_string(), parameters(m, src), verb, if dynamic { "{?}".to_string() } else { path }));
                }
            }
        }
        if found.is_empty() {
            return;
        }
        // `retrofit.create(Api.class)`: the base URL of each interface's Retrofit.
        let mut bases: HashMap<usize, Vec<Option<String>>> = HashMap::new();
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "method_invocation" || method_name(n, src) != "create" {
                    return;
                }
                let Some(ty) = args(n).first().filter(|a| a.kind() == "class_literal").and_then(|a| a.named_child(0)) else { return };
                let Some(class) = self.resolve(fi, text(ty, src)) else { return };
                let base = n.child_by_field_name("object").and_then(|o| self.fluent(fi, o, 0).1);
                bases.entry(class).or_default().push(base);
            });
        }
        for (class, method, params, verb, path) in found {
            let mut known: Vec<&Option<String>> = bases.get(&class).map(|b| b.iter().collect()).unwrap_or_default();
            known.sort();
            known.dedup();
            let base = match known.as_slice() {
                [Some(one)] => Some(one.clone()),
                _ => None,
            };
            let url = if path == "{?}" { path } else { self.based(format!("/{}", path.trim_start_matches('/')), base) };
            self.declared.entry((class, method)).or_default().push((params, (verb, url, "retrofit")));
        }
    }

    /// A Feign client's base URL is its `url`, else `http://<name>` for
    /// service discovery to find; then its `path`, its `@RequestMapping`, and
    /// each method's mapping. The methods may be those of an interface it
    /// extends, often shared with the controller that serves them; that
    /// interface's `@RequestMapping` is then the one that counts (`feign.rs`).
    fn feign_client(&mut self, class: usize, args: Option<Node<'t>>) {
        let fi = self.classes[class].file;
        let src = self.src(fi);
        let attr = |keys: &[&str]| arguments(args, keys, src).first().and_then(|v| self.consts.value(fi, *v)).map(|v| placeholders(&v));
        let base = match (attr(&["url"]).filter(|u| !u.is_empty()), attr(&["name", "value", "serviceId"]).filter(|n| !n.is_empty())) {
            (Some(url), _) if url.contains("://") || url.starts_with('{') => url,
            (Some(url), _) => format!("http://{url}"),
            (None, Some(name)) => format!("http://{name}"),
            (None, None) => return,
        };
        let path = arguments(args, &["path"], src).first().map(|v| self.path(fi, *v));
        let base = join(&base, &path.unwrap_or_default());
        for (name, params, request) in feign::requests(&base, class, |i| self.interface(i)) {
            self.declared.entry((class, name)).or_default().push((params, request));
        }
    }

    /// A path given in an annotation.
    fn path(&self, fi: usize, v: Node) -> String {
        self.consts.value(fi, v).map_or_else(|| UNKNOWN_PATH.into(), |p| placeholders(&p))
    }

    /// An interface as a Feign client inherits it.
    fn interface(&self, class: usize) -> Interface {
        let c = &self.classes[class];
        let (fi, src) = (c.file, self.src(c.file));
        let Some(decl) = declaration(&self.files[fi], c) else {
            return Interface { prefix: Vec::new(), generics: Vec::new(), parents: Vec::new(), methods: Vec::new() };
        };
        let paths = |a: Option<Node>| -> Vec<String> { arguments(a, &["value", "path"], src).iter().map(|v| self.path(fi, *v)).collect() };
        let prefix = annotations(decl, src).into_iter().find(|(n, _)| n == "RequestMapping").map(|(_, a)| paths(a)).unwrap_or_default();
        let methods = decl.child_by_field_name("body").map(named_children).unwrap_or_default();
        let methods = methods.into_iter().filter(|m| m.kind() == "method_declaration").map(|m| {
            let mut mappings = Vec::new();
            for (ann, a) in annotations(m, src) {
                let Some((_, verb)) = MAPPINGS.iter().find(|(n, _)| *n == ann) else { continue };
                let mut verbs = vec![verb.to_string()];
                if verb.is_empty() {
                    verbs = arguments(a, &["method"], src).iter().map(|v| verb_arg(Some(*v), src)).collect();
                    if verbs.is_empty() {
                        verbs.push("GET".into());
                    }
                }
                let mut paths = paths(a);
                if paths.is_empty() {
                    paths.push(String::new());
                }
                mappings.push((verbs, paths));
            }
            Method {
                name: method_name(m, src).to_string(),
                parameters: parameters(m, src),
                generics: generics(m, src),
                body: m.child_by_field_name("body").is_some(),
                mappings,
            }
        });
        Interface { prefix, generics: generics(decl, src), parents: self.parents(class, decl), methods: methods.collect() }
    }

    /// The interfaces an interface extends.
    fn parents(&self, class: usize, decl: Node) -> Vec<Option<usize>> {
        let fi = self.classes[class].file;
        let src = self.src(fi);
        let extended =
            named_children(decl).into_iter().filter(|c| c.kind() == "extends_interfaces").flat_map(named_children).flat_map(named_children);
        let around = classes_of(decl, src).into_iter().map(str::to_string).collect();
        let mut names = Names { package: self.packages[fi].clone(), around, imports: Vec::new(), stars: Vec::new() };
        for imp in named_children(self.files[fi].tree_root()).into_iter().filter(|n| n.kind() == "import_declaration") {
            let parts = named_children(imp);
            let Some(path) = parts.iter().find(|c| matches!(c.kind(), "scoped_identifier" | "identifier")) else { continue };
            let path: String = text(*path, src).split_whitespace().collect();
            if parts.iter().any(|c| c.kind() == "asterisk") {
                names.stars.push(path);
            } else {
                names.imports.push((path.rsplit('.').next().unwrap_or(&path).to_string(), path));
            }
        }
        let module = |i: usize| super::flow::service(&self.files[self.classes[i].file].rel);
        let full = |i: usize| {
            let c = &self.classes[i];
            let mut parts = vec![c.package.as_str()];
            parts.extend(declaration(&self.files[c.file], c).map(|d| classes_of(d, self.src(c.file))).unwrap_or_default());
            parts.push(&c.name);
            parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(".")
        };
        extended
            .filter(|t| !t.kind().ends_with("comment"))
            .map(|t| {
                let written: String = text(t, src).split('<').next().unwrap_or("").split_whitespace().collect();
                let named = self.by_name.get(written.rsplit('.').next()?)?.iter().filter(|&&i| i != class && self.classes[i].interface);
                let all: Vec<_> = named.map(|&i| (i, full(i), module(i))).collect();
                feign::meant(&written, &names, module(class), &all)
            })
            .collect()
    }

    /// The class (by index) declared around `n` in file `fi`.
    fn class_at(&self, fi: usize, n: Node) -> Option<usize> {
        let src = self.src(fi);
        let mut cur = n.parent();
        while let Some(p) = cur {
            if DECLS.contains(&p.kind()) {
                let name = p.child_by_field_name("name").map(|v| text(v, src))?;
                return self.classes.iter().position(|c| c.file == fi && c.name == name);
            }
            cur = p.parent();
        }
        None
    }

    /// The declared simple type of a receiver: a local, parameter or field
    /// (`name` or `this.name`).
    fn receiver_type(&self, fi: usize, object: Node) -> Option<String> {
        let src = self.src(fi);
        let name = match object.kind() {
            "identifier" => text(object, src),
            "field_access" if object.child_by_field_name("object").is_some_and(|o| o.kind() == "this") => {
                text(object.child_by_field_name("field")?, src)
            }
            "object_creation_expression" => return object.child_by_field_name("type").and_then(|t| simple_type(text(t, src))),
            _ => return None,
        };
        let here = self.class_at(fi, object).map(|h| &self.classes[h]);
        type_of(name, object, src, here, &self.by_name, self.classes)
    }

    fn resolve(&self, fi: usize, ty: &str) -> Option<usize> {
        super::resolve(&self.decls, &self.files[fi], &self.packages[fi], ty)
    }

    /// HTTP calls through `RestTemplate`, `WebClient`/`RestClient` and `HttpRequest`.
    pub fn clients(&self, flow: &mut Flow) {
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            if !["Template", "RestOperations", "Client", "HttpRequest", "uri(", "Request.Builder"].iter().any(|w| src.contains(w)) {
                continue;
            }
            let mut found: Vec<(Node, String, String, &str)> = Vec::new();
            walk(file.tree_root(), &mut |n| {
                // OkHttp: `new Request.Builder().url(url).post(body).build()`
                if n.kind() == "object_creation_expression"
                    && n.child_by_field_name("type").is_some_and(|t| text(t, src).ends_with("Request.Builder"))
                {
                    let (mut url, mut verb) = (None, "GET".to_string());
                    let mut cur = n;
                    while let Some(p) = cur.parent().filter(|p| p.kind() == "method_invocation" && p.child_by_field_name("object") == Some(cur)) {
                        let pa = args(p);
                        match method_name(p, src) {
                            "url" => url = pa.first().map(|u| self.url(fi, *u, 0)),
                            "method" => verb = verb_arg(pa.first().copied(), src),
                            v @ ("get" | "head" | "post" | "put" | "patch" | "delete") => verb = v.to_ascii_uppercase(),
                            _ => {}
                        }
                        cur = p;
                    }
                    if let Some(url) = url {
                        found.push((cur, verb, url, "okhttp"));
                    }
                    return;
                }
                if n.kind() != "method_invocation" {
                    return;
                }
                let name = method_name(n, src);
                let a = args(n);
                // `restTemplate.getForObject(url, ...)`
                if let Some((_, verb)) = REST_TEMPLATE.iter().find(|(m, _)| *m == name)
                    && let Some(object) = n.child_by_field_name("object")
                    && self.receiver_type(fi, object).is_some_and(|t| TEMPLATES.contains(&t.as_str()))
                    && let Some(url) = a.first()
                {
                    let verb = if verb.is_empty() { verb_arg(a.get(1).copied(), src) } else { verb.to_string() };
                    let url = self.based(self.url(fi, *url, 0), self.fluent(fi, object, 0).1);
                    found.push((n, verb, url, "resttemplate"));
                    return;
                }
                // `client.get().uri("/orders/{id}", id)`, `client.method(HttpMethod.PUT).uri(...)`
                if name == "uri"
                    && let Some(call) = n.child_by_field_name("object").filter(|o| o.kind() == "method_invocation")
                    && let Some(receiver) = call.child_by_field_name("object")
                {
                    let called = method_name(call, src);
                    let verb = if VERBS.contains(&called) && args(call).is_empty() {
                        called.to_ascii_uppercase()
                    } else if called == "method" {
                        verb_arg(args(call).first().copied(), src)
                    } else {
                        return;
                    };
                    if gateway(receiver, src) {
                        return; // a Spring Cloud Gateway route forwards requests; it does not make this one
                    }
                    let Some(first) = a.first() else { return };
                    let url = if first.kind() == "lambda_expression" { self.uri_lambda(fi, *first) } else { self.url(fi, *first, 0) };
                    let (library, base) = self.fluent(fi, receiver, 0);
                    let url = self.based(url, base);
                    found.push((n, verb, url, library));
                    return;
                }
                // `HttpRequest.newBuilder(URI.create(url)).POST(...)`, `.newBuilder().uri(...).GET()`
                if name == "newBuilder" && n.child_by_field_name("object").is_some_and(|o| text(o, src) == "HttpRequest") {
                    let mut url = a.first().map(|u| self.url(fi, *u, 0));
                    let mut verb = "GET".to_string();
                    let mut cur = n;
                    while let Some(p) = cur.parent().filter(|p| p.kind() == "method_invocation" && p.child_by_field_name("object") == Some(cur)) {
                        let pa = args(p);
                        match method_name(p, src) {
                            "uri" => url = pa.first().map(|u| self.url(fi, *u, 0)),
                            "method" => verb = verb_arg(pa.first().copied(), src),
                            v @ ("GET" | "POST" | "PUT" | "DELETE" | "HEAD") => verb = v.to_string(),
                            _ => {}
                        }
                        cur = p;
                    }
                    if let Some(url) = url {
                        found.push((cur, verb, url, "java-http"));
                    }
                }
            });
            for (n, verb, url, library) in found {
                let Some(from) = caller(file, n, flow) else { continue };
                flow.http_call(&from, &verb, &url, loc(file, n), library, one_line(text(n, src), 100));
            }
        }
    }

    /// Spring Cloud Gateway routes in the Java DSL:
    /// `.route(r -> r.path("/orders/**").and().method("POST").filters(f -> f.stripPrefix(1)).uri(url))`,
    /// each with the `@Bean` method that declares it.
    pub fn gateway_routes(&self, flow: &mut Flow) -> Vec<(Forward, Location, String)> {
        let mut out = Vec::new();
        for (fi, file) in self.files.iter().enumerate() {
            let src = file.text.as_str();
            if !src.contains(".route(") {
                continue;
            }
            let mut found = Vec::new();
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "method_invocation" || method_name(n, src) != "route" {
                    return;
                }
                let Some(lambda) = args(n).into_iter().rev().find(|a| a.kind() == "lambda_expression") else { return };
                let mut route = Forward::default();
                walk(lambda, &mut |c| {
                    if c.kind() != "method_invocation" {
                        return;
                    }
                    let a = args(c);
                    let value = |i: usize| a.get(i).and_then(|v| self.consts.value(fi, *v));
                    match method_name(c, src) {
                        "path" => route.patterns.extend(a.iter().filter_map(|v| self.consts.value(fi, *v))),
                        "method" => route.verbs.extend(a.iter().map(|v| verb_arg(Some(*v), src)).filter(|v| v != "{?}")),
                        "stripPrefix" => route.strip = a.first().and_then(|v| text(*v, src).parse().ok()).unwrap_or(0),
                        "prefixPath" => route.prefix = value(0),
                        "setPath" => route.set = value(0),
                        "rewritePath" => route.rewrite = value(0).zip(value(1)),
                        "uri" => route.uri = a.first().map(|u| self.url(fi, *u, 0)).unwrap_or_default(),
                        _ => {}
                    }
                });
                if !route.uri.is_empty() && !route.patterns.is_empty() {
                    found.push((n, route));
                }
            });
            for (n, route) in found {
                let Some(handler) = caller(file, n, flow) else { continue };
                out.push((route, loc(file, n), handler));
            }
        }
        out
    }

    /// A client URL put on the base URL its client was built with. A relative
    /// URL whose base is set somewhere not followed gets an unknown prefix.
    fn based(&self, url: String, base: Option<String>) -> String {
        match base {
            Some(base) if !url.contains("://") => join(&base, &url),
            None if url.starts_with('/') => format!("{{?}}{url}"),
            _ => url,
        }
    }

    /// The `@Bean` an injection point of type `ty` gets: the only bean of the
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

    /// The `@Qualifier("name")` on a field or parameter declaration.
    fn qualifier(&self, fi: usize, decl: Option<Node<'t>>) -> Option<String> {
        let src = self.src(fi);
        let (_, a) = annotations(decl?, src).into_iter().find(|(n, _)| n == "Qualifier")?;
        arguments(a, &["value"], src).first().and_then(|v| self.consts.value(fi, *v))
    }

    /// `uriBuilder -> uriBuilder.path("/orders/{id}").queryParam(...).build(id)`: the paths it adds.
    fn uri_lambda(&self, fi: usize, lambda: Node<'t>) -> String {
        let src = self.src(fi);
        let mut paths = Vec::new();
        walk(lambda, &mut |n| {
            if n.kind() == "method_invocation"
                && matches!(method_name(n, src), "path" | "pathSegment")
                && let Some(p) = args(n).first()
            {
                paths.push((n.end_byte(), self.url(fi, *p, 0)));
            }
        });
        // Inner calls end first: the order they are written in.
        paths.sort_by_key(|p| p.0);
        paths.into_iter().fold(String::new(), |acc, (_, p)| join(&acc, &p))
    }

    /// Which fluent client a receiver is, and the base URL it was built with:
    /// `WebClient.create(url)`, `builder.baseUrl(url).build()`, or a field
    /// or local set to one of those.
    fn fluent(&self, fi: usize, n: Node<'t>, depth: usize) -> (&'static str, Option<String>) {
        let src = self.src(fi);
        let library = |t: &str| {
            if t.contains("RestClient") {
                "restclient"
            } else if t.contains("WebClient") {
                "webclient"
            } else {
                "http-client"
            }
        };
        if depth > 8 {
            return ("http-client", None);
        }
        match n.kind() {
            "method_invocation" => {
                let a = args(n);
                match method_name(n, src) {
                    "baseUrl" | "rootUri" => (library(text(n, src)), a.first().map(|u| self.url(fi, *u, 0))),
                    // `.uriBuilderFactory(new DefaultUriBuilderFactory(url))`
                    "uriBuilderFactory" | "setUriTemplateHandler"
                        if a.first().is_some_and(|f| f.kind() == "object_creation_expression" && text(*f, src).contains("UriBuilderFactory")) =>
                    {
                        (library(text(n, src)), a.first().and_then(|f| args(*f).first().map(|u| self.url(fi, *u, 0))))
                    }
                    "create" if n.child_by_field_name("object").is_some_and(|o| matches!(text(o, src), "WebClient" | "RestClient")) => {
                        (library(text(n, src)), a.first().map(|u| self.url(fi, *u, 0)))
                    }
                    _ => match n.child_by_field_name("object") {
                        Some(o) => {
                            let (l, base) = self.fluent(fi, o, depth + 1);
                            (if l == "http-client" { library(text(n, src)) } else { l }, base)
                        }
                        None => (library(text(n, src)), None),
                    },
                }
            }
            "identifier" | "field_access" => {
                let ty = self.receiver_type(fi, n).unwrap_or_default();
                let name = match n.kind() {
                    "field_access" => n.child_by_field_name("field").map(|f| text(f, src)).unwrap_or(""),
                    _ => text(n, src),
                };
                // Set here, or injected: then the `@Bean` that makes it.
                let injected = |decl: Option<Node<'t>>| {
                    let simple = simple_type(&ty).unwrap_or_default();
                    match self.bean(&simple, self.qualifier(fi, decl), name) {
                        Some(b) => self.fluent(b.fi, b.returns, depth + 1),
                        None => ("http-client", None),
                    }
                };
                let (l, base) = match self.binding(fi, n, name) {
                    Some(Ok(v)) => self.fluent(fi, v, depth + 1),
                    Some(Err(param)) => injected(Some(param)),
                    None => match self.field_value(fi, n, name) {
                        Some((f, Some(v))) => self.fluent(f, v, depth + 1),
                        _ => injected(self.field_decl(fi, n, name)),
                    },
                };
                (if l == "http-client" { library(&ty) } else { l }, base)
            }
            _ => ("http-client", None),
        }
    }

    /// The local or parameter `name` where `at` is: `Ok(initializer)` for a
    /// local, `Err(parameter)` for a parameter. `None` when neither is declared.
    #[allow(clippy::type_complexity)]
    fn binding(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Result<Node<'t>, Node<'t>>> {
        let src = self.src(fi);
        let mut cur = at.parent();
        while let Some(scope) = cur {
            if matches!(scope.kind(), "method_declaration" | "constructor_declaration" | "lambda_expression") {
                let mut found = None;
                walk(scope, &mut |d| match d.kind() {
                    "variable_declarator"
                        if d.start_byte() < at.start_byte()
                            && d.parent().is_some_and(|p| p.kind() == "local_variable_declaration")
                            && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name) =>
                    {
                        if let Some(v) = d.child_by_field_name("value") {
                            found = Some(Ok(v));
                        }
                    }
                    "formal_parameter" if d.child_by_field_name("name").is_some_and(|v| text(v, src) == name) => {
                        found.get_or_insert(Err(d));
                    }
                    "identifier" if d.parent() == Some(scope) && scope.kind() == "lambda_expression" && text(d, src) == name => {
                        found.get_or_insert(Err(d));
                    }
                    _ => {}
                });
                if found.is_some() {
                    return found;
                }
            }
            if DECLS.contains(&scope.kind()) {
                break;
            }
            cur = scope.parent();
        }
        None
    }

    /// A field of the class around `at`: `(file, Some(value))` for one set
    /// where it is declared or in a constructor, `(file, None)` for one with
    /// `@Value` (its marker is then `field_marker`).
    fn field_value(&self, fi: usize, at: Node<'t>, name: &str) -> Option<(usize, Option<Node<'t>>)> {
        let src = self.src(fi);
        let mut cur = at.parent();
        let decl = loop {
            let p = cur?;
            if DECLS.contains(&p.kind()) {
                break p;
            }
            cur = p.parent();
        };
        let body = decl.child_by_field_name("body")?;
        let mut declared = false;
        for m in named_children(body) {
            if m.kind() == "field_declaration"
                && let Some(d) = named_children(m)
                    .into_iter()
                    .find(|d| d.kind() == "variable_declarator" && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name))
            {
                if annotations(m, src).iter().any(|(a, _)| a == "Value") {
                    return Some((fi, None));
                }
                if let Some(v) = d.child_by_field_name("value") {
                    return Some((fi, Some(v)));
                }
                declared = true;
            }
        }
        if !declared {
            return None;
        }
        // `this.name = value;` in a constructor.
        let mut found = None;
        for m in named_children(body).into_iter().filter(|m| m.kind() == "constructor_declaration") {
            walk(m, &mut |n| {
                if found.is_none()
                    && n.kind() == "assignment_expression"
                    && n.child_by_field_name("left").is_some_and(|l| {
                        let l = text(l, src);
                        l == name || l.strip_prefix("this.") == Some(name)
                    })
                {
                    found = n.child_by_field_name("right");
                }
            });
        }
        found.map(|v| (fi, Some(v)))
    }

    /// The `{env:...}` marker of a `@Value` on a field or parameter declaration.
    fn value_marker(&self, fi: usize, decl: Node<'t>) -> Option<String> {
        let src = self.src(fi);
        let (_, a) = annotations(decl, src).into_iter().find(|(n, _)| n == "Value")?;
        let v = arguments(a, &["value"], src).first().and_then(|v| self.consts.value(fi, *v))?;
        Some(placeholders(&v))
    }

    /// The text a URL expression builds, with placeholders for what is not known.
    pub fn url(&self, fi: usize, n: Node<'t>, depth: usize) -> String {
        if depth > 12 {
            return "{?}".into();
        }
        if let Some(v) = self.consts.value(fi, n) {
            return v;
        }
        let src = self.src(fi);
        match n.kind() {
            "parenthesized_expression" => n.named_child(0).map(|c| self.url(fi, c, depth + 1)).unwrap_or_else(|| "{?}".into()),
            "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| text(o, src) == "+") => {
                let side = |f: &str| n.child_by_field_name(f).map(|c| self.url(fi, c, depth + 1)).unwrap_or_else(|| "{?}".into());
                format!("{}{}", side("left"), side("right"))
            }
            "identifier" => self.name(fi, n, text(n, src), depth),
            "field_access" if n.child_by_field_name("object").is_some_and(|o| o.kind() == "this") => {
                let name = n.child_by_field_name("field").map(|f| text(f, src)).unwrap_or("");
                self.field(fi, n, name, depth)
            }
            "method_invocation" => self.invocation(fi, n, depth),
            "object_creation_expression"
                if n.child_by_field_name("type").and_then(|t| simple_type(text(t, src))).is_some_and(|t| t == "URI" || t == "URL") =>
            {
                args(n).first().map(|a| self.url(fi, *a, depth + 1)).unwrap_or_else(|| "{?}".into())
            }
            _ => "{?}".into(),
        }
    }

    fn name(&self, fi: usize, n: Node<'t>, name: &str, depth: usize) -> String {
        match self.binding(fi, n, name) {
            Some(Ok(v)) => self.url(fi, v, depth + 1),
            Some(Err(param)) => self.value_marker(fi, param).unwrap_or_else(|| format!("{{{name}}}")),
            None => match self.assigned(fi, n, name) {
                Some(values) => self.agreed(fi, &values, depth).unwrap_or_else(|| format!("{{{name}}}")),
                None => self.field(fi, n, name, depth),
            },
        }
    }

    /// The one URL several expressions (a value per branch) give, leaving out
    /// those that are not known. Branches multiply, so they are followed a few
    /// levels deep; a single value costs no more than any other step.
    fn agreed(&self, fi: usize, values: &[Node<'t>], depth: usize) -> Option<String> {
        let step = match values.len() {
            0 | 1 => 1,
            2..=8 => 4,
            _ => return None,
        };
        let mut urls: Vec<String> = values.iter().map(|v| self.url(fi, *v, depth + step)).filter(|u| !u.contains("{?}")).collect();
        urls.sort();
        urls.dedup();
        if let [_] = urls.as_slice() { urls.pop() } else { None }
    }

    /// What `helper(args)` of the class around `n` returns, with each parameter
    /// replaced by its argument, or left as `{name}` when that is not known.
    fn helper(&self, fi: usize, n: Node<'t>, name: &str, depth: usize) -> Option<String> {
        let src = self.src(fi);
        let class = self.class_at(fi, n)?;
        let [method] = self.classes[class].methods.get(name)?.as_slice() else { return None };
        let url = self.agreed(fi, &returns(*method), depth)?;
        let code = |n: &Node| !n.kind().ends_with("comment");
        let params: Vec<Node> = named_children(method.child_by_field_name("parameters")?).into_iter().filter(code).collect();
        let given: Vec<Node> = args(n).into_iter().filter(code).collect();
        if params.len() != given.len() {
            return Some(url); // `String... parts`
        }
        let mut values = Vec::new();
        for (param, arg) in params.into_iter().zip(given) {
            let Some(param) = param.child_by_field_name("name").map(|v| text(v, src)) else { continue };
            let value = self.url(fi, arg, depth + 1);
            if !value.contains("{?}") {
                values.push((param, value));
            }
        }
        Some(fill(&url, &values))
    }

    /// What a local declared without a value (`String url;`) is set to before `at`; nothing
    /// when that is built up in steps, and `None` when there is no such local.
    fn assigned(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Vec<Node<'t>>> {
        let src = self.src(fi);
        let mut cur = at.parent();
        while let Some(scope) = cur.filter(|s| !matches!(s.kind(), "method_declaration" | "constructor_declaration") && !DECLS.contains(&s.kind())) {
            cur = scope.parent();
        }
        let method = cur.filter(|s| !DECLS.contains(&s.kind()))?;
        let mut local = false;
        let mut found = Vec::new();
        walk(method, &mut |n| {
            if n.start_byte() >= at.start_byte() {
                return;
            }
            match n.kind() {
                "variable_declarator" => local |= n.child_by_field_name("name").is_some_and(|v| text(v, src) == name),
                "assignment_expression" if n.child_by_field_name("left").is_some_and(|l| text(l, src) == name) => {
                    found.extend(n.child_by_field_name("right").filter(|r| r.end_byte() <= at.start_byte()));
                }
                _ => {}
            }
        });
        // `url = url + "/x"` builds on what came before: not one value of several.
        let itself = |v: &Node<'t>| {
            let mut uses = false;
            walk(*v, &mut |c| {
                // Not `props.url()` or `this.url`, which only share the name.
                let member = c.parent().is_some_and(|p| {
                    (p.kind() == "method_invocation" && p.child_by_field_name("name") == Some(c))
                        || (p.kind() == "field_access" && p.child_by_field_name("field") == Some(c))
                });
                uses |= c.kind() == "identifier" && !member && text(c, src) == name;
            });
            uses
        };
        if found.iter().any(itself) {
            found.clear();
        }
        local.then_some(found)
    }

    fn field(&self, fi: usize, n: Node<'t>, name: &str, depth: usize) -> String {
        match self.field_value(fi, n, name) {
            Some((f, Some(v))) => self.url(f, v, depth + 1),
            Some((f, None)) => self.field_decl(f, n, name).and_then(|d| self.value_marker(f, d)).unwrap_or_else(|| format!("{{{name}}}")),
            None => format!("{{{name}}}"),
        }
    }

    /// The `field_declaration` of `name` in the class around `at`.
    fn field_decl(&self, fi: usize, at: Node<'t>, name: &str) -> Option<Node<'t>> {
        let src = self.src(fi);
        let mut cur = at.parent();
        while let Some(p) = cur {
            if DECLS.contains(&p.kind()) {
                let body = p.child_by_field_name("body")?;
                return named_children(body).into_iter().find(|m| {
                    m.kind() == "field_declaration"
                        && named_children(*m)
                            .iter()
                            .any(|d| d.kind() == "variable_declarator" && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name))
                });
            }
            cur = p.parent();
        }
        None
    }

    fn invocation(&self, fi: usize, n: Node<'t>, depth: usize) -> String {
        let src = self.src(fi);
        let name = method_name(n, src);
        let object = n.child_by_field_name("object");
        let on = object.map(|o| text(o, src)).unwrap_or("");
        let a = args(n);
        let of = |i: usize| a.get(i).map(|x| self.url(fi, *x, depth + 1));
        let inner = || object.map(|o| self.url(fi, o, depth + 1)).unwrap_or_else(|| "{?}".into());
        match name {
            "getenv" if on == "System" => match a.first().and_then(|x| self.consts.value(fi, *x)) {
                Some(v) => format!("{{env:{v}}}"),
                None => "{?}".into(),
            },
            // `environment.getProperty("orders.url", "http://localhost:8081")`
            "getProperty" | "getRequiredProperty" => match a.first().and_then(|x| self.consts.value(fi, *x)) {
                Some(key) => match a.get(1).and_then(|x| self.consts.value(fi, *x)).filter(|d| !d.is_empty()) {
                    Some(d) => format!("{{env:{key}={d}}}"),
                    None => format!("{{env:{key}}}"),
                },
                None => "{?}".into(),
            },
            "format" if on == "String" => {
                let mut values = (1..a.len()).map(|i| of(i).unwrap_or_default());
                format_spec(&of(0).unwrap_or_else(|| "{?}".into()), &mut values)
            }
            "formatted" => {
                let mut values = (0..a.len()).map(|i| of(i).unwrap_or_default());
                format_spec(&inner(), &mut values)
            }
            "concat" => format!("{}{}", inner(), of(0).unwrap_or_default()),
            "create" if on == "URI" => of(0).unwrap_or_else(|| "{?}".into()),
            // OkHttp's `HttpUrl.parse(base).newBuilder().addPathSegment("orders")`
            "parse" | "get" if on == "HttpUrl" => of(0).unwrap_or_else(|| "{?}".into()),
            "addPathSegment" | "addPathSegments" | "addEncodedPathSegment" | "addEncodedPathSegments" if object.is_some() => {
                join(&inner(), &of(0).unwrap_or_default())
            }
            "newBuilder" | "addQueryParameter" | "addEncodedQueryParameter" | "setQueryParameter" if object.is_some() => inner(),
            "fromHttpUrl" | "fromUriString" | "fromUri" | "fromPath" => of(0).unwrap_or_else(|| "{?}".into()),
            "path" if object.is_some() => join(&inner(), &of(0).unwrap_or_default()),
            "pathSegment" if object.is_some() => (0..a.len()).fold(inner(), |acc, i| join(&acc, &of(i).unwrap_or_default())),
            "toUriString" | "toString" | "build" | "encode" | "toUri" | "buildAndExpand" | "expand" | "queryParam" | "queryParams"
            | "uriVariables" | "trim"
                if object.is_some() =>
            {
                inner()
            }
            _ => match self.property(fi, n, 0) {
                Some(key) => format!("{{env:{key}}}"),
                // `ordersUrl()`: what the class's own method returns.
                None if object.is_none_or(|o| o.kind() == "this") => self.helper(fi, n, name, depth).unwrap_or_else(|| "{?}".into()),
                None => "{?}".into(),
            },
        }
    }

    /// The property a getter reads from a `@ConfigurationProperties` class:
    /// `props.getBaseUrl()` → `clients.orders.baseUrl`; nested classes and
    /// record accessors too.
    fn property(&self, fi: usize, n: Node<'t>, depth: usize) -> Option<String> {
        if depth > 6 {
            return None;
        }
        let src = self.src(fi);
        match n.kind() {
            "identifier" | "field_access" => {
                let ty = self.receiver_type(fi, n)?;
                let class = self.resolve(fi, &ty)?;
                self.props.get(&class).cloned()
            }
            "method_invocation" if args(n).is_empty() => {
                let prefix = self.property(fi, n.child_by_field_name("object")?, depth + 1)?;
                let name = method_name(n, src);
                let prop = name
                    .strip_prefix("get")
                    .or_else(|| name.strip_prefix("is"))
                    .filter(|p| p.starts_with(|c: char| c.is_ascii_uppercase()))
                    .unwrap_or(name);
                let mut chars = prop.chars();
                let first = chars.next()?.to_ascii_lowercase();
                Some(format!("{prefix}.{first}{}", chars.as_str()))
            }
            _ => None,
        }
    }
}

/// `"%s/orders/%d"` with its arguments put in.
pub(crate) fn format_spec(spec: &str, values: &mut dyn Iterator<Item = String>) -> String {
    let mut out = String::new();
    let mut chars = spec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('%') => out.push('%'),
            Some('n') => out.push('\n'),
            Some(_) => out.push_str(&values.next().unwrap_or_else(|| "{?}".into())),
            None => out.push('%'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholders_are_filled_once() {
        assert_eq!(fill("http://x/{a}/{b}/{c", &[("a", "{b}".into()), ("b", "1".into())]), "http://x/{b}/1/{c");
    }

    #[test]
    fn spring_placeholders_become_markers() {
        assert_eq!(placeholders("${orders.url}"), "{env:orders.url}");
        assert_eq!(placeholders("${orders.url:http://localhost:8081}/api"), "{env:orders.url=http://localhost:8081}/api");
        assert_eq!(placeholders("http://${HOST:${FALLBACK}}"), "http://{env:HOST}");
        assert_eq!(format_spec("%s/orders/%d%%", &mut ["a".to_string(), "{id}".into()].into_iter()), "a/orders/{id}%");
    }
}
