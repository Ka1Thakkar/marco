//! Language adapters. TypeScript (with JavaScript) is the core path; every
//! further language plugs in here by implementing [`Language`] and adding one
//! line to [`LANGUAGES`]. Loading, parsing, realm names, report labels,
//! fingerprints and the flow graph all go through the adapter, so a new
//! language touches no other module.
//!
//! An adapter reports what it finds in the shared model: state domains (with
//! holders and transitions) and a [`Flow`] of graph nodes and edges. Function
//! nodes use the id scheme `fn:{file}:{trigger}`, the same one transitions
//! use, so a call or endpoint lands on the function that writes the state.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;

use ast_grep_language::SupportLang;
use marco_graph::{Confidence, Edge, EdgeKind, Graph, Location, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::{Value, json};
use tree_sitter::Node;

use crate::grpc::{Protos, Rpc, Service};
use crate::model::Domain;
use crate::source::{SourceFile, TextFile};

pub(crate) trait Language: Sync {
    /// Short id: the realm in the graph and the prefix of domain ids (`java`).
    fn id(&self) -> &'static str;
    /// What a domain declared in this language is called in reports (`Java enum`).
    fn domain_label(&self) -> &'static str;
    fn extensions(&self) -> &'static [&'static str];
    fn grammar(&self) -> SupportLang;
    /// Files that are not the application: tests, fixtures, build output.
    fn skips(&self, _rel: &str) -> bool {
        false
    }
    /// Other files the adapter reads as text: schema migrations, configuration.
    fn resource(&self, _rel: &str) -> bool {
        false
    }
    /// State domains with their holders and transitions.
    fn domains(&self, files: &LangFiles) -> Vec<Domain>;
    /// Endpoints, events and calls. `graph` already holds the writes.
    fn flow(&self, _files: &LangFiles, _graph: &Graph) -> Flow {
        Flow::default()
    }
    /// Is this syntax node a function (for fingerprints)?
    fn is_function(&self, _n: Node) -> bool {
        false
    }
}

/// Every language besides TypeScript, in the order their files are kept.
pub(crate) const LANGUAGES: &[&dyn Language] =
    &[&crate::go::Go, &crate::java::Java, &crate::kotlin::Kotlin, &crate::python::Python, &crate::rust::Rust, &crate::zig::Zig];

/// One language's files: parsed sources and the resources it asked for.
#[derive(Default)]
pub(crate) struct LangFiles {
    pub sources: Vec<SourceFile>,
    pub resources: Vec<TextFile>,
    /// The gRPC services the workspace declares, the same for every language.
    pub protos: Arc<Protos>,
}

/// Empty file lists, one per adapter.
pub(crate) fn files() -> Vec<LangFiles> {
    LANGUAGES.iter().map(|_| LangFiles::default()).collect()
}

/// A file an adapter keeps: a source it parses, or a resource it reads as text.
pub(crate) enum Claim {
    Source(SourceFile),
    Resource(TextFile),
}

/// The adapter that reads a path and the file it keeps. `None` when no adapter
/// wants it; paths an adapter skips are claimed but keep nothing.
pub(crate) fn claim(rel: &str, text: impl FnOnce() -> Option<String>) -> Option<Option<(usize, Claim)>> {
    if let Some((i, l)) = for_path(rel) {
        return Some((!l.skips(rel)).then(text).flatten().map(|text| (i, Claim::Source(SourceFile::parse(rel, text)))));
    }
    let i = LANGUAGES.iter().position(|l| l.resource(rel) && !l.skips(rel))?;
    Some(text().map(|text| (i, Claim::Resource(TextFile { rel: rel.into(), text }))))
}

/// Keep a claimed file in its adapter's list.
pub(crate) fn keep(langs: &mut [LangFiles], (i, file): (usize, Claim)) {
    match file {
        Claim::Source(f) => langs[i].sources.push(f),
        Claim::Resource(f) => langs[i].resources.push(f),
    }
}

/// Keep a file in the list of the adapter that reads it. `false` when no
/// adapter wants it.
pub(crate) fn add(langs: &mut [LangFiles], rel: &str, text: impl FnOnce() -> Option<String>) -> bool {
    let Some(claimed) = claim(rel, text) else { return false };
    if let Some(c) = claimed {
        keep(langs, c);
    }
    true
}

/// The adapter that reads a path, and its index in [`LANGUAGES`].
pub(crate) fn for_path(rel: &str) -> Option<(usize, &'static dyn Language)> {
    let ext = rel.rsplit('.').next()?;
    LANGUAGES.iter().enumerate().find(|(_, l)| l.extensions().contains(&ext)).map(|(i, l)| (i, *l))
}

