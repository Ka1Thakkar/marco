//! LangGraph: a `StateGraph` is a state machine declared in code. Its nodes
//! are the states, and its edges the transitions, read from the calls that
//! build it, so nothing is inferred:
//!
//! - `add_node("agent", fn)` and `add_node(fn)` (named after the function);
//! - `add_edge("a", "b")`, also from a list (`add_edge(["a", "b"], "c")`), and
//!   `add_sequence([...])`;
//! - `add_conditional_edges("a", router, {"continue": "tools", "end": END})`,
//!   with a list of targets, or with none, when the router's `return`s name
//!   them (`tools_condition` goes to `tools` or the end);
//! - `START`, `set_entry_point` and `set_finish_point`;
//! - `Send("b", ...)` wherever a target goes, also in a comprehension;
//! - `Command(goto="b")` in a node's function, and `add_node(..., destinations=(...))`.
//!
//! The graph's end is a state of its own, `END`.

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use super::domains::{enclosing, keyword, last, string};
use crate::domains::new_domain;
use crate::model::{Domain, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

const END: &str = "END";
const RULE: &str = "langgraph";

/// A state the graph's `START`/`END` constants or their string forms name.
fn special(name: &str) -> Option<&'static str> {
    match name {
        "START" | "__start__" => Some("START"),
        "END" | "__end__" => Some(END),
        _ => None,
    }
}

pub(super) fn machines(files: &[SourceFile]) -> Vec<Domain> {
    let mut out = Vec::new();
    for file in files {
        if !file.text.contains("StateGraph") {
            continue;
        }
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| {
            if n.kind() != "assignment" {
                return;
            }
            let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
            if left.kind() != "identifier"
                || right.kind() != "call"
                || right.child_by_field_name("function").is_none_or(|f| !matches!(last(text(f, src)), "StateGraph" | "MessageGraph"))
            {
                return;
            }
            out.extend(machine(file, n, text(left, src)));
        });
    }
    out
}

/// The node or nodes an argument names: a string, `START`/`END`, or a list of them.
fn names(n: Node, src: &str) -> Vec<String> {
    match n.kind() {
        "list" | "tuple" | "set" => named_children(n).into_iter().flat_map(|c| names(c, src)).collect(),
        "string" => string(n, src).map(|s| special(&s).map(str::to_string).unwrap_or(s)).into_iter().collect(),
        "identifier" | "attribute" => special(last(text(n, src))).map(|s| vec![s.to_string()]).unwrap_or_default(),
        // Fan-out: `[Send("write", {...}) for s in sections]`.
        "list_comprehension" => n.child_by_field_name("body").map(|b| names(b, src)).unwrap_or_default(),
        "call" if n.child_by_field_name("function").is_some_and(|f| last(text(f, src)) == "Send") => {
            arg(n, 0, "node", src).map(|a| names(a, src)).unwrap_or_default()
        }
        // `"a" if ready else "b"`: the two results, not the condition.
        "conditional_expression" => {
            let parts = named_children(n);
            parts.first().into_iter().chain(parts.get(2)).flat_map(|c| names(*c, src)).collect()
        }
        "parenthesized_expression" => named_children(n).into_iter().flat_map(|c| names(c, src)).collect(),
        _ => Vec::new(),
    }
}

fn arg<'t>(call: Node<'t>, i: usize, key: &str, src: &str) -> Option<Node<'t>> {
    call.child_by_field_name("arguments")
        .and_then(|a| named_children(a).into_iter().filter(|x| !matches!(x.kind(), "keyword_argument" | "comment")).nth(i))
        .or_else(|| keyword(call, key, src))
}

/// A function the file defines, by name.
fn function<'t>(root: Node<'t>, name: &str, src: &str) -> Option<Node<'t>> {
    let mut found = None;
    walk(root, &mut |n| {
        if found.is_none() && n.kind() == "function_definition" && n.child_by_field_name("name").is_some_and(|v| text(v, src) == name) {
            found = Some(n);
        }
    });
    found
}

/// The nodes a router's `return`s name (also through `Literal[...]` in its return annotation).
fn returned(func: Node, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(t) = func.child_by_field_name("return_type") {
        walk(t, &mut |n| out.extend(names(n, src)));
    }
    walk(func, &mut |n| {
        if n.kind() == "return_statement" && enclosing(n, "function_definition").is_some_and(|f| f.id() == func.id()) {
            for v in named_children(n) {
                out.extend(names(v, src));
            }
        }
    });
    let mut seen = std::collections::BTreeSet::new();
    out.retain(|n| seen.insert(n.clone()));
    out
}

