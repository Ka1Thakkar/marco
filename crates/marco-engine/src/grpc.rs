//! gRPC: the methods `.proto` files declare, as `endpoint:grpc:...` nodes that
//! servers serve and clients request.
//!
//! The `.proto` files give the names, so a call is only linked when a service
//! of the workspace declares its method. Each language's adapter finds the
//! code that implements a service and the calls through a generated client;
//! here the two meet. Once the services of the workspace are known,
//! [`resolve`] gives a method that several of them implement one endpoint
//! each, and names the service behind one that no code marco reads implements.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Location, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::{Value, json};

use crate::services::Services;
use crate::source::TextFile;

/// What every endpoint id of this kind starts with.
pub(crate) const PREFIX: &str = "endpoint:grpc:";

/// Services the platform calls (health checks, reflection), not the project's code.
const PLATFORM: [&str; 2] = ["grpc.health.", "grpc.reflection."];

#[derive(Debug)]
pub(crate) struct Rpc {
    pub name: String,
    pub at: Location,
}

#[derive(Debug)]
pub(crate) struct Service {
    pub name: String,
    pub package: String,
    /// The Go import paths its generated code has (`option go_package`), one per copy of the file.
    go_packages: BTreeSet<String>,
    /// The Java packages, likewise (`option java_package`).
    java_packages: BTreeSet<String>,
    /// The names of the files that declare it, as Python's generated modules have them: `shop` for `shop.proto`.
    modules: BTreeSet<String>,
    pub rpcs: Vec<Rpc>,
}

impl Service {
    /// The name clients and servers use on the wire: `shop.CartService`.
    pub fn full(&self) -> String {
        if self.package.is_empty() { self.name.clone() } else { format!("{}.{}", self.package, self.name) }
    }

    /// The method a language's generated code calls `name`: `GetCart`, `getCart`, `get_cart`.
    pub fn rpc(&self, name: &str) -> Option<&Rpc> {
        self.rpcs.iter().find(|r| r.name == name).or_else(|| self.rpcs.iter().find(|r| plain(&r.name) == plain(name)))
    }

    /// Does the Go import path `path` say it is this service's generated code? For code outside
    /// the project: that of another product can declare a service of the same name.
    pub fn is_go(&self, path: &str) -> bool {
        let words: BTreeSet<&str> = path.split(|c: char| !c.is_alphanumeric()).collect();
        let generated = words.iter().any(|w| ["gen", "generated", "grpc"].contains(w) || w.ends_with("pb") || w.contains("proto"));
        // `shop.v1` is `shop/v1` in some paths and `shopv1` in others.
        let parts: Vec<&str> = self.package.split(['.', '_']).collect();
        let named = parts.iter().all(|w| words.contains(w)) || (parts.len() > 1 && words.contains(parts.concat().as_str()));
        self.go_packages.contains(path) || (generated && !self.package.is_empty() && named)
    }

    pub fn endpoint(&self, rpc: &Rpc) -> String {
        format!("{PREFIX}{}", self.key(rpc))
    }

    pub fn key(&self, rpc: &Rpc) -> String {
        format!("{}/{}", self.full(), rpc.name)
    }

    /// `CartService/GetCart`, as endpoints are shown.
    pub fn shown(&self, rpc: &Rpc) -> String {
        format!("{}/{}", self.name, rpc.name)
    }

    /// The attributes of an endpoint that a server's code serves; `path` is the
    /// one its requests have on the wire.
    pub fn attrs(&self, rpc: &Rpc) -> BTreeMap<String, Value> {
        BTreeMap::from([("path".into(), json!(format!("/{}", self.key(rpc)))), ("framework".into(), json!("grpc"))])
    }
}

