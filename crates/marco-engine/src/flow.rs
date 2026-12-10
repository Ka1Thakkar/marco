//! How state moves through the code: which functions read a state, and the
//! calls that lead to the functions that read or write one.
//!
//! Reads are tests of a state field against literal states (`x.status ===
//! "paid"`, `switch (x.status)`, `["a", "b"].includes(x.status)`). Calls come
//! from the conservative call index, and only calls on a path to a function
//! that reads or writes state are kept, so the graph stays about state.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Location, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::json;
use tree_sitter::Node;

use crate::callers::CallIndex;
use crate::model::Domain;
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{is_function, loc, named_children, state_value, text, unwrap_expr, walk};
use crate::types::TypeIndex;
use crate::writes::{Basis, Evidence, imported_names, narrow, trigger_name};

/// The graph node for the code that contains `node`: the named function chain
/// (same naming as transition triggers), or the file for module-level code.
pub(crate) fn owner(node: Node, file: &SourceFile, entries: &BTreeMap<(usize, usize), String>) -> Owner {
    let name = trigger_name(node, &file.text, entries);
    if name == "(module scope)" {
        return (format!("file:{}", file.rel), file.rel.clone(), loc(file, file.tree_root()), NodeKind::File);
    }
    let mut definition = node;
    let mut cur = node.parent();
    while let Some(n) = cur {
        if is_function(n) {
            definition = n;
            break;
        }
        cur = n.parent();
    }
    let owner = crate::syntax::owner_type(node, &file.text);
    let id = crate::lang::fn_id(&file.rel, owner.as_deref(), &name);
    let shown = owner.map_or(name.clone(), |o| format!("{o}.{name}"));
    (id, shown, loc(file, definition), NodeKind::Function)
}

/// A test of `<x>.<field>` against literal values.
struct Test<'t> {
    at: Node<'t>,
    /// The property name in `<x>.<field>`, for the type tier.
    property: Node<'t>,
    field: String,
    values: BTreeSet<String>,
}

fn field_of<'t>(n: Node<'t>, src: &str) -> Option<(Node<'t>, String)> {
    let n = unwrap_expr(n);
    let p = n.child_by_field_name("property").filter(|_| n.kind() == "member_expression")?;
    Some((p, text(p, src).to_string()))
}

fn tests_in<'t>(file: &'t SourceFile) -> Vec<Test<'t>> {
    let src = file.text.as_str();
    let mut out = Vec::new();
    walk(file.tree_root(), &mut |n| match n.kind() {
        "binary_expression" => {
            let op = n.child_by_field_name("operator").map(|o| text(o, src)).unwrap_or("");
            if !matches!(op, "===" | "==" | "!==" | "!=") {
                return;
            }
            let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
            // `x.status === "paid"`, `Status.Paid === x.status`: either side can be the field.
            let pair = field_of(l, src)
                .and_then(|f| state_value(r, src).map(|v| (f, v)))
                .or_else(|| field_of(r, src).and_then(|f| state_value(l, src).map(|v| (f, v))));
            if let Some(((property, field), value)) = pair {
                out.push(Test { at: n, property, field, values: BTreeSet::from([value]) });
            }
        }
        "switch_statement" => {
            let Some((property, field)) = n.child_by_field_name("value").and_then(|v| field_of(v, src)) else { return };
            let mut values = BTreeSet::new();
            if let Some(body) = n.child_by_field_name("body") {
                for case in named_children(body).into_iter().filter(|c| c.kind() == "switch_case") {
                    if let Some(v) = case.child_by_field_name("value").and_then(|v| state_value(v, src)) {
                        values.insert(v);
                    }
                }
            }
            if !values.is_empty() {
                out.push(Test { at: n, property, field, values });
            }
        }
        "call_expression" => {
            // `["a", "b"].includes(x.status)`
            let Some(f) = crate::syntax::callee(n).filter(|f| f.kind() == "member_expression") else { return };
            if f.child_by_field_name("property").map(|p| text(p, src)) != Some("includes") {
                return;
            }
            let Some(array) = f.child_by_field_name("object").map(unwrap_expr).filter(|a| a.kind() == "array") else { return };
            let Some(arg) = n.child_by_field_name("arguments").and_then(|a| a.named_child(0)) else { return };
            let Some((property, field)) = field_of(arg, src) else { return };
            let items = named_children(array);
            let values: BTreeSet<String> = items.iter().filter_map(|i| state_value(*i, src)).collect();
            if !values.is_empty() && values.len() == items.len() {
                out.push(Test { at: n, property, field, values });
            }
        }
        _ => {}
    });
    out
}

