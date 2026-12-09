//! UI components and how they touch state: which functions are components,
//! which handlers their events run (`onClick={save}`), and which state their
//! selectors read (`useSelector((s) => s.books.status)`).
//!
//! A component is a function with a PascalCase name that renders JSX. An event
//! handler is kept only when it leads to state (its function already sits in
//! the flow graph), so the graph stays about state, not every button.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, NodeKind, Provenance, Source};
use serde_json::json;
use tree_sitter::Node;

use crate::callers::CallIndex;
use crate::flow::owner;
use crate::model::Domain;
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{is_function, loc, one_line, text, unwrap_expr, walk};

fn renders_jsx(f: Node) -> bool {
    let mut found = false;
    walk(f, &mut |n| found |= matches!(n.kind(), "jsx_element" | "jsx_self_closing_element" | "jsx_fragment"));
    found
}

/// The PascalCase name a function is declared under, directly or through a
/// wrapper (`const Card = memo(function Card() {...})`, `forwardRef((p, r) => ...)`).
fn component_name<'t>(f: Node<'t>, src: &'t str) -> Option<&'t str> {
    let mut name = f.child_by_field_name("name").map(|n| text(n, src));
    let mut cur = f.parent();
    while name.is_none()
        && let Some(n) = cur
    {
        match n.kind() {
            "variable_declarator" => name = n.child_by_field_name("name").filter(|v| v.kind() == "identifier").map(|v| text(v, src)),
            "arguments" | "call_expression" | "parenthesized_expression" => {}
            _ => break,
        }
        cur = n.parent();
    }
    name.filter(|n| n.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
}

/// A selector's root call: `useSelector`, `useAppSelector`, a Zustand store hook (`useBookStore`).
fn is_selector_hook(callee: &str) -> bool {
    let last = callee.rsplit('.').next().unwrap_or(callee);
    last.starts_with("use") && (last.ends_with("Selector") || last.ends_with("Store"))
}

pub(crate) fn append(graph: &mut Graph, files: &[SourceFile], facts: &Facts, calls: &CallIndex, domains: &[Domain]) {
    let present: BTreeSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    // Fields that hold exactly one shared (non-local) state, for selectors.
    let mut by_field: HashMap<&str, BTreeSet<usize>> = HashMap::new();
    for (di, d) in domains.iter().enumerate().filter(|(_, d)| !d.explicit) {
        for h in d.holders.iter().filter(|h| !h.local) {
            by_field.entry(h.field.as_str()).or_default().insert(di);
        }
    }

    let mut components: BTreeSet<String> = BTreeSet::new();
    let mut edges: BTreeMap<String, Edge> = BTreeMap::new();
    let mut new_nodes = Vec::new();
    for (fi, file) in files.iter().enumerate() {
        if !matches!(file.rel.rsplit('.').next(), Some("tsx" | "jsx" | "js")) {
            continue;
        }
        let src = file.text.as_str();
        let entries = facts.entries_for(fi);
        let mut found: Vec<Node> = Vec::new();
        walk(file.tree_root(), &mut |n| {
            if is_function(n) && component_name(n, src).is_some() && renders_jsx(n) {
                found.push(n);
            }
        });
        for f in found {
            let body = f.child_by_field_name("body").unwrap_or(f);
            let inside = body.child(0).unwrap_or(body);
            let component = owner(inside, file, &entries);
            let id = component.0.clone();
            components.insert(id.clone());

            // Events: `onClick={save}` and `onClick={() => save(id)}`.
            walk(body, &mut |attr| {
                if attr.kind() != "jsx_attribute" {
                    return;
                }
                let (Some(name), Some(value)) = (attr.named_child(0), attr.named_child(1)) else { return };
                let event = text(name, src);
                if !(event.starts_with("on") && event[2..].starts_with(|c: char| c.is_ascii_uppercase())) {
                    return;
                }
                let Some(expr) = (value.kind() == "jsx_expression").then(|| value.named_child(0)).flatten().map(unwrap_expr) else { return };
                let element = attr.parent().and_then(|e| e.child_by_field_name("name")).map(|n| text(n, src).to_string()).unwrap_or_default();
                let mut targets: Vec<Node> = Vec::new();
                if matches!(expr.kind(), "identifier" | "member_expression") {
                    targets.push(expr);
                } else if is_function(expr) {
                    walk(expr, &mut |c| {
                        if c.kind() == "call_expression"
                            && let Some(callee) = c.child_by_field_name("function")
                        {
                            targets.push(callee);
                        }
                    });
                }
                for target in targets {
                    let Some((tf, function)) = calls.function_for(fi, target) else { continue };
                    let target_file = &files[tf];
                    let inner = function.child_by_field_name("body").unwrap_or(function);
                    let to = owner(inner.child(0).unwrap_or(inner), target_file, &facts.entries_for(tf));
                    if to.0 == id || !present.contains(&to.0) {
                        continue;
                    }
                    let edge_id = format!("triggers:{id}->{}:{event}", to.0);
                    let at = loc(file, attr);
                    let e = edges.entry(edge_id.clone()).or_insert_with(|| Edge {
                        id: edge_id,
                        kind: EdgeKind::Triggers,
                        from: id.clone(),
                        to: to.0.clone(),
                        locations: Vec::new(),
                        attrs: BTreeMap::from([("event".into(), json!(event)), ("element".into(), json!(element))]),
                        provenance: Provenance {
                            source: Source::Syntax,
                            rule: Some("ui/event".into()),
                            confidence: Confidence::High,
                            reason: Some("the event handler calls this function, which leads to state".into()),
                        },
                    });
                    if !e.locations.contains(&at) {
                        e.locations.push(at);
                    }
                }
            });

            // Selectors: `useSelector((s) => s.books.status)` reads `status`.
            walk(body, &mut |call| {
                if call.kind() != "call_expression" {
                    return;
                }
                let Some(callee) = call.child_by_field_name("function") else { return };
                if !is_selector_hook(text(callee, src)) {
                    return;
                }
                let Some(selector) =
                    call.child_by_field_name("arguments").and_then(|a| a.named_child(0)).map(unwrap_expr).filter(|s| is_function(*s))
                else {
                    return;
                };
                walk(selector, &mut |m| {
                    if m.kind() != "member_expression" || m.parent().is_some_and(|p| p.kind() == "member_expression") {
                        return;
                    }
                    let Some(field) = m.child_by_field_name("property").map(|p| text(p, src)) else { return };
                    let Some(set) = by_field.get(field).filter(|s| s.len() == 1) else { return };
                    let domain = format!("domain:{}", domains[*set.iter().next().unwrap()].id);
                    let edge_id = format!("reads:{id}->{domain}");
                    let at = loc(file, m);
                    let e = edges.entry(edge_id.clone()).or_insert_with(|| Edge {
                        id: edge_id,
                        kind: EdgeKind::Reads,
                        from: id.clone(),
                        to: domain,
                        locations: Vec::new(),
                        attrs: BTreeMap::from([("via".into(), json!(one_line(text(callee, src), 40)))]),
                        provenance: Provenance {
                            source: Source::Syntax,
                            rule: Some("ui/selector".into()),
                            confidence: Confidence::Medium,
                            reason: Some(format!("the selector reads `{field}`, which only this state set has")),
                        },
                    });
                    if !e.locations.contains(&at) {
                        e.locations.push(at);
                    }
                });
            });
            new_nodes.push(component);
        }
    }

    // A component with an event or selector edge joins the graph; existing
    // nodes for components (writers, readers, callers) are marked as such.
    let used: BTreeSet<&str> = edges.values().map(|e| e.from.as_str()).collect();
    let mut ids = present;
    for (id, name, location, _) in new_nodes {
        if used.contains(id.as_str()) && ids.insert(id.clone()) {
            graph.nodes.push(marco_graph::Node {
                id,
                kind: NodeKind::UiComponent,
                name,
                locations: vec![location],
                attrs: BTreeMap::new(),
                provenance: Provenance { source: Source::Syntax, rule: Some("ui/component".into()), confidence: Confidence::High, reason: None },
            });
        }
    }
    for n in graph.nodes.iter_mut().filter(|n| components.contains(&n.id)) {
        n.kind = NodeKind::UiComponent;
    }
    // A reads edge from flow (`x.status === "done"` in the component) wins over the selector's.
    let existing: BTreeSet<String> = graph.edges.iter().map(|e| e.id.clone()).collect();
    graph.edges.extend(edges.into_values().filter(|e| !existing.contains(&e.id)));
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

#[cfg(test)]
mod tests {
    use crate::index_sources;
    use marco_graph::{EdgeKind, NodeKind};

    #[test]
    fn components_events_and_selectors() {
        let store = r#"
            import { createSlice } from "@reduxjs/toolkit";
            export type Status = "idle" | "loading" | "done";
            export interface BooksState { status: Status }
            const initialState: BooksState = { status: "idle" };
            export const books = createSlice({
                name: "books",
                initialState,
                reducers: { finish(state) { state.status = "done"; } },
            });
        "#;
        let api = r#"
            export async function saveBook(book: { state: "draft" | "saved" }) { book.state = "saved"; }
            export function log(message: string) { console.log(message); }
        "#;
        let view = r#"
            import { useSelector } from "react-redux";
            import { saveBook, log } from "./api";
            export function BookCard({ book }) {
                const status = useSelector((s) => s.books.status);
                const onSave = () => saveBook(book);
                return (
                    <div>
                        <button onClick={() => saveBook(book)}>Save</button>
                        <button onClick={() => log("hi")}>Log</button>
                        {status === "done" ? <span /> : null}
                    </div>
                );
            }
            export const Plain = memo(function Plain() { return <p />; });
            function helper() { return 1; }
        "#;
        let g = index_sources(&[("store.ts", store), ("api.ts", api), ("BookCard.tsx", view)], &["@reduxjs/toolkit", "react-redux"]).unwrap();
        let card = g.node("fn:BookCard.tsx:BookCard").expect("component node");
        assert_eq!(card.kind, NodeKind::UiComponent);
        let triggers: Vec<_> = g.edges.iter().filter(|e| e.kind == EdgeKind::Triggers).collect();
        assert_eq!(triggers.len(), 1, "{triggers:?}");
        assert_eq!((triggers[0].to.as_str(), triggers[0].attrs["event"].as_str()), ("fn:api.ts:saveBook", Some("onClick")));
        assert!(g.edges.iter().any(|e| e.kind == EdgeKind::Reads && e.from == card.id), "the component reads the books status");
        assert!(g.node("fn:BookCard.tsx:Plain").is_none(), "a component that touches no state stays out");
    }
}
