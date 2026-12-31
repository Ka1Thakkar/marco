//! Java flow: what starts a method (Spring routes, event and message
//! listeners, schedules) and the calls between methods that lead from there
//! to the writes `domains.rs` found.
//!
//! Calls resolve by the declared type of the receiver: a local variable, a
//! parameter, a field, `this`, or a class for a static call. A call through an
//! interface goes to the classes that implement it. Anything else (`var`,
//! chained calls, reflection) stays unresolved; nothing is guessed by name.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, Graph};
use serde_json::json;
use tree_sitter::Node;

use super::constants::Constants;
use super::domains::{enclosing_method, package_of, trigger_of};
use super::elide::{self, Apis};
use super::gateway::{self, Forward};
use super::http::Http;
use super::{annotations, arguments};
use crate::config;
use crate::lang::{Flow, LangFiles};
use crate::source::SourceFile;
use crate::source::TextFile;
use crate::syntax::{loc, named_children, one_line, text, walk};
use marco_graph::Location;

pub(super) const DECLS: [&str; 4] = ["class_declaration", "interface_declaration", "record_declaration", "enum_declaration"];

pub(super) struct Class<'t> {
    pub file: usize,
    pub package: String,
    pub name: String,
    pub interface: bool,
    /// Simple names of the superclass and the interfaces.
    pub supers: Vec<String>,
    /// Field name → simple type name.
    pub fields: HashMap<String, String>,
    /// Method name → declarations with a body.
    pub methods: HashMap<String, Vec<Node<'t>>>,
    constructors: bool,
}

impl<'t> Class<'t> {
    /// The methods in the order they are written: of two that declare one
    /// route, the same one comes first every time.
    pub fn ordered(&self) -> Vec<Node<'t>> {
        let mut out: Vec<Node> = self.methods.values().flatten().copied().collect();
        out.sort_by_key(Node::start_byte);
        out
    }
}

/// `List<Order>` → `List`, `a.b.Order[]` → `Order`; `None` for `var` and primitives.
pub(super) fn simple_type(ty: &str) -> Option<String> {
    let base = ty.split('<').next()?.trim_end_matches("[]").trim();
    let name = base.rsplit('.').next()?.trim();
    name.chars().next().filter(|c| c.is_ascii_uppercase()).map(|_| name.to_string())
}

pub(super) fn body_members(decl: Node) -> Vec<Node> {
    let Some(body) = decl.child_by_field_name("body") else { return Vec::new() };
    let mut out = Vec::new();
    for c in named_children(body) {
        if c.kind() == "enum_body_declarations" {
            out.extend(named_children(c));
        } else {
            out.push(c);
        }
    }
    out
}

fn classes(files: &[SourceFile]) -> Vec<Class<'_>> {
    let mut out = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        let package = package_of(file);
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| {
            if !DECLS.contains(&n.kind()) {
                return;
            }
            let Some(name) = n.child_by_field_name("name").map(|v| text(v, src).to_string()) else { return };
            let mut supers = Vec::new();
            for c in named_children(n).into_iter().filter(|c| matches!(c.kind(), "superclass" | "super_interfaces" | "extends_interfaces")) {
                walk(c, &mut |t| {
                    if t.kind() == "type_identifier" && t.parent().is_none_or(|p| p.kind() != "type_arguments") {
                        supers.push(text(t, src).to_string());
                    }
                });
            }
            let mut class = Class {
                file: fi,
                package: package.clone(),
                name,
                interface: n.kind() == "interface_declaration",
                supers,
                fields: HashMap::new(),
                methods: HashMap::new(),
                constructors: false,
            };
            for m in body_members(n) {
                match m.kind() {
                    "field_declaration" => {
                        let Some(ty) = m.child_by_field_name("type").and_then(|t| simple_type(text(t, src))) else { continue };
                        for d in named_children(m).into_iter().filter(|d| d.kind() == "variable_declarator") {
                            if let Some(v) = d.child_by_field_name("name") {
                                class.fields.insert(text(v, src).to_string(), ty.clone());
                            }
                        }
                    }
                    "method_declaration" if m.child_by_field_name("body").is_some() => {
                        if let Some(v) = m.child_by_field_name("name") {
                            class.methods.entry(text(v, src).to_string()).or_default().push(m);
                        }
                    }
                    "constructor_declaration" | "compact_constructor_declaration" => class.constructors = true,
                    _ => {}
                }
            }
            out.push(class);
        });
    }
    out
}