/// A name without its case and separators.
fn plain(name: &str) -> String {
    name.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The services the workspace's `.proto` files declare.
#[derive(Default, Debug)]
pub(crate) struct Protos {
    services: Vec<Service>,
}

impl Protos {
    /// Copies of one file (each service often keeps its own) declare one service.
    pub fn new(files: &[TextFile]) -> Protos {
        let mut services: Vec<Service> = Vec::new();
        for s in files.iter().flat_map(parse) {
            if PLATFORM.iter().any(|p| s.full().starts_with(p)) {
                continue;
            }
            match services.iter_mut().find(|o| o.name == s.name && o.package == s.package) {
                Some(o) => {
                    o.go_packages.extend(s.go_packages);
                    o.java_packages.extend(s.java_packages);
                    o.modules.extend(s.modules);
                    for r in s.rpcs {
                        if o.rpcs.iter().all(|x| x.name != r.name) {
                            o.rpcs.push(r);
                        }
                    }
                }
                None => services.push(s),
            }
        }
        Protos { services }
    }

    pub fn is_empty(&self) -> bool {
        self.services.is_empty()
    }

    /// Does any service have a method called `name`? A quick test before a call is looked into.
    pub fn has(&self, name: &str) -> bool {
        self.services.iter().any(|s| s.rpc(name).is_some())
    }

    /// The service called `name`. Of several in different packages
    /// (`orders.v1`, `orders.v2`), the one whose package `hint` names: the
    /// import the generated code comes through. `None` when it does not say.
    pub fn find(&self, name: &str, hint: &str) -> Option<&Service> {
        let named: Vec<&Service> = self.services.iter().filter(|s| s.name == name).collect();
        if let [one] = named.as_slice() {
            return Some(one);
        }
        let only = |found: Vec<&'_ Service>| (found.len() == 1).then(|| found[0].full());
        let words: BTreeSet<&str> = hint.split(|c: char| !c.is_alphanumeric()).collect();
        let full = only(named.iter().copied().filter(|s| s.go_packages.contains(hint)).collect()).or_else(|| {
            only(named.iter().copied().filter(|s| !s.package.is_empty() && s.package.split(['.', '_']).all(|w| words.contains(w))).collect())
        })?;
        named.into_iter().find(|s| s.full() == full)
    }

    /// The service called `name` that a Python import statement brings in: the
    /// generated module has the name of the `.proto` file (`shop_pb2_grpc`).
    pub fn find_python(&self, name: &str, import: &str) -> Option<&Service> {
        let words: BTreeSet<&str> = import.split(|c: char| !c.is_alphanumeric() && c != '_').collect();
        let from = |s: &Service| s.modules.iter().any(|m| words.contains(format!("{m}_pb2_grpc").as_str()));
        let named: Vec<&Service> = self.services.iter().filter(|s| s.name == name && from(s)).collect();
        if let [one] = named.as_slice() { Some(one) } else { self.find(name, import).filter(|s| from(s)) }
    }

    /// The service called `name` whose generated Java code is in `package`.
    pub fn find_java(&self, name: &str, package: &str) -> Option<&Service> {
        let of = |s: &Service| {
            let own = !s.package.is_empty() && (package == s.package || package.ends_with(&format!(".{}", s.package)));
            own || s.java_packages.contains(package) || (package.is_empty() && s.package.is_empty() && s.java_packages.is_empty())
        };
        let mut named = self.services.iter().filter(|s| s.name == name && of(s));
        named.next().filter(|_| named.next().is_none())
    }
}

/// A word, a quoted string (with its quotes) or a sign of a `.proto` file, and where it starts.
fn tokens(text: &str) -> Vec<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || !b.is_ascii();
        match bytes[i] {
            b if b.is_ascii_whitespace() => i += 1,
            b'/' if bytes.get(i + 1) == Some(&b'/') => i = text[i..].find('\n').map_or(bytes.len(), |n| i + n),
            b'/' if bytes.get(i + 1) == Some(&b'*') => i = text[i + 2..].find("*/").map_or(bytes.len(), |n| i + n + 4),
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < bytes.len() && bytes[i] != q {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                // An escape can end in the middle of a character of a broken file.
                while !text.is_char_boundary(i) {
                    i += 1;
                }
                out.push((&text[start..i], start));
            }
            b if word(b) => {
                while i < bytes.len() && word(bytes[i]) {
                    i += 1;
                }
                out.push((&text[start..i], start));
            }
            _ => {
                i += 1;
                out.push((&text[start..i], start));
            }
        }
    }
    out
}

