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
//! Calls belong to the `StateGraph(...)` they are made on, chained or through
//! the name it is given. Node names may be constants (`AGENT = "agent"`,
//! `Node.AGENT`). The graph's end is a state of its own, `END`.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use super::domains::{enclosing, keyword, last, string};
use crate::domains::new_domain;
use crate::model::{Domain, Realm, Transition};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

const START: &str = "START";
const END: &str = "END";
const RULE: &str = "langgraph";

/// A state the graph's `START`/`END` constants or their string forms name.
fn special(name: &str) -> Option<&'static str> {
    match name {
        "START" | "__start__" => Some(START),
        "END" | "__end__" => Some(END),
        _ => None,
    }
}

pub(super) fn machines(files: &[SourceFile]) -> Vec<Domain> {
    let mut out: Vec<Domain> = Vec::new();
    if !files.iter().any(builds) {
        return out;
    }
    // Constants of every file, for the names a graph's file imports.
    let mut shared: HashMap<String, BTreeSet<String>> = HashMap::new();
    for file in files {
        for (name, value) in constants(file.tree_root(), None, &file.text) {
            shared.entry(name).or_default().insert(value);
        }
    }
    let shared: HashMap<String, String> =
        shared.into_iter().filter(|(_, v)| v.len() == 1).filter_map(|(k, v)| Some((k, v.into_iter().next()?))).collect();
    for file in files.iter().filter(|f| builds(f)) {
        let src = file.text.as_str();
        let mut made = Vec::new();
        walk(file.tree_root(), &mut |n| {
            if starts(n, src) {
                made.push(n);
            }
        });
        let mut taken: BTreeMap<String, usize> = BTreeMap::new();
        for n in made {
            let Some(mut d) = machine(file, n, &shared) else { continue };
            // One name built twice in one function (in the branches of an `if`).
            let times = taken.entry(d.id.clone()).or_insert(0);
            *times += 1;
            if *times > 1 {
                d.id = format!("{}#{times}", d.id);
                d.name = format!("{}#{times}", d.name);
            }
            out.push(d);
        }
    }
    out
}

/// Is this the call that makes a graph?
fn starts(n: Node, src: &str) -> bool {
    n.kind() == "call" && n.child_by_field_name("function").is_some_and(|f| matches!(last(text(f, src)), "StateGraph" | "MessageGraph"))
}

fn builds(file: &SourceFile) -> bool {
    file.text.contains("StateGraph") || file.text.contains("MessageGraph")
}

/// `NAME = "text"` at module level or in `scope`, and in classes as `Class.NAME`.
fn constants(root: Node, scope: Option<Node>, src: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    walk(root, &mut |n| {
        if n.kind() != "assignment" {
            return;
        }
        let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right")) else { return };
        let Some(value) = string(r, src).filter(|_| l.kind() == "identifier") else { return };
        let func = enclosing(n, "function_definition");
        if func.is_some_and(|f| scope.is_none_or(|s| s.id() != f.id())) {
            return;
        }
        let class = enclosing(n, "class_definition").filter(|_| func.is_none()).and_then(|c| c.child_by_field_name("name"));
        let name = text(l, src);
        out.insert(class.map(|c| format!("{}.{name}", text(c, src))).unwrap_or_else(|| name.to_string()), value);
    });
    out
}

/// Reads node names in one file, constants included.
struct Names<'s> {
    src: &'s str,
    own: HashMap<String, String>,
    shared: &'s HashMap<String, String>,
}