/// `{id}` and `{id:\d+}` → `:id`; `**` → `:rest*`; leading slash, no trailing one.
pub(crate) fn spring_path(prefix: &str, path: &str) -> String {
    let mut out = String::new();
    for part in format!("{prefix}/{path}").split('/').filter(|p| !p.is_empty()) {
        out.push('/');
        if let Some(inner) = part.strip_prefix('{').and_then(|p| p.strip_suffix('}')) {
            out.push(':');
            out.push_str(inner.split(':').next().unwrap_or(inner));
        } else if part == "**" {
            out.push_str(":rest*");
        } else {
            out.push_str(part);
        }
    }
    if out.is_empty() { "/".into() } else { out }
}

fn paths(args: Option<Node>, fi: usize, src: &str, consts: &Constants) -> Vec<String> {
    let found: Vec<Node> = arguments(args, &["value", "path"], src);
    if found.is_empty() {
        return vec![String::new()];
    }
    // A path that cannot be known is left out: no route rather than a wrong one.
    found.iter().filter_map(|v| consts.value(fi, *v)).collect()
}

/// The module a file belongs to: the folder that holds its `src/` (a Maven
/// or Gradle module), or `None` at the repository root.
pub(crate) fn service(rel: &str) -> Option<&str> {
    let at = rel.find("/src/")?;
    Some(rel[..at].rsplit('/').next().unwrap_or(&rel[..at]))
}

pub(crate) const MAPPINGS: [(&str, &str); 6] = [
    ("GetMapping", "GET"),
    ("PostMapping", "POST"),
    ("PutMapping", "PUT"),
    ("PatchMapping", "PATCH"),
    ("DeleteMapping", "DELETE"),
    ("RequestMapping", ""),
];

/// A method's graph id and display name (`Class.method`).
pub(super) fn fn_id(file: &SourceFile, method: Node) -> (String, String) {
    let name = trigger_of(method, &file.text);
    let owner = crate::syntax::owner_type(method, &file.text);
    let shown = owner.as_ref().map_or_else(|| name.clone(), |o| format!("{o}.{name}"));
    (crate::lang::fn_id(&file.rel, owner.as_deref(), &name), shown)
}

/// What a Spring Data repository offers beyond the methods it declares.
const CRUD: [&str; 4] = ["CrudRepository", "ListCrudRepository", "JpaRepository", "MongoRepository"];
/// Before Spring Data 3 these are CRUD repositories too; since then they only
/// read the collection.
const PAGING: [&str; 2] = ["PagingAndSortingRepository", "ListPagingAndSortingRepository"];