pub(crate) fn by_id(id: &str) -> Option<&'static dyn Language> {
    LANGUAGES.iter().find(|l| l.id() == id).copied()
}

/// An HTTP route a server in this language declares, so clients in other
/// languages (a TypeScript `fetch`) can be matched to it.
pub(crate) struct HttpRoute {
    pub method: String,
    pub path: String,
    pub endpoint: String,
    /// Where it is declared: the same route in two services is two declarations.
    pub location: Location,
    /// How many segments of the path its clients may keep in the base of their
    /// URLs (`/api/v1`): `{?}/orders` can be `/api/v1/orders`.
    pub base: usize,
}

/// What an adapter adds to the flow graph.
#[derive(Default)]
pub(crate) struct Flow {
    pub nodes: BTreeMap<String, GraphNode>,
    pub edges: BTreeMap<String, Edge>,
    pub routes: Vec<HttpRoute>,
}

/// A route path with its parameters as `:id`: `{id}` (FastAPI, Actix, Axum), `<int:id>`
/// (Flask, Django), `<id>` and `<path..>` (Rocket), `(?P<id>...)` (Django), `:id` (Axum).
pub(crate) fn normalize(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path.trim_start_matches('^').trim_end_matches('$');
    while let Some(c) = rest.chars().next() {
        let (piece, used) = match c {
            '{' => match rest.find('}') {
                Some(e) => (format!(":{}", rest[1..e].split(':').next().unwrap_or("").trim_start_matches('*')), e + 1),
                None => (c.to_string(), 1),
            },
            '<' => match rest.find('>') {
                Some(e) => (format!(":{}", rest[1..e].rsplit(':').next().unwrap_or("").trim_end_matches("..")), e + 1),
                None => (c.to_string(), 1),
            },
            '(' if rest.starts_with("(?P<") => match (rest.find('>'), rest.find(')')) {
                (Some(g), Some(e)) if g < e => (format!(":{}", &rest[4..g]), e + 1),
                _ => (c.to_string(), 1),
            },
            _ => (c.to_string(), c.len_utf8()),
        };
        out.push_str(&piece);
        rest = &rest[used..];
    }
    let joined = format!("/{}", out.trim_start_matches('/'));
    if joined.len() > 1 { joined.trim_end_matches('/').to_string() } else { joined }
}

/// A function's graph id: `fn:{file}:{name}`, or `fn:{file}:{Type}.{name}` for a method, so two
/// types' methods of one name in one file are two nodes. Transitions and every adapter's flow
/// build ids here, from `syntax::owner_type`.
pub(crate) fn fn_id(file: &str, owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(o) => format!("fn:{file}:{o}.{name}"),
        None => format!("fn:{file}:{name}"),
    }
}

pub(crate) fn join(prefix: &str, path: &str) -> String {
    let path = path.trim_start_matches('^').trim_end_matches('$');
    normalize(&format!("{}/{}", prefix.trim_end_matches('/'), path.trim_start_matches('/')))
}

fn provenance(source: Source, rule: &str, confidence: Confidence, reason: &str) -> Provenance {
    Provenance { source, rule: Some(rule.into()), confidence, reason: Some(reason.into()) }
}

impl Flow {
    pub fn function(&mut self, id: &str, name: &str, location: Location) {
        self.nodes.entry(id.into()).or_insert_with(|| GraphNode {
            id: id.into(),
            kind: NodeKind::Function,
            name: name.into(),
            locations: vec![location],
            attrs: BTreeMap::new(),
            provenance: provenance(Source::Syntax, "flow", Confidence::High, "found in syntax"),
        });
    }

    /// An endpoint (`protocol` is `http`, `event`, `topic`, `schedule`), its
    /// id, and the function that serves it.
    pub fn endpoint(
        &mut self,
        protocol: &str,
        key: &str,
        name: String,
        location: Location,
        mut attrs: BTreeMap<String, Value>,
        handler: &str,
    ) -> String {
        let id = format!("endpoint:{protocol}:{key}");
        let rule = &format!("links/{protocol}");
        attrs.insert("protocol".into(), json!(protocol));
        self.nodes.entry(id.clone()).or_insert_with(|| GraphNode {
            id: id.clone(),
            kind: NodeKind::Endpoint,
            name,
            locations: vec![location.clone()],
            attrs,
            provenance: provenance(Source::Recognizer, rule, Confidence::High, "declared by the server side"),
        });
        // A gateway route from configuration has no function behind it.
        if handler.is_empty() {
            return id;
        }
        let edge = format!("serves:{id}->{handler}");
        self.edges.entry(edge.clone()).or_insert_with(|| Edge {
            id: edge,
            kind: EdgeKind::Serves,
            from: id.clone(),
            to: handler.into(),
            locations: vec![location],
            attrs: BTreeMap::new(),
            provenance: provenance(Source::Recognizer, rule, Confidence::High, "the framework runs this function for the endpoint"),
        });
        id
    }