impl Names<'_> {
    /// The text a constant holds: `AGENT`, `Node.AGENT`, `Node.AGENT.value`.
    fn constant(&self, n: Node) -> Option<String> {
        if !matches!(n.kind(), "identifier" | "attribute") {
            return None;
        }
        let name = text(n, self.src).trim_end_matches(".value");
        // Another file's lowercase name is as likely a function or a setting.
        let loud = !last(name).contains(|c: char| c.is_lowercase());
        let find = |name: &str| self.own.get(name).or_else(|| self.shared.get(name).filter(|_| loud));
        // `nodes.AGENT` is `AGENT` of a module.
        find(name).or_else(|| find(last(name)).filter(|_| loud)).cloned()
    }

    /// The node or nodes an argument names: a string, a constant, `START`/`END`, or a list of them.
    fn of(&self, n: Node) -> Vec<String> {
        let all = |n: Node| named_children(n).into_iter().flat_map(|c| self.of(c)).collect();
        match n.kind() {
            "list" | "tuple" | "set" | "parenthesized_expression" => all(n),
            "string" => string(n, self.src).map(|s| special(&s).map(str::to_string).unwrap_or(s)).into_iter().collect(),
            "identifier" | "attribute" => {
                let name = last(text(n, self.src));
                if let Some(s) = special(name) {
                    return vec![s.to_string()];
                }
                // A constant that is not found keeps its own name, as `add_node` does.
                let unread = || (!name.contains(|c: char| c.is_lowercase())).then(|| name.to_string());
                self.constant(n).or_else(unread).into_iter().collect()
            }
            // Fan-out: `[Send("write", {...}) for s in sections]`.
            "list_comprehension" => n.child_by_field_name("body").map(|b| self.of(b)).unwrap_or_default(),
            "call" if n.child_by_field_name("function").is_some_and(|f| last(text(f, self.src)) == "Send") => {
                arg(n, 0, "node", self.src).map(|a| self.of(a)).unwrap_or_default()
            }
            // `"a" if ready else "b"`: the two results, not the condition.
            "conditional_expression" => {
                let parts = named_children(n);
                parts.first().into_iter().chain(parts.get(2)).flat_map(|c| self.of(*c)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The nodes a router's `return`s name (also through `Literal[...]` in its return annotation).
    fn returned(&self, func: Node) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(t) = func.child_by_field_name("return_type") {
            walk(t, &mut |n| out.extend(self.of(n)));
        }
        walk(func, &mut |n| {
            if n.kind() == "return_statement" && enclosing(n, "function_definition").is_some_and(|f| f.id() == func.id()) {
                out.extend(named_children(n).into_iter().flat_map(|v| self.of(v)));
            }
        });
        let mut seen = BTreeSet::new();
        out.retain(|n| seen.insert(n.clone()));
        out
    }
}

fn arg<'t>(call: Node<'t>, i: usize, key: &str, src: &str) -> Option<Node<'t>> {
    call.child_by_field_name("arguments")
        .and_then(|a| named_children(a).into_iter().filter(|x| !matches!(x.kind(), "keyword_argument" | "comment")).nth(i))
        .or_else(|| keyword(call, key, src))
}

fn same(a: Option<Node>, b: Option<Node>) -> bool {
    a.map(|n| n.id()) == b.map(|n| n.id())
}

/// The function an expression in `scope` names: one nested in the scope, a
/// method of its class for `self.route`, one at module level, or else the
/// only one of its name in the file.
fn function<'t>(root: Node<'t>, scope: Option<Node<'t>>, n: Node<'t>, src: &str) -> Option<Node<'t>> {
    let name = last(text(n, src));
    let mut all = Vec::new();
    walk(root, &mut |d| {
        if d.kind() == "function_definition" && d.child_by_field_name("name").is_some_and(|v| text(v, src) == name) {
            all.push(d);
        }
    });
    let func = |d: &Node<'t>| enclosing(*d, "function_definition");
    let class = |d: Node<'t>| enclosing(d, "class_definition");
    let method = n.kind() == "attribute" && matches!(text(n, src).split('.').next(), Some("self" | "cls"));
    if method {
        let own = scope.and_then(class);
        return all.iter().find(|d| own.is_some() && func(d).is_none() && same(class(**d), own)).copied();
    }
    let nested = all.iter().find(|d| scope.is_some() && same(func(d), scope));
    let top = all.iter().find(|d| func(d).is_none() && class(**d).is_none());
    nested.or(top).or_else(|| all.first().filter(|_| all.len() == 1)).copied()
}