/// The routes Spring Data REST serves for a repository:
/// `@RepositoryRestResource(path = "items")` on an interface gives `/items`,
/// `/items/{id}` and `/items/search/<method>` for each query it declares. Only
/// a path the code names is used; one derived from the entity's plural is not.
/// Returns (verb, path, where).
fn repository_routes<'t>(
    file: &'t SourceFile,
    class: &Class,
    decl: Node<'t>,
    consts: &Constants,
    base: &str,
    old: bool,
) -> Vec<(&'static str, String, Node<'t>)> {
    let src = file.text.as_str();
    // `(path, exported)` of an annotation of the resource kind.
    let resource = |n: Node<'t>| {
        let (_, a) = annotations(n, src).into_iter().find(|(a, _)| matches!(a.as_str(), "RepositoryRestResource" | "RestResource"))?;
        let exported = !arguments(a, &["exported"], src).iter().any(|v| text(*v, src) == "false");
        Some((arguments(a, &["path"], src).first().and_then(|v| consts.value(class.file, *v)), exported))
    };
    let Some((Some(path), true)) = resource(decl) else { return Vec::new() };
    let extends = |names: &[&str]| class.supers.iter().any(|s| names.contains(&s.as_str()));
    let crud = extends(&CRUD) || (old && extends(&PAGING));
    if !crud && !extends(&PAGING) {
        return Vec::new();
    }
    let item = format!("{path}/{{id}}");
    let mut out = vec![("GET", path.clone(), decl)];
    if crud {
        out.push(("POST", path.clone(), decl));
        out.extend(["GET", "PUT", "PATCH", "DELETE"].map(|v| (v, item.clone(), decl)));
    }
    for m in body_members(decl).into_iter().filter(|m| m.kind() == "method_declaration" && m.child_by_field_name("body").is_none()) {
        let Some(name) = m.child_by_field_name("name").map(|v| text(v, src)) else { continue };
        let (given, exported) = resource(m).unwrap_or((None, true));
        // An overridden CRUD method can take its verb away.
        let verbs: &[&str] = match name {
            "save" => &["POST", "PUT", "PATCH"],
            "delete" | "deleteById" => &["DELETE"],
            "findById" | "findAll" => &["GET"],
            _ => &[],
        };
        if !verbs.is_empty() {
            let gone = if name == "findAll" { &path } else { &item };
            out.retain(|(v, p, _)| exported || !verbs.contains(v) || (*v == "GET" && p != gone));
            continue;
        }
        let query = ["find", "read", "get", "query", "search", "stream", "count", "exists"].iter().any(|w| name.starts_with(w))
            || annotations(m, src).iter().any(|(a, _)| a == "Query");
        if exported && query {
            out.push(("GET", format!("{path}/search/{}", given.unwrap_or_else(|| name.to_string())), m));
        }
    }
    out.into_iter().map(|(v, p, n)| (v, spring_path(base, &p), n)).collect()
}