fn parse(file: &TextFile) -> Vec<Service> {
    let text = file.text.as_str();
    let tokens = tokens(text);
    let word = |i: usize| tokens.get(i).map_or("", |t| t.0);
    let at = |i: usize| {
        let before = &text[..tokens[i].1];
        let line = before.rfind('\n').map_or(0, |n| n + 1);
        Location { file: file.rel.clone(), line: before.matches('\n').count() + 1, column: before.len() - line + 1 }
    };
    let mut package = String::new();
    let (mut go_packages, mut java_packages) = (BTreeSet::new(), BTreeSet::new());
    let stem = file.rel.rsplit('/').next().unwrap_or("").trim_end_matches(".proto").replace(['-', '.'], "_");
    let mut services: Vec<Service> = Vec::new();
    let mut depth = 0usize;
    // The depth inside the service being read.
    let mut inside = None;
    for i in 0..tokens.len() {
        match word(i) {
            "{" => depth += 1,
            "}" => {
                depth = depth.saturating_sub(1);
                inside = inside.filter(|d| depth >= *d);
            }
            "package" if depth == 0 && word(i + 2) == ";" => package = word(i + 1).to_string(),
            "option" if depth == 0 && word(i + 2) == "=" => {
                let value = word(i + 3).trim_matches(['"', '\'']);
                match word(i + 1) {
                    "go_package" => _ = go_packages.insert(value.split(';').next().unwrap_or(value).to_string()),
                    "java_package" => _ = java_packages.insert(value.to_string()),
                    _ => {}
                }
            }
            "service" if depth == 0 && word(i + 2) == "{" => {
                services.push(Service {
                    name: word(i + 1).to_string(),
                    package: String::new(),
                    go_packages: BTreeSet::new(),
                    java_packages: BTreeSet::new(),
                    modules: BTreeSet::from([stem.clone()]),
                    rpcs: Vec::new(),
                });
                inside = Some(1);
            }
            "rpc" if inside == Some(depth) && word(i + 2) == "(" => {
                if let Some(s) = services.last_mut() {
                    s.rpcs.push(Rpc { name: word(i + 1).to_string(), at: at(i) });
                }
            }
            _ => {}
        }
    }
    for s in &mut services {
        s.package = package.clone();
        s.go_packages = go_packages.clone();
        s.java_packages = java_packages.clone();
    }
    services
}

fn provenance(source: Source, confidence: Confidence, reason: &str) -> Provenance {
    Provenance { source, rule: Some("links/grpc".into()), confidence, reason: Some(reason.into()) }
}