/// What a chain of calls is made on: `builder` in `builder.add_node(...).add_edge(...)`,
/// or the `StateGraph(...)` call that starts it.
fn base<'t>(call: Node<'t>, src: &str) -> Node<'t> {
    let mut n = call;
    while n.kind() == "call"
        && !starts(n, src)
        && let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "attribute")
        && let Some(o) = f.child_by_field_name("object")
    {
        n = o;
    }
    n
}

/// The whole chain a `StateGraph(...)` call starts, and the assignment it is the value of.
fn assigned(made: Node) -> Option<Node> {
    let mut top = made;
    while let Some(p) = top.parent() {
        let chained = p.kind() == "attribute" && p.child_by_field_name("object").is_some_and(|o| o.id() == top.id())
            || p.kind() == "call" && p.child_by_field_name("function").is_some_and(|f| f.id() == top.id())
            || p.kind() == "parenthesized_expression";
        if !chained {
            break;
        }
        top = p;
    }
    top.parent().filter(|p| p.kind() == "assignment" && p.child_by_field_name("right").is_some_and(|r| r.id() == top.id()))
}

/// One edge as read: from, to, the event that takes it, and where.
struct Edge<'t> {
    from: String,
    to: String,
    event: Option<String>,
    trigger: String,
    at: Node<'t>,
    code: String,
}