/// Spring MVC routes: `@RequestMapping` on the class gives the prefix, a
/// mapping annotation on a method gives the method and path.
/// Spring Cloud Gateway routes are routes too, each forwarding to a URL.
/// Returns whether routes name their service.
fn routes<'f>(
    files: &'f [SourceFile],
    resources: &[TextFile],
    classes: &[Class],
    consts: &Constants,
    gateways: &'f [(Forward, Location, String)],
    elide: &Apis,
    flow: &mut Flow,
) -> bool {
    // (verb, path, location, handler, module, framework, forwarded URL) for every route, before the ids are named.
    #[allow(clippy::type_complexity)]
    let mut found: Vec<(String, String, Location, String, Option<&str>, &str, Option<(String, String)>)> = Vec::new();
    for (route, at, handler) in gateways {
        let verbs = if route.verbs.is_empty() { vec!["*".to_string()] } else { route.verbs.clone() };
        let framework = if route.zuul { "zuul" } else { "spring-cloud-gateway" };
        for pattern in &route.patterns {
            for verb in &verbs {
                let forward = (verb.clone(), route.url(pattern));
                found.push((
                    verb.clone(),
                    spring_path("", pattern),
                    at.clone(),
                    handler.clone(),
                    route.app.as_deref().or_else(|| service(&at.file)),
                    framework,
                    Some(forward),
                ));
            }
        }
    }
    let mut bases: HashMap<Option<&str>, String> = HashMap::new();
    let mut olds: HashMap<Option<&str>, bool> = HashMap::new();
    for class in classes.iter().filter(|c| c.interface && files[c.file].text.contains("RepositoryRestResource")) {
        let file = &files[class.file];
        let Some(decl) = declaration(file, class) else { continue };
        let module = service(&file.rel);
        let base = bases.entry(module).or_insert_with(|| {
            let own = resources.iter().filter(|r| service(&r.rel) == module && r.text.contains("rest"));
            let mut set = own.flat_map(|r| config::spring_properties(&r.rel, &r.text));
            set.find(|p| matches!(p.key.as_str(), "spring.data.rest.base-path" | "spring.data.rest.basePath")).map(|p| p.value).unwrap_or_default()
        });
        // Spring Data 3 moved from `javax.persistence` to `jakarta.persistence`.
        let old =
            *olds.entry(module).or_insert_with(|| files.iter().any(|f| service(&f.rel) == module && f.text.contains("import javax.persistence")));
        for (verb, path, at) in repository_routes(file, class, decl, consts, base, old) {
            found.push((verb.to_string(), path, loc(file, at), String::new(), module, "spring-data-rest", None));
        }
    }
    for class in classes.iter().filter(|c| !c.interface) {
        let file = &files[class.file];
        let src = file.text.as_str();
        let Some(decl) = declaration(file, class) else { continue };
        let anns = annotations(decl, src);
        if anns.iter().any(|(n, _)| n == "FeignClient") {
            continue; // a client of someone else's API, not a route
        }
        let prefixes =
            anns.iter().find(|(n, _)| n == "RequestMapping").map(|(_, a)| paths(*a, class.file, src, consts)).unwrap_or_else(|| vec![String::new()]);
        for m in class.ordered() {
            for (ann, args) in annotations(m, src) {
                let Some((_, verb)) = MAPPINGS.iter().find(|(a, _)| *a == ann) else { continue };
                let verbs: Vec<String> = if verb.is_empty() {
                    let given: Vec<String> =
                        arguments(args, &["method"], src).iter().map(|v| text(*v, src).rsplit('.').next().unwrap_or("").to_string()).collect();
                    if given.is_empty() { vec!["*".into()] } else { given }
                } else {
                    vec![verb.to_string()]
                };
                let (id, name) = fn_id(file, m);
                flow.function(&id, &name, loc(file, m));
                for prefix in &prefixes {
                    for path in paths(args, class.file, src, consts) {
                        for verb in &verbs {
                            found.push((verb.clone(), spring_path(prefix, &path), loc(file, m), id.clone(), service(&file.rel), "spring", None));
                        }
                    }
                }
            }
        }
    }
    // Several services in one repository each serve their own routes.
    let services: BTreeSet<Option<&str>> = found.iter().map(|r| r.4).chain(elide.modules()).collect();
    let qualify = services.len() > 1;
    for (verb, path, at, id, service, framework, forward) in found {
        let route = flow.http_route(&verb, &path, at.clone(), &id, framework, service.filter(|_| qualify));
        if let Some((method, url)) = forward {
            flow.http_forward(&route, &method, &url, at);
        }
    }
    elide_routes(elide.roots(files), qualify, flow);
    qualify
}

/// `qualify` names the service in each route: more than one serves some.
fn elide_routes(routes: Vec<elide::Route>, qualify: bool, flow: &mut Flow) {
    for r in routes {
        let id = flow.http_route(r.verb, &r.path, r.at, "", "elide", r.module.filter(|_| qualify));
        flow.under(&id, r.base);
    }
}

/// The syntax node that declares `class`.
pub(super) fn declaration<'t>(file: &'t SourceFile, class: &Class) -> Option<Node<'t>> {
    let mut found = None;
    walk(file.tree_root(), &mut |n| {
        if found.is_none() && DECLS.contains(&n.kind()) && n.child_by_field_name("name").is_some_and(|v| text(v, &file.text) == class.name) {
            found = Some(n);
        }
    });
    found
}

const LISTENERS: [(&str, &[&str]); 5] = [
    ("KafkaListener", &["topics", "value"]),
    ("RabbitListener", &["queues", "value"]),
    ("JmsListener", &["destination"]),
    ("SqsListener", &["value", "queueNames"]),
    ("StreamListener", &["value", "target"]),
];