/// A graph node for some code: id, name, definition, kind.
type Owner = (String, String, Location, NodeKind);

struct Reading {
    from: Owner,
    domain: String,
    values: BTreeSet<String>,
    locations: Vec<Location>,
    basis: Basis,
}

fn rank(c: &Confidence) -> u8 {
    match c {
        Confidence::High => 0,
        Confidence::Medium => 1,
        Confidence::Low => 2,
    }
}

fn provenance(confidence: Confidence, reason: String) -> Provenance {
    Provenance { source: Source::Syntax, rule: None, confidence, reason: Some(reason) }
}

pub(crate) fn append(graph: &mut Graph, files: &[SourceFile], facts: &Facts, domains: &[Domain], calls: &CallIndex, types: &TypeIndex) {
    let mut fields: HashMap<&str, Vec<usize>> = HashMap::new();
    for (di, d) in domains.iter().enumerate().filter(|(_, d)| !d.explicit) {
        let mut seen = BTreeSet::new();
        for h in &d.holders {
            if seen.insert(h.field.as_str()) {
                fields.entry(h.field.as_str()).or_default().push(di);
            }
        }
    }

    let mut readings: BTreeMap<(String, String), Reading> = BTreeMap::new();
    for (fi, file) in files.iter().enumerate() {
        let entries = facts.entries_for(fi);
        let imports = imported_names(file);
        for test in tests_in(file) {
            let Some(candidates) = fields.get(test.field.as_str()) else { continue };
            let matching: Vec<usize> = candidates.iter().copied().filter(|&di| test.values.iter().all(|v| domains[di].values.contains(v))).collect();
            if matching.is_empty() {
                continue;
            }
            let evidence = Evidence {
                file,
                field: &test.field,
                imports: &imports,
                typed: &|h| types.property_matches(file, test.property, h, files),
                declared: None,
            };
            let (chosen, basis) = narrow(domains, matching, &evidence);
            for di in chosen {
                let from = owner(test.at, file, &entries);
                let domain = format!("domain:{}", domains[di].id);
                let r = readings.entry((from.0.clone(), domain.clone())).or_insert_with(|| Reading {
                    from,
                    domain,
                    values: BTreeSet::new(),
                    locations: Vec::new(),
                    basis: basis.clone(),
                });
                // Keep the strongest reason seen for this function.
                if rank(&basis.confidence()) < rank(&r.basis.confidence()) {
                    r.basis = basis.clone();
                }
                r.values.extend(test.values.iter().cloned());
                let at = loc(file, test.at);
                if !r.locations.contains(&at) {
                    r.locations.push(at);
                }
            }
        }
    }

    let mut nodes: BTreeMap<String, GraphNode> = BTreeMap::new();
    let add_node = |nodes: &mut BTreeMap<String, GraphNode>, (id, name, location, kind): Owner| {
        nodes.entry(id.clone()).or_insert_with(|| GraphNode {
            id,
            kind,
            name,
            locations: vec![location],
            attrs: BTreeMap::new(),
            provenance: provenance(Confidence::High, "found in syntax".into()),
        });
    };
    let mut edges: BTreeMap<String, Edge> = BTreeMap::new();
    for r in readings.into_values() {
        let (confidence, reason) = (r.basis.confidence(), r.basis.reason());
        let id = format!("reads:{}->{}", r.from.0, r.domain);
        let from = r.from.0.clone();
        add_node(&mut nodes, r.from);
        edges.insert(
            id.clone(),
            Edge {
                id,
                kind: EdgeKind::Reads,
                from,
                to: r.domain,
                locations: r.locations,
                attrs: BTreeMap::from([("values".into(), json!(r.values))]),
                provenance: provenance(confidence, reason),
            },
        );
    }

    // Functions that touch state: writers already in the graph, and the readers above.
    let mut stateful: BTreeSet<String> =
        graph.edges.iter().filter(|e| e.kind == EdgeKind::Writes || e.kind == EdgeKind::Requests).map(|e| e.from.clone()).collect();
    stateful.extend(edges.values().map(|e| e.from.clone()));

    // Resolved calls between named functions, keyed by caller and callee.
    let mut owners: HashMap<usize, BTreeMap<(usize, usize), String>> = HashMap::new();
    let mut resolved: BTreeMap<(String, String), (Owner, Owner, Vec<Location>)> = BTreeMap::new();
    for (caller_file, call, callee_file, callee) in calls.resolved() {
        let caller_entries = owners.entry(caller_file).or_insert_with(|| facts.entries_for(caller_file)).clone();
        let from = owner(call, &files[caller_file], &caller_entries);
        let callee_entries = owners.entry(callee_file).or_insert_with(|| facts.entries_for(callee_file)).clone();
        let inside = callee.child_by_field_name("body").unwrap_or(callee);
        let to = owner(inside, &files[callee_file], &callee_entries);
        if from.3 != NodeKind::Function || to.3 != NodeKind::Function || from.0 == to.0 {
            continue;
        }
        let at = loc(&files[caller_file], call);
        let entry = resolved.entry((from.0.clone(), to.0.clone())).or_insert_with(|| (from, to, Vec::new()));
        if !entry.2.contains(&at) {
            entry.2.push(at);
        }
    }

    // Keep the calls that lead, directly or through other calls, to state.
    let mut callers_of: HashMap<&str, Vec<&str>> = HashMap::new();
    for (from, to) in resolved.keys() {
        callers_of.entry(to.as_str()).or_default().push(from.as_str());
    }
    let mut reaching: BTreeSet<String> = stateful.clone();
    let mut queue: VecDeque<String> = stateful.iter().cloned().collect();
    while let Some(id) = queue.pop_front() {
        for &caller in callers_of.get(id.as_str()).into_iter().flatten() {
            if reaching.insert(caller.to_string()) {
                queue.push_back(caller.to_string());
            }
        }
    }
    for ((from_id, to_id), (from, to, locations)) in resolved {
        if !reaching.contains(&to_id) {
            continue;
        }
        add_node(&mut nodes, from);
        add_node(&mut nodes, to);
        let id = format!("calls:{from_id}->{to_id}");
        edges.insert(
            id.clone(),
            Edge {
                id,
                kind: EdgeKind::Calls,
                from: from_id,
                to: to_id,
                locations,
                attrs: BTreeMap::new(),
                provenance: provenance(Confidence::High, "the call resolves to this function by scope or a relative import".into()),
            },
        );
    }

    let existing: BTreeSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    graph.nodes.extend(nodes.into_values().filter(|n| !existing.contains(&n.id)));
    graph.edges.extend(edges.into_values());
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

/// Record a fingerprint of each function's code (`hash`), so a comparison can
/// tell a function whose body changed from one that only moved. Whitespace is
/// collapsed first; the hash is FNV-1a, stable across runs and builds.
pub(crate) fn fingerprint<'a>(graph: &mut Graph, files: impl Iterator<Item = &'a SourceFile>) {
    let by_rel: HashMap<&str, &SourceFile> = files.map(|f| (f.rel.as_str(), f)).collect();
    let function = |n: Node| is_function(n) || crate::lang::LANGUAGES.iter().any(|l| l.is_function(n));
    for n in graph.nodes.iter_mut().filter(|n| matches!(n.kind, NodeKind::Function | NodeKind::UiComponent)) {
        let Some(l) = n.locations.first() else { continue };
        let Some(file) = by_rel.get(l.file.as_str()) else { continue };
        let point = tree_sitter::Point { row: l.line.saturating_sub(1), column: l.column.saturating_sub(1) };
        // The function around the location, as `owner` picks it: the innermost.
        let mut cur = file.tree_root().descendant_for_point_range(point, point);
        while let Some(n) = cur.filter(|n| !function(*n)) {
            cur = n.parent();
        }
        let Some(function) = cur else { continue };
        let mut hash: u64 = 0xcbf29ce484222325;
        let mut mix = |c: u8| hash = (hash ^ c as u64).wrapping_mul(0x100000001b3);
        let mut space = false;
        for b in text(function, &file.text).bytes() {
            if b.is_ascii_whitespace() {
                space = true;
                continue;
            }
            if std::mem::take(&mut space) {
                mix(b' ');
            }
            mix(b);
        }
        n.attrs.insert("hash".into(), json!(format!("{hash:016x}")));
    }
}