/// The machine one `StateGraph(...)` call becomes.
fn machine(file: &SourceFile, made: Node, shared: &HashMap<String, String>) -> Option<Domain> {
    let src = file.text.as_str();
    let root = file.tree_root();
    let scope = enclosing(made, "function_definition");
    let names = Names { src, own: constants(root, scope, src), shared };
    let assignment = assigned(made);
    let target = |a: Node| a.child_by_field_name("left").filter(|l| matches!(l.kind(), "identifier" | "attribute")).map(|l| text(l, src).to_string());
    let var = assignment.and_then(target);
    // The name may be given to another graph later in the same function.
    let mut until = usize::MAX;
    if let (Some(a), Some(var)) = (assignment, &var) {
        walk(root, &mut |n| {
            if n.kind() == "assignment"
                && n.start_byte() > a.start_byte()
                && same(enclosing(n, "function_definition"), scope)
                && target(n).as_ref() == Some(var)
                // `graph = add_tools(graph)` is still this graph.
                && n.child_by_field_name("right").is_some_and(|r| starts(base(r, src), src))
            {
                until = until.min(n.start_byte());
            }
        });
    }
    let mut calls = Vec::new();
    walk(scope.unwrap_or(root), &mut |n| {
        let Some(f) = (n.kind() == "call").then(|| n.child_by_field_name("function")).flatten().filter(|f| f.kind() == "attribute") else { return };
        let on = base(n, src);
        let named = || {
            assignment.is_some_and(|a| on.start_byte() > a.start_byte() && on.start_byte() < until)
                && var.as_deref() == Some(text(on, src))
                && same(enclosing(n, "function_definition"), scope)
        };
        if on.id() == made.id() || named() {
            calls.push((n, f));
        }
    });
    // Chained calls start at the same place; the order is where each method is named.
    calls.sort_by_key(|(_, f)| f.end_byte());

    let mut states: Vec<String> = Vec::new();
    let mut funcs: Vec<(String, Node)> = Vec::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut compiled = None;
    for (call, f) in calls {
        let Some(attr) = f.child_by_field_name("attribute") else { continue };
        let method = text(attr, src);
        let edge = |from: &str, to: &str, event: Option<String>, trigger: &str| Edge {
            from: from.to_string(),
            to: to.to_string(),
            event,
            trigger: trigger.to_string(),
            at: attr,
            code: one_line(&src[attr.start_byte()..call.end_byte()], 100),
        };
        let of = |i: usize, key: &str| arg(call, i, key, src).map(|v| names.of(v)).unwrap_or_default();
        match method {
            "add_node" => {
                let Some(first) = arg(call, 0, "node", src) else { continue };
                let action = arg(call, 1, "action", src);
                // `add_node(fn)` is named after its function.
                let own = function(root, scope, first, src).is_some() && action.is_none();
                let (name, func) = match string(first, src).or_else(|| names.constant(first).filter(|_| !own)) {
                    Some(name) => (name, action),
                    None => (last(text(first, src)).to_string(), action.or(Some(first))),
                };
                if !states.contains(&name) {
                    states.push(name.clone());
                }
                if let Some(func) = func.filter(|v| matches!(v.kind(), "identifier" | "attribute")) {
                    funcs.push((name.clone(), func));
                }
                for to in keyword(call, "destinations", src).map(|d| names.of(d)).unwrap_or_default() {
                    edges.push(edge(&name, &to, None, "goto"));
                }
            }
            "add_edge" => {
                let to = of(1, "end_key");
                for from in of(0, "start_key") {
                    edges.extend(to.iter().map(|t| edge(&from, t, None, "next")));
                }
            }
            "add_sequence" => {
                let steps: Vec<String> = arg(call, 0, "nodes", src)
                    .map(named_children)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|s| match s.kind() {
                        "tuple" => s.named_child(0).and_then(|n| string(n, src).or_else(|| names.constant(n))),
                        _ => Some(last(text(s, src)).to_string()),
                    })
                    .collect();
                for s in &steps {
                    if !states.contains(s) {
                        states.push(s.clone());
                    }
                }
                edges.extend(steps.windows(2).map(|w| edge(&w[0], &w[1], None, "next")));
            }
            "add_conditional_edges" => {
                let Some(from) = of(0, "source").into_iter().next() else { continue };
                let router = arg(call, 1, "path", src).filter(|r| matches!(r.kind(), "identifier" | "attribute"));
                let trigger = router.map(|r| last(text(r, src)).to_string()).unwrap_or_else(|| "route".into());
                match arg(call, 2, "path_map", src) {
                    Some(map) if map.kind() == "dictionary" => {
                        for pair in named_children(map).into_iter().filter(|p| p.kind() == "pair") {
                            let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value")) else { continue };
                            let event = string(k, src).unwrap_or_else(|| text(k, src).to_string());
                            edges.extend(names.of(v).iter().map(|to| edge(&from, to, Some(event.clone()), &trigger)));
                        }
                    }
                    Some(list) => edges.extend(names.of(list).iter().map(|to| edge(&from, to, None, &trigger))),
                    None => {
                        let targets = match router.and_then(|r| function(root, scope, r, src)) {
                            Some(func) => names.returned(func),
                            None if trigger == "tools_condition" => vec!["tools".to_string(), END.to_string()],
                            None => Vec::new(),
                        };
                        edges.extend(targets.iter().map(|to| edge(&from, to, None, &trigger)));
                    }
                }
            }
            "set_entry_point" => edges.extend(of(0, "key").iter().map(|n| edge(START, n, None, "start"))),
            "set_finish_point" => edges.extend(of(0, "key").iter().map(|n| edge(n, END, None, "finish"))),
            "compile" => {
                compiled = call
                    .parent()
                    .filter(|p| p.kind() == "assignment")
                    .and_then(|a| a.child_by_field_name("left"))
                    .filter(|l| l.kind() == "identifier")
                    .map(|l| text(l, src).to_string());
            }
            _ => {}
        }
    }
    // `Command(goto="b")` in a node's function.
    for (state, func) in &funcs {
        let Some(def) = function(root, scope, *func, src) else { continue };
        walk(def, &mut |n| {
            if n.kind() == "call"
                && n.child_by_field_name("function").is_some_and(|f| last(text(f, src)) == "Command")
                && let Some(goto) = keyword(n, "goto", src)
            {
                for to in names.of(goto) {
                    edges.push(Edge { from: state.clone(), to, event: None, trigger: "goto".into(), at: n, code: one_line(text(n, src), 100) });
                }
            }
        });
    }
    if states.is_empty() {
        return None;
    }
    let mut values = states;
    if edges.iter().any(|e| e.to == END) {
        values.push(END.to_string());
    }
    // `support.graph` at module level, `support.build.graph` in `build`.
    let stem = file.rel.rsplit('/').next().unwrap_or(&file.rel).trim_end_matches(".py");
    let var = compiled.or_else(|| var.map(|v| last(&v).to_string()));
    let within = scope.and_then(|s| s.child_by_field_name("name")).map(|n| text(n, src).to_string());
    let class = scope.and_then(|s| crate::syntax::owner_type(s, src));
    let path = |parts: [Option<&str>; 3]| parts.into_iter().flatten().collect::<Vec<_>>().join(".");
    let fallback = if within.is_none() && var.is_none() { Some("graph") } else { var.as_deref() };
    let name = path([Some(stem), within.as_deref(), fallback]);
    let mut d = new_domain(&name, Realm::Lang("python"), values.clone(), loc(file, assignment.unwrap_or(made)));
    d.id = format!("langgraph:{}:{}", file.rel, path([class.as_deref(), within.as_deref(), fallback]));
    d.explicit = true;
    for e in edges {
        if !values.contains(&e.to) || (e.from != START && !values.contains(&e.from)) {
            continue;
        }
        let start = e.from == START;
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
            code: e.code,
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
        assert_eq!(d.name, "support.build.graph");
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

    /// Each machine as `name: from>to ...`, `^` for the start.
    fn read(files: &[SourceFile]) -> Vec<String> {
        machines(files)
            .iter()
            .map(|d| {
                let edges: Vec<String> =
                    d.transitions.iter().map(|t| format!("{}>{}", t.from.first().map(String::as_str).unwrap_or("^"), t.to[0])).collect();
                format!("{}: {}", d.id.rsplit(':').next().unwrap(), edges.join(" "))
            })
            .collect()
    }

    #[test]
    fn builders_of_one_name_stay_apart() {
        let src = r#"
builder = StateGraph(S)
builder.add_node("top", top)
builder.add_edge(START, "top")

def build_a():
    builder = StateGraph(S)
    builder.add_node("plan", plan)
    def route(s): return "plan"
    builder.add_edge(START, "plan")
    builder.add_conditional_edges("plan", route)
    return builder.compile()

def build_b(fast):
    builder = StateGraph(S)
    builder.add_node("write", write)
    builder.add_node("plan", plan)
    def route(s): return "write"
    builder.add_edge(START, "plan")
    builder.add_conditional_edges("plan", route)
    builder = StateGraph(S)
    builder.add_node("other", other)
    return builder.compile()
"#;
        assert_eq!(
            read(&[file(src)]),
            ["builder: ^>top", "build_a.builder: ^>plan plan>plan", "build_b.builder: ^>plan plan>write", "build_b.builder#2: "]
        );
    }

    #[test]
    fn chained_calls_and_constant_names() {
        let src = r#"
from .names import WRITE
AGENT = "agent"

class Node(str, Enum):
    TOOLS = "tools"

def chained():
    return StateGraph(S).add_node("a", a).add_node("b", b).add_edge(START, "a").add_edge("a", "b").compile()

def named():
    builder = StateGraph(S)
    builder.add_node(AGENT, call).add_node(Node.TOOLS, run)
    builder.add_node(WRITE, write)
    builder.add_edge(START, AGENT).add_edge(AGENT, Node.TOOLS)
    builder.add_edge(Node.TOOLS.value, WRITE)
    return builder.compile()
"#;
        let names = SourceFile::parse("agents/names.py", "WRITE = \"write\"\n".to_string());
        assert_eq!(read(&[file(src), names]), ["chained: ^>a a>b", "named.builder: ^>agent agent>tools tools>write"]);
    }

    #[test]
    fn node_functions_keep_their_names_and_helpers_the_graph() {
        let src = r#"
import langgraph.graph as lg
from .config import settings

def model(s): ...
def agent(s): ...

def build():
    graph = lg.StateGraph(S)
    graph.add_node(model).add_node(agent)
    graph = add_tools(graph)
    graph.add_node(retrieve)
    graph.add_edge(START, "agent")
    graph.add_edge("agent", "model")
    graph.add_edge("model", "retrieve")
    return graph.compile()
"#;
        let config = SourceFile::parse("agents/config.py", "model = \"gpt\"\nagent = \"bot\"\nretrieve = \"all\"\n".to_string());
        assert_eq!(read(&[file(src), config]), ["build.graph: ^>agent agent>model model>retrieve"]);
    }
}