/// What runs a method without a caller in the code: application events
/// (`@EventListener`, `.onEvent(X.class, this::m)`), message listeners
/// (`@KafkaListener(topics = "t")`) and schedules (`@Scheduled`). Returns the
/// event classes and topics that have a handler.
fn listeners(files: &[SourceFile], classes: &[Class], consts: &Constants, flow: &mut Flow) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut events = BTreeSet::new();
    let mut topics = BTreeSet::new();
    let mut event = |flow: &mut Flow, ty: &str, file: &SourceFile, at: Node, handler: &str| {
        let attrs = BTreeMap::from([("event".into(), json!(ty))]);
        flow.endpoint("event", ty, format!("event {ty}"), loc(file, at), attrs, handler);
        events.insert(ty.to_string());
    };
    for class in classes {
        let file = &files[class.file];
        let src = file.text.as_str();
        for m in class.ordered() {
            let (id, name) = fn_id(file, m);
            for (ann, args) in annotations(m, src) {
                match ann.as_str() {
                    "EventListener" | "TransactionalEventListener" => {
                        let mut types: Vec<String> = arguments(args, &["value", "classes"], src)
                            .iter()
                            .filter(|v| v.kind() == "class_literal")
                            .filter_map(|v| v.named_child(0).and_then(|t| simple_type(text(t, src))))
                            .collect();
                        if types.is_empty() {
                            let first = m
                                .child_by_field_name("parameters")
                                .and_then(|p| named_children(p).into_iter().find(|c| c.kind() == "formal_parameter"));
                            types.extend(first.and_then(|p| p.child_by_field_name("type")).and_then(|t| simple_type(text(t, src))));
                        }
                        for ty in types {
                            flow.function(&id, &name, loc(file, m));
                            event(flow, &ty, file, m, &id);
                        }
                    }
                    "Scheduled" => {
                        let every = |key: &str| arguments(args, &[key], src).first().map(|v| text(*v, src).trim_matches('"').to_string());
                        let when = if let Some(c) = every("cron") {
                            format!("cron {c}")
                        } else if let Some(r) = every("fixedRate").or_else(|| every("fixedRateString")) {
                            format!("every {r} ms")
                        } else if let Some(d) = every("fixedDelay").or_else(|| every("fixedDelayString")) {
                            format!("{d} ms after the last run")
                        } else {
                            "on a schedule".into()
                        };
                        flow.function(&id, &name, loc(file, m));
                        // `name` is already `Class.method`.
                        let key = name.clone();
                        let attrs = BTreeMap::from([("schedule".into(), json!(when))]);
                        flow.endpoint("schedule", &key, format!("{key} ({when})"), loc(file, m), attrs, &id);
                    }
                    other => {
                        let Some((_, keys)) = LISTENERS.iter().find(|(a, _)| *a == other) else { continue };
                        for t in arguments(args, keys, src).iter().filter_map(|v| consts.value(class.file, *v)) {
                            flow.function(&id, &name, loc(file, m));
                            let attrs = BTreeMap::from([("topic".into(), json!(t)), ("framework".into(), json!(other))]);
                            flow.endpoint("topic", &t, format!("topic {t}"), loc(file, m), attrs, &id);
                            topics.insert(t);
                        }
                    }
                }
            }
        }
        // `.onEvent(OrderCreated.class, this::handleOrderCreated)`: event handler builders.
        let Some(decl) = declaration(file, class) else { continue };
        walk(decl, &mut |n| {
            if n.kind() != "method_invocation" || n.child_by_field_name("name").is_none_or(|v| text(v, src) != "onEvent") {
                return;
            }
            let args = n.child_by_field_name("arguments").map(named_children).unwrap_or_default();
            let [ty, handler, ..] = args.as_slice() else { return };
            let Some(ty) = (ty.kind() == "class_literal").then(|| ty.named_child(0).and_then(|t| simple_type(text(t, src)))).flatten() else {
                return;
            };
            let Some(method) =
                (handler.kind() == "method_reference").then(|| text(*handler, src).rsplit("::").next().unwrap_or("").trim().to_string())
            else {
                return;
            };
            let Some(m) = class.methods.get(&method).and_then(|ms| ms.first()) else { return };
            let (id, name) = fn_id(file, *m);
            flow.function(&id, &name, loc(file, *m));
            event(flow, &ty, file, n, &id);
        });
    }
    (events, topics)
}