/// A method several services of the workspace implement becomes one endpoint
/// each, and a call goes to the one the caller's settings name. A method no
/// code implements (its server is in a language marco does not read) gets an
/// endpoint where the `.proto` declares it, and a call the service that is
/// called like it, when the caller's settings name that service's host.
pub(crate) fn resolve(graph: &mut Graph, protos: &Protos, services: &Services) {
    if protos.is_empty() {
        return;
    }
    let is_grpc = |id: &str| id.starts_with(PREFIX);
    // Endpoint → the services that implement it.
    let mut by: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for n in graph.nodes.iter().filter(|n| is_grpc(&n.id)) {
        by.entry(n.id.clone()).or_default().extend(n.locations.iter().filter_map(|l| services.owner(&l.file)));
    }
    let files: BTreeMap<&str, &str> = graph.nodes.iter().filter_map(|n| Some((n.id.as_str(), n.locations.first()?.file.as_str()))).collect();
    let handled: BTreeMap<String, Option<usize>> = graph
        .edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Serves && is_grpc(&e.from))
        .map(|e| (e.id.clone(), files.get(e.to.as_str()).and_then(|f| services.owner(f))))
        .collect();
    for e in graph.edges.iter().filter(|e| handled.contains_key(&e.id)) {
        by.entry(e.from.clone()).or_default().extend(handled[&e.id]);
    }
    by.retain(|_, s| s.len() > 1);
    let split = |id: &str, s: usize| format!("{PREFIX}{}:{}", services.list[s].name, &id[PREFIX.len()..]);

    let mut made = Vec::new();
    for (id, implementers) in &by {
        let Some(node) = graph.nodes.iter().find(|n| n.id == *id) else { continue };
        for &s in implementers {
            let name = &services.list[s].name;
            let mut n = node.clone();
            n.id = split(id, s);
            n.name = format!("{} ({name})", node.name);
            n.attrs.insert("service".into(), json!(name));
            let own = |l: &Location| services.owner(&l.file) == Some(s);
            n.locations.retain(own);
            if n.locations.is_empty() {
                let served = graph.edges.iter().filter(|e| e.kind == EdgeKind::Serves && e.from == *id);
                n.locations = served.flat_map(|e| e.locations.iter().filter(|l| own(l)).cloned()).take(1).collect();
            }
            made.push(n);
        }
    }
    let mut missing: BTreeSet<String> = BTreeSet::new();
    let known: BTreeSet<String> = graph.nodes.iter().filter(|n| is_grpc(&n.id)).map(|n| n.id.clone()).collect();
    for e in graph.edges.iter_mut() {
        if e.kind == EdgeKind::Serves && by.contains_key(&e.from) {
            if let Some(s) = handled.get(&e.id).copied().flatten() {
                e.from = split(&e.from, s);
                e.id = format!("serves:{}->{}", e.from, e.to);
            }
        } else if e.kind == EdgeKind::Requests && is_grpc(&e.to) {
            let file = e.locations.first().map(|l| l.file.as_str()).unwrap_or("");
            match by.get(&e.to) {
                Some(implementers) => {
                    let named: Vec<_> = services.named_by(file).into_iter().filter(|r| implementers.contains(&r.service)).collect();
                    let to: BTreeSet<usize> = named.iter().map(|r| r.service).collect();
                    if to.len() == 1 {
                        e.to = split(&e.to, named[0].service);
                        note(e, &named, "several services implement the method, and a setting names this one's host");
                    } else {
                        missing.insert(e.to.clone());
                        lower(e, Confidence::Low);
                        reason(e, "several services implement the method, and no setting says which is called");
                    }
                }
                None if !known.contains(&e.to) => {
                    missing.insert(e.to.clone());
                    let service = e.to[PREFIX.len()..].split('/').next().unwrap_or("").rsplit('.').next().unwrap_or("");
                    let named: Vec<_> = services.named_by(file).into_iter().filter(|r| called_like(&services.list[r.service], service)).collect();
                    let to: BTreeSet<usize> = named.iter().map(|r| r.service).collect();
                    if to.len() == 1 {
                        e.attrs.insert("service".into(), json!(services.list[named[0].service].id()));
                        note(e, &named, "no code marco reads implements the method; a setting names the host of a service called like it");
                    } else {
                        reason(e, "no code marco reads implements the method");
                    }
                }
                None => {}
            }
        }
    }
    let used: BTreeSet<&str> = graph.edges.iter().flat_map(|e| [e.from.as_str(), e.to.as_str()]).collect();
    let gone: BTreeSet<String> = by.keys().filter(|id| !used.contains(id.as_str())).cloned().collect();
    graph.nodes.retain(|n| !gone.contains(&n.id));
    for s in &protos.services {
        for r in s.rpcs.iter().filter(|r| missing.contains(&s.endpoint(r))) {
            // Called, but where it runs is not known: a node without `path`, in no service.
            let node = GraphNode {
                id: s.endpoint(r),
                kind: NodeKind::Endpoint,
                name: s.shown(r),
                locations: vec![r.at.clone()],
                attrs: BTreeMap::from([("protocol".into(), json!("grpc"))]),
                provenance: provenance(Source::Config, Confidence::High, "declared in a .proto file"),
            };
            graph.nodes.retain(|n| n.id != node.id);
            made.push(node);
        }
    }
    graph.nodes.extend(made);
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