    /// A gRPC method, and the function that implements it. Empty when it is not known: the
    /// method is served where it is registered then, next to where others implement it.
    pub fn rpc(&mut self, service: &Service, rpc: &Rpc, location: Location, handler: &str) {
        let id = self.endpoint("grpc", &service.key(rpc), service.shown(rpc), location.clone(), service.attrs(rpc), handler);
        if let Some(n) = self.nodes.get_mut(&id).filter(|n| handler.is_empty() && !n.locations.contains(&location)) {
            n.locations.push(location);
        }
    }

    /// A call of a gRPC method through a client generated from its `.proto` file.
    pub fn rpc_call(&mut self, from: &str, service: &Service, rpc: &Rpc, location: Location, code: String) {
        let why = "calls a method of a gRPC client, declared in a .proto file";
        self.request(from, &service.endpoint(rpc), location, "grpc", code, (Confidence::High, why));
    }

    /// A route; `service` tells apart routes with one path in several
    /// services of a repository (`order-service:GET /orders/:id`).
    pub fn http_route(&mut self, method: &str, path: &str, location: Location, handler: &str, framework: &str, service: Option<&str>) -> String {
        let route = format!("{method} {path}");
        let mut attrs = BTreeMap::from([("method".into(), json!(method)), ("path".into(), json!(path)), ("framework".into(), json!(framework))]);
        let (key, name) = match service {
            Some(s) => {
                attrs.insert("service".into(), json!(s));
                (format!("{s}:{route}"), format!("{route} ({s})"))
            }
            None => (route.clone(), route),
        };
        let id = self.endpoint("http", &key, name, location.clone(), attrs, handler);
        if !self.routes.iter().any(|r| r.endpoint == id && r.location.file == location.file) {
            self.routes.push(HttpRoute { method: method.into(), path: path.into(), endpoint: id.clone(), location, base: 0 });
        }
        id
    }

    /// The first `base` segments of this route's path are its API's own.
    pub fn under(&mut self, route: &str, base: usize) {
        for r in self.routes.iter_mut().filter(|r| r.endpoint == route) {
            r.base = base;
        }
    }

    /// A route that forwards what it receives (a gateway route): a request
    /// from the route's endpoint to the URL it forwards to.
    pub fn http_forward(&mut self, route: &str, method: &str, url: &str, location: Location) {
        let id = format!("endpoint:http:{method} {url}");
        let confidence = if url.contains("{?}") { Confidence::Low } else { Confidence::Medium };
        let reason = "a gateway route forwards requests to this URL";
        self.nodes.entry(id.clone()).or_insert_with(|| GraphNode {
            id: id.clone(),
            kind: NodeKind::Endpoint,
            name: format!("{method} {url}"),
            locations: vec![location.clone()],
            attrs: BTreeMap::from([("method".into(), json!(method)), ("url".into(), json!(url))]),
            provenance: provenance(Source::Recognizer, "http/gateway", confidence, reason),
        });
        let edge = format!("requests:{route}->{id}");
        self.edges.entry(edge.clone()).or_insert_with(|| Edge {
            id: edge,
            kind: EdgeKind::Requests,
            from: route.into(),
            to: id,
            locations: vec![location],
            attrs: BTreeMap::from([("via".into(), json!("gateway")), ("code".into(), json!(format!("forwards to {url}")))]),
            provenance: provenance(Source::Recognizer, "links/http", confidence, reason),
        });
    }