/// The method a call sits in, as a flow function.
pub(super) fn caller(file: &SourceFile, n: Node, flow: &mut Flow) -> Option<String> {
    let m = enclosing_method(n)?;
    let (id, name) = fn_id(file, m);
    flow.function(&id, &name, loc(file, m));
    Some(id)
}

/// Code that publishes what a listener handles: `new OrderCreated(...)` for an
/// event class, `kafkaTemplate.send("orders", ...)` for a topic.
fn publishers(files: &[SourceFile], events: &BTreeSet<String>, topics: &BTreeSet<String>, consts: &Constants, flow: &mut Flow) {
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| match n.kind() {
            "object_creation_expression" if !events.is_empty() => {
                let Some(ty) = n.child_by_field_name("type").and_then(|t| simple_type(text(t, src))) else { return };
                if !events.contains(&ty) {
                    return;
                }
                // Passed straight to `publishEvent(...)`, `publish(...)` and the like?
                let mut via = None;
                let mut cur = n.parent();
                while let Some(p) = cur.filter(|p| !matches!(p.kind(), "block" | "method_declaration" | "constructor_declaration")) {
                    if p.kind() == "method_invocation"
                        && let Some(name) = p.child_by_field_name("name").map(|v| text(v, src))
                        && ["publish", "send", "emit", "apply", "raise", "register"].iter().any(|w| name.to_ascii_lowercase().starts_with(w))
                    {
                        via = Some(name.to_string());
                        break;
                    }
                    cur = p.parent();
                }
                let Some(from) = caller(file, n, flow) else { return };
                let (via, confidence, reason) = match via {
                    Some(v) => (v, Confidence::High, "publishes an event a listener handles"),
                    None => (format!("new {ty}"), Confidence::Medium, "creates an event a listener handles; publishing it happens elsewhere"),
                };
                flow.request(&from, &format!("endpoint:event:{ty}"), loc(file, n), &via, one_line(text(n, src), 100), (confidence, reason));
            }
            "method_invocation" if !topics.is_empty() => {
                let Some(name) = n.child_by_field_name("name").map(|v| text(v, src)) else { return };
                if !matches!(name, "send" | "convertAndSend" | "sendDefault" | "publish") {
                    return;
                }
                let Some(topic) = n.child_by_field_name("arguments").and_then(|a| a.named_child(0)).and_then(|a| consts.value(fi, a)) else { return };
                if !topics.contains(&topic) {
                    return;
                }
                let Some(from) = caller(file, n, flow) else { return };
                flow.request(
                    &from,
                    &format!("endpoint:topic:{topic}"),
                    loc(file, n),
                    name,
                    one_line(text(n, src), 100),
                    (Confidence::High, "sends to a topic a listener handles"),
                );
            }
            _ => {}
        });
    }
}