/// One edge as read: from, to, the event that takes it, and where.
struct Edge<'t> {
    from: String,
    to: String,
    event: Option<String>,
    trigger: String,
    at: Node<'t>,
}

fn machine(file: &SourceFile, assignment: Node, var: &str) -> Option<Domain> {
    let src = file.text.as_str();
    let scope = enclosing(assignment, "function_definition").unwrap_or_else(|| file.tree_root());
    let root = file.tree_root();
    let mut states: Vec<String> = Vec::new();
    let mut funcs: Vec<(String, Node)> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut compiled = None;
    let mut calls = Vec::new();
    walk(scope, &mut |n| {
        if n.kind() == "call" && n.start_byte() > assignment.start_byte() {
            calls.push(n);
        }
    });
    for call in calls {
        let Some(f) = call.child_by_field_name("function").filter(|f| f.kind() == "attribute") else { continue };
        if f.child_by_field_name("object").is_none_or(|o| text(o, src) != var) {
            continue;
        }
        let method = f.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or("");
        let edge = |from: &str, to: &str, event: Option<String>, trigger: &str| Edge {
            from: from.to_string(),
            to: to.to_string(),
            event,
            trigger: trigger.to_string(),
            at: call,
        };
        match method {
            "add_node" => {
                let first = arg(call, 0, "node", src);
                let (name, func) = match first.and_then(|a| string(a, src)) {
                    Some(name) => (name, arg(call, 1, "action", src)),
                    None => (first.map(|a| last(text(a, src)).to_string()).unwrap_or_default(), first),
                };
                if name.is_empty() {
                    continue;
                }
                if !states.contains(&name) {
                    states.push(name.clone());
                }
                if let Some(func) = func.filter(|v| matches!(v.kind(), "identifier" | "attribute")) {
                    funcs.push((name.clone(), func));
                }
                for to in keyword(call, "destinations", src).map(|d| names(d, src)).unwrap_or_default() {
                    edges.push(edge(&name, &to, None, "goto"));
                }
            }
            "add_edge" => {
                let to = arg(call, 1, "end_key", src).map(|v| names(v, src)).unwrap_or_default();
                for from in arg(call, 0, "start_key", src).map(|v| names(v, src)).unwrap_or_default() {
                    for t in &to {
                        edges.push(edge(&from, t, None, "next"));
                    }
                }
            }
            "add_sequence" => {
                let steps: Vec<String> = arg(call, 0, "nodes", src)
                    .map(named_children)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|s| match s.kind() {
                        "tuple" => s.named_child(0).and_then(|n| string(n, src)),
                        _ => Some(last(text(s, src)).to_string()),
                    })
                    .collect();
                for s in &steps {
                    if !states.contains(s) {
                        states.push(s.clone());
                    }
                }
                for w in steps.windows(2) {
                    edges.push(edge(&w[0], &w[1], None, "next"));
                }
            }
            "add_conditional_edges" => {
                let Some(from) = arg(call, 0, "source", src).and_then(|v| names(v, src).into_iter().next()) else { continue };
                let router = arg(call, 1, "path", src);
                let trigger = router.map(|r| last(text(r, src)).to_string()).unwrap_or_else(|| "route".into());
                match arg(call, 2, "path_map", src) {
                    Some(map) if map.kind() == "dictionary" => {
                        for pair in named_children(map).into_iter().filter(|p| p.kind() == "pair") {
                            let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value")) else { continue };
                            let event = string(k, src).or_else(|| Some(text(k, src).to_string()));
                            for to in names(v, src) {
                                edges.push(edge(&from, &to, event.clone(), &trigger));
                            }
                        }
                    }
                    Some(list) => {
                        for to in names(list, src) {
                            edges.push(edge(&from, &to, None, &trigger));
                        }
                    }
                    None => {
                        let targets = match trigger.as_str() {
                            "tools_condition" => vec!["tools".to_string(), END.to_string()],
                            name => function(root, name, src).map(|func| returned(func, src)).unwrap_or_default(),
                        };
                        for to in targets {
                            edges.push(edge(&from, &to, None, &trigger));
                        }
                    }
                }
            }
            "set_entry_point" | "set_finish_point" => {
                for node in arg(call, 0, "key", src).map(|v| names(v, src)).unwrap_or_default() {
                    if method == "set_entry_point" {
                        edges.push(edge("START", &node, None, "start"));
                    } else {
                        edges.push(edge(&node, END, None, "finish"));
                    }
                }
            }
            "compile" => {
                compiled = enclosing(call, "assignment")
                    .and_then(|a| a.child_by_field_name("left"))
                    .filter(|l| l.kind() == "identifier")
                    .map(|l| text(l, src).to_string());
            }
            _ => {}
        }
    }
    // `Command(goto="b")` in a node's function.
    for (state, func) in &funcs {
        let Some(def) = function(root, last(text(*func, src)), src) else { continue };
        walk(def, &mut |n| {
            if n.kind() == "call"
                && n.child_by_field_name("function").is_some_and(|f| last(text(f, src)) == "Command")
                && let Some(goto) = keyword(n, "goto", src)
            {
                for to in names(goto, src) {
                    edges.push(Edge { from: state.clone(), to, event: None, trigger: "goto".into(), at: n });
                }
            }
        });
    }
    if states.is_empty() {
        return None;
    }
    let mut values = states.clone();
    if edges.iter().any(|e| e.to == END) {
        values.push(END.to_string());
    }
    let stem = file.rel.rsplit('/').next().unwrap_or(&file.rel).trim_end_matches(".py");
    let name = format!("{stem}.{}", compiled.as_deref().unwrap_or(var));
    let mut d = new_domain(&name, Realm::Lang("python"), values.clone(), loc(file, assignment));
    d.id = format!("langgraph:{}:{}", file.rel, compiled.as_deref().unwrap_or(var));
    d.explicit = true;
    for e in edges {
        if !values.contains(&e.to) || (e.from != "START" && !values.contains(&e.from)) {
            continue;
        }
        let start = e.from == "START";
        if start && !d.initial.contains(&e.to) {
            d.initial.push(e.to.clone());
        }
        d.transitions.push(Transition {
            from: if start { Vec::new() } else { vec![e.from] },
            to: vec![e.to],
            initial: start,
            trigger: e.trigger,
            owner: None,
            kind: if start { WriteKind::Create } else { WriteKind::Update },
            from_source: if start { FromSource::None } else { FromSource::Explicit },
            guards: Vec::new(),
            excludes_self_loop: false,
            event: e.event,
            write: loc(file, e.at),
            code: one_line(text(e.at, src), 100),
            confidence: Confidence::High,
            reason: Some("declared in a LangGraph StateGraph".into()),
            rule: Some(RULE.into()),
        });
    }
    Some(d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> SourceFile {
        SourceFile::parse("agents/support.py", text.to_string())
    }

    #[test]
    fn a_state_graph_is_a_machine() {
        let src = r#"
from typing import Literal
from langgraph.graph import StateGraph, START, END
from langgraph.prebuilt import tools_condition
from langgraph.types import Command

def route(state) -> Literal["escalate", "__end__"]:
    if state["angry"]:
        return "escalate"
    return END

def escalate(state):
    if state["many"]:
        return Command(goto=[Send("tools", {"x": x}) for x in state["xs"]])
    return Command(goto="human" if state["open"] else END)

def build():
    builder = StateGraph(State)
    builder.add_node("agent", call_model)
    builder.add_node("tools", tool_node)
    builder.add_node(escalate)
    builder.add_node("human", ask_human)
    builder.add_edge(START, "agent")
    builder.add_conditional_edges("agent", tools_condition)
    builder.add_conditional_edges("tools", route)
    builder.add_conditional_edges("human", decide, {"retry": "agent", "done": END})
    graph = builder.compile()
    return graph
"#;
        let d = &machines(&[file(src)])[0];
        assert_eq!(d.name, "support.graph");
        assert_eq!(d.values, ["agent", "tools", "escalate", "human", "END"]);
        assert_eq!(d.initial, ["agent"]);
        let t: Vec<String> = d
            .transitions
            .iter()
            .map(|t| format!("{} -{}{}-> {}", t.from.join(","), t.trigger, t.event.as_deref().map(|e| format!("/{e}")).unwrap_or_default(), t.to[0]))
            .collect();
        assert_eq!(
            t,
            [
                " -next-> agent",
                "agent -tools_condition-> tools",
                "agent -tools_condition-> END",
                "tools -route-> escalate",
                "tools -route-> END",
                "human -decide/retry-> agent",
                "human -decide/done-> END",
                "escalate -goto-> tools",
                "escalate -goto-> human",
                "escalate -goto-> END",
            ]
        );
        assert!(d.explicit);
    }
}