    /// An HTTP call a client makes: a node for the URL it calls
    /// (`endpoint:http:GET {url}`, matched to a declared route later), and the
    /// request. Unknown URL parts are placeholders (`{id}`, `{env:API_URL}`, `{?}`).
    pub fn http_call(&mut self, from: &str, method: &str, url: &str, location: Location, library: &str, code: String) {
        let route = format!("{method} {url}");
        let id = format!("endpoint:http:{route}");
        let confidence = if url.contains("{?}") || method == "{?}" {
            Confidence::Low
        } else if url.contains('{') {
            Confidence::Medium
        } else {
            Confidence::High
        };
        let reason = "Static HTTP client syntax; unresolved URL parts are placeholders";
        self.nodes.entry(id.clone()).or_insert_with(|| GraphNode {
            id: id.clone(),
            kind: NodeKind::Endpoint,
            name: route,
            locations: vec![location.clone()],
            attrs: BTreeMap::from([("method".into(), json!(method)), ("url".into(), json!(url))]),
            provenance: provenance(Source::Recognizer, &format!("http/{library}"), confidence, reason),
        });
        self.request(from, &id, location, library, code, (confidence, reason));
    }

    /// `why` is how sure the link is, and the reason.
    pub fn request(&mut self, from: &str, endpoint: &str, location: Location, via: &str, code: String, why: (Confidence, &str)) {
        let (confidence, reason) = why;
        let mut id = format!("requests:{}:{}:{}", location.file, location.line, location.column);
        // One call can reach two endpoints (`publish("orders", "orders.dlq", m)`).
        if self.edges.get(&id).is_some_and(|e| e.to != endpoint) {
            id = format!("{id}:{endpoint}");
        }
        let protocol = endpoint.split(':').nth(1).unwrap_or("");
        self.edges.entry(id.clone()).or_insert_with(|| Edge {
            id,
            kind: EdgeKind::Requests,
            from: from.into(),
            to: endpoint.into(),
            locations: vec![location],
            attrs: BTreeMap::from([("via".into(), json!(via)), ("code".into(), json!(code))]),
            provenance: provenance(Source::Recognizer, &format!("links/{protocol}"), confidence, reason),
        });
    }

    pub fn call(&mut self, from: &str, to: &str, location: Location, confidence: Confidence, reason: &str) {
        let id = format!("calls:{from}->{to}");
        let e = self.edges.entry(id.clone()).or_insert_with(|| Edge {
            id,
            kind: EdgeKind::Calls,
            from: from.into(),
            to: to.into(),
            locations: Vec::new(),
            attrs: BTreeMap::new(),
            provenance: Provenance { source: Source::Syntax, rule: None, confidence, reason: Some(reason.into()) },
        });
        if !e.locations.contains(&location) {
            e.locations.push(location);
        }
    }

    /// Keep only the calls that lead, directly or through other calls, to a
    /// function that writes state or requests an endpoint; drop the function
    /// nodes nothing refers to any more.
    pub fn prune(&mut self, graph: &Graph) {
        let mut stateful: BTreeSet<String> = graph.edges.iter().filter(|e| e.kind == EdgeKind::Writes).map(|e| e.from.clone()).collect();
        stateful.extend(self.edges.values().filter(|e| e.kind == EdgeKind::Requests).map(|e| e.from.clone()));
        let mut callers_of: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in self.edges.values().filter(|e| e.kind == EdgeKind::Calls) {
            callers_of.entry(e.to.as_str()).or_default().push(e.from.as_str());
        }
        let mut reaching = stateful.clone();
        let mut queue: VecDeque<String> = stateful.into_iter().collect();
        while let Some(id) = queue.pop_front() {
            for &caller in callers_of.get(id.as_str()).into_iter().flatten() {
                if reaching.insert(caller.to_string()) {
                    queue.push_back(caller.to_string());
                }
            }
        }
        self.edges.retain(|_, e| e.kind != EdgeKind::Calls || reaching.contains(&e.to));
        let used: BTreeSet<&str> = self.edges.values().flat_map(|e| [e.from.as_str(), e.to.as_str()]).collect();
        self.nodes.retain(|id, n| n.kind != NodeKind::Function || used.contains(id.as_str()));
    }
}

/// Add each adapter's flow to the graph; a node the graph already has is kept. A gRPC method
/// may be served in several languages: its node has the places of all.
pub(crate) fn merge(graph: &mut Graph, flows: Vec<Flow>) {
    let mut ids: BTreeSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    let mut edges: BTreeSet<String> = graph.edges.iter().map(|e| e.id.clone()).collect();
    for flow in flows {
        for (id, n) in flow.nodes {
            if ids.insert(id) {
                graph.nodes.push(n);
            } else if n.id.starts_with(crate::grpc::PREFIX)
                && let Some(had) = graph.nodes.iter_mut().find(|x| x.id == n.id)
            {
                had.locations.extend(n.locations);
            }
        }
        for (id, e) in flow.edges {
            if edges.insert(id) {
                graph.edges.push(e);
            }
        }
    }
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}