/// The simple type a name has where `at` is: a local, a parameter, or a field
/// of the class around it (or one of its superclasses).
pub(super) fn type_of(
    name: &str,
    at: Node,
    src: &str,
    class: Option<&Class>,
    by_name: &HashMap<&str, Vec<usize>>,
    classes: &[Class],
) -> Option<String> {
    // Locals and parameters of the enclosing methods and lambdas.
    let mut cur = at.parent();
    while let Some(scope) = cur {
        if matches!(scope.kind(), "method_declaration" | "constructor_declaration" | "lambda_expression") {
            let mut found = None;
            walk(scope, &mut |d| {
                if found.is_some() {
                    return;
                }
                let ty = match d.kind() {
                    "formal_parameter" | "enhanced_for_statement" | "catch_formal_parameter" | "resource"
                        if d.child_by_field_name("name").is_some_and(|v| text(v, src) == name) =>
                    {
                        d.child_by_field_name("type")
                    }
                    "local_variable_declaration"
                        if named_children(d)
                            .iter()
                            .any(|v| v.kind() == "variable_declarator" && v.child_by_field_name("name").is_some_and(|v| text(v, src) == name)) =>
                    {
                        d.child_by_field_name("type")
                    }
                    _ => None,
                };
                found = ty.map(|t| simple_type(text(t, src)));
            });
            if let Some(found) = found {
                return found;
            }
        }
        if DECLS.contains(&scope.kind()) {
            break;
        }
        cur = scope.parent();
    }
    // Fields, up the superclass chain.
    let mut seen = BTreeSet::new();
    let mut queue: Vec<&Class> = class.into_iter().collect();
    while let Some(c) = queue.pop() {
        if !seen.insert((c.file, c.name.clone())) {
            continue;
        }
        if let Some(t) = c.fields.get(name) {
            return Some(t.clone());
        }
        for s in &c.supers {
            queue.extend(by_name.get(s.as_str()).into_iter().flatten().map(|&i| &classes[i]));
        }
    }
    None
}

/// The declarations a call to `method` on type index `ty` can run: the class's
/// own (or an inherited) method, or, through an interface or abstract method,
/// each implementation.
fn targets<'t>(ty: usize, method: &str, classes: &'t [Class<'t>], by_name: &HashMap<&str, Vec<usize>>) -> Vec<(usize, Node<'t>)> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    // Up: the class and what it extends.
    let mut up = vec![ty];
    while let Some(i) = up.pop() {
        if !seen.insert(i) {
            continue;
        }
        if let Some(ms) = classes[i].methods.get(method) {
            out.extend(ms.iter().map(|m| (i, *m)));
            break;
        }
        for s in &classes[i].supers {
            up.extend(by_name.get(s.as_str()).into_iter().flatten().copied());
        }
    }
    if !out.is_empty() {
        return out;
    }
    // Down: implementations of an interface or abstract class.
    let mut down = vec![classes[ty].name.as_str()];
    let mut visited = BTreeSet::new();
    while let Some(name) = down.pop() {
        if !visited.insert(name) {
            continue;
        }
        for (i, c) in classes.iter().enumerate().filter(|(_, c)| c.supers.iter().any(|s| s == name)) {
            match c.methods.get(method) {
                Some(ms) => out.extend(ms.iter().map(|m| (i, *m))),
                None => down.push(c.name.as_str()),
            }
        }
    }
    out
}