/// Is a service of the workspace called like a gRPC service: `cartservice` or `cart` for `CartService`?
fn called_like(s: &crate::services::Service, grpc: &str) -> bool {
    let bare = |n: &str| {
        let n = plain(n);
        n.strip_suffix("service").filter(|n| !n.is_empty()).map(String::from).unwrap_or(n)
    };
    s.hosts.iter().chain([&s.name]).any(|h| bare(h) == bare(grpc))
}

fn lower(e: &mut Edge, to: Confidence) {
    if to == Confidence::Low || e.provenance.confidence == Confidence::High {
        e.provenance.confidence = to;
    }
}

fn reason(e: &mut Edge, more: &str) {
    e.provenance.reason = Some(format!("{}; {more}", e.provenance.reason.clone().unwrap_or_default()));
}

/// Say which settings an edge's target comes from.
fn note(e: &mut Edge, named: &[crate::services::Reached], why: &str) {
    let settings: Vec<Value> = named
        .iter()
        .map(|r| json!({"variable": r.variable, "value": crate::secrets::shown(&r.variable, &r.setting.value), "file": r.setting.at.file, "line": r.setting.at.line}))
        .collect();
    e.attrs.insert("config".into(), json!(settings));
    lower(e, Confidence::Medium);
    reason(e, why);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn protos(files: &[(&str, &str)]) -> Protos {
        Protos::new(&files.iter().map(|(rel, text)| TextFile { rel: rel.to_string(), text: text.to_string() }).collect::<Vec<_>>())
    }

    #[test]
    fn reads_services_and_their_methods() {
        let p = protos(&[(
            "shop.proto",
            r#"syntax = "proto3";
// service Old { rpc Gone(A) returns (B); }
package shop.v1;
option go_package = "example.com/shop/v1;shopv1";
message Empty { string service = 1; string rpc = 2; }
/* service Older {
   rpc Gone(A) returns (B); } */
service CartService {
  option (a.b) = { x: "}" };
  rpc AddItem (Item) returns (Empty) {
    option (google.api.http) = { post: "/v1/items" body: "*" };
  }
  rpc Watch(stream Item) returns (stream Empty);
}
service Users{rpc Get(Id)returns(User){}}
"#,
        )]);
        let shown: Vec<String> = p.services.iter().flat_map(|s| s.rpcs.iter().map(|r| format!("{}:{}", s.key(r), r.at.line))).collect();
        assert_eq!(shown, ["shop.v1.CartService/AddItem:10", "shop.v1.CartService/Watch:13", "shop.v1.Users/Get:15"]);
        assert!(p.services[0].go_packages.contains("example.com/shop/v1"));
        let cart = &p.services[0];
        assert!(["AddItem", "addItem", "add_item"].iter().all(|n| cart.rpc(n).is_some_and(|r| r.name == "AddItem")));
        assert!(cart.rpc("Remove").is_none());
    }

    #[test]
    fn a_broken_file_is_read_as_far_as_it_goes() {
        for text in ["service", "service A {", "service A { rpc", "rpc X(", "/*", "\"é", "'\\é", "package", "}}}", "service A { rpc B(C"] {
            protos(&[("a.proto", text)]);
        }
    }

    #[test]
    fn versions_and_copies_of_a_service() {
        let v = |n: u8| format!("package orders.v{n}; service Orders {{ rpc Get(A) returns (B); }}");
        let p = protos(&[("v1.proto", &v(1)), ("copy/v1.proto", &v(1)), ("v2.proto", &v(2))]);
        assert_eq!(p.services.len(), 2);
        assert_eq!(p.find("Orders", "example.com/gen/orders/v2").map(Service::full).as_deref(), Some("orders.v2.Orders"));
        assert!(p.find("Orders", "example.com/gen/pb").is_none());
        assert!(protos(&[("h.proto", "package grpc.health.v1; service Health { rpc Check(A) returns (B); }")]).is_empty());
    }
}