fn calls(files: &[SourceFile], classes: &[Class], http: &Http, flow: &mut Flow) {
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, c) in classes.iter().enumerate() {
        by_name.entry(c.name.as_str()).or_default().push(i);
    }
    let decls: Vec<(&str, &str)> = classes.iter().map(|c| (c.package.as_str(), c.name.as_str())).collect();
    for (fi, file) in files.iter().enumerate() {
        let src = file.text.as_str();
        let package = package_of(file);
        // The class each declaration in this file is, by its name.
        let own: HashMap<&str, usize> = classes.iter().enumerate().filter(|(_, c)| c.file == fi).map(|(i, c)| (c.name.as_str(), i)).collect();
        let class_at = |n: Node| -> Option<usize> {
            let mut cur = n.parent();
            while let Some(p) = cur {
                if DECLS.contains(&p.kind()) {
                    return p.child_by_field_name("name").and_then(|v| own.get(text(v, src)).copied());
                }
                cur = p.parent();
            }
            None
        };
        let resolve = |name: &str| super::resolve(&decls, file, &package, name);
        walk(file.tree_root(), &mut |n| {
            let (ty, method) = match n.kind() {
                "method_invocation" => {
                    let Some(method) = n.child_by_field_name("name").map(|v| text(v, src)) else { return };
                    let here = class_at(n);
                    let ty = match n.child_by_field_name("object") {
                        None => here,
                        Some(o) if o.kind() == "this" => here,
                        Some(o) if o.kind() == "super" => here.and_then(|h| classes[h].supers.first().cloned()).and_then(|s| resolve(&s)),
                        Some(o) => {
                            let name = match o.kind() {
                                "identifier" => Some(text(o, src)),
                                "field_access" if o.child_by_field_name("object").is_some_and(|x| x.kind() == "this") => {
                                    o.child_by_field_name("field").map(|f| text(f, src))
                                }
                                _ => None,
                            };
                            let Some(name) = name else { return };
                            match type_of(name, n, src, here.map(|h| &classes[h]), &by_name, classes) {
                                Some(t) => resolve(&t),
                                // `OrderService.create(...)`: a static call on a class.
                                None if o.kind() == "identifier" && name.starts_with(|c: char| c.is_ascii_uppercase()) => resolve(name),
                                None => None,
                            }
                        }
                    };
                    (ty, method.to_string())
                }
                "object_creation_expression" => {
                    let Some(t) = n.child_by_field_name("type").and_then(|t| simple_type(text(t, src))) else { return };
                    let Some(ty) = resolve(&t).filter(|&i| classes[i].constructors) else { return };
                    let target = &classes[ty];
                    let Some(from) = caller(file, n, flow) else { return };
                    let to = crate::lang::fn_id(&files[target.file].rel, Some(&target.name), &format!("new {}", target.name));
                    // Only constructors that matter (they write state) stay after pruning.
                    if from != to {
                        flow.call(&from, &to, loc(file, n), Confidence::High, "creates an instance of this class");
                    }
                    return;
                }
                _ => return,
            };
            let Some(ty) = ty else { return };
            // A method of a Feign or Retrofit interface sends an HTTP request.
            if let Some(requests) = http.declared(ty, &method, n) {
                let Some(from) = caller(file, n, flow) else { return };
                for (verb, url, library) in requests {
                    flow.http_call(&from, verb, url, loc(file, n), library, one_line(text(n, src), 100));
                }
                return;
            }
            let found = targets(ty, &method, classes, &by_name);
            if found.is_empty() || found.len() > 3 {
                return;
            }
            let Some(from) = caller(file, n, flow) else { return };
            let (confidence, reason) = if found.len() == 1 {
                (Confidence::High, "the receiver's declared type has this method")
            } else {
                (Confidence::Medium, "one of the implementations of the receiver's declared type")
            };
            for (ci, m) in found {
                let target = &files[classes[ci].file];
                let (to, name) = fn_id(target, m);
                if to == from {
                    continue;
                }
                flow.function(&to, &name, loc(target, m));
                flow.call(&from, &to, loc(file, n), confidence, reason);
            }
        });
    }
}

pub(super) fn flow(all: &LangFiles, graph: &Graph) -> Flow {
    let (files, resources) = (all.sources.as_slice(), all.resources.as_slice());
    let mut flow = Flow::default();
    let classes = classes(files);
    let consts = Constants::new(files);
    let http = Http::new(files, &classes, &consts);
    let mut gateways: Vec<(Forward, Location, String)> = gateway::configured(resources).into_iter().map(|(f, at)| (f, at, String::new())).collect();
    gateways.extend(http.gateway_routes(&mut flow));
    let elide = Apis::new(files, resources, &classes, &consts);
    let qualify = routes(files, resources, &classes, &consts, &gateways, &elide, &mut flow);
    let (events, topics) = listeners(files, &classes, &consts, &mut flow);
    publishers(files, &events, &topics, &consts, &mut flow);
    http.clients(&mut flow);
    calls(files, &classes, &http, &mut flow);
    super::grpc::grpc(files, &classes, &all.protos, &mut flow);
    let requests = graph.nodes.iter().chain(flow.nodes.values()).filter_map(crate::links::client_call).collect();
    elide_routes(elide.called(&requests), qualify, &mut flow);
    flow.prune(graph);
    flow
}
