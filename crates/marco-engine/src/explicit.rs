//! Machines declared in code (XState): states, events and targets read straight
//! from the configuration object, so nothing is inferred.

use marco_graph::{Confidence, FromSource, WriteKind};
use tree_sitter::Node;

use crate::domains::new_domain;
use crate::model::{Domain, Realm, Transition};
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, property_name, string_value, text, unwrap_expr};

pub(crate) fn explicit_machines(files: &[SourceFile], facts: &Facts) -> Vec<Domain> {
    let mut out = Vec::new();
    for m in &facts.machines {
        let file = &files[m.file];
        let Some(config) = file.tree_root().descendant_for_byte_range(m.config.0, m.config.1) else { continue };
        let config = unwrap_expr(config);
        if config.kind() != "object" {
            continue;
        }
        if let Some(d) = machine(file, config, &m.rule) {
            out.push(d);
        }
    }
    out
}

fn pairs<'t>(obj: Node<'t>, src: &str) -> Vec<(String, Node<'t>)> {
    named_children(obj)
        .into_iter()
        .filter(|p| p.kind() == "pair")
        .filter_map(|p| Some((property_name(p.child_by_field_name("key")?, src), unwrap_expr(p.child_by_field_name("value")?))))
        .collect()
}

fn get<'t>(obj: Node<'t>, key: &str, src: &str) -> Option<Node<'t>> {
    pairs(obj, src).into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

/// The name a machine is known by: its `id`, else the variable it is assigned to.
fn machine_name(file: &SourceFile, config: Node) -> String {
    let src = file.text.as_str();
    if let Some(id) = get(config, "id", src).and_then(|v| string_value(v, src)) {
        return id;
    }
    let mut cur = config.parent();
    while let Some(n) = cur {
        if n.kind() == "variable_declarator"
            && let Some(name) = n.child_by_field_name("name")
        {
            return text(name, src).to_string();
        }
        cur = n.parent();
    }
    let l = loc(file, config);
    format!("machine@{}:{}", l.file, l.line)
}

/// `"next"`, `".child"`, `"#machine.state"` -> the top-level state name.
fn target_state(raw: &str) -> String {
    let raw = raw.trim_start_matches('.').trim_start_matches('^');
    if let Some(rest) = raw.strip_prefix('#') {
        return rest.rsplit('.').next().unwrap_or(rest).to_string();
    }
    raw.split('.').next().unwrap_or(raw).to_string()
}

/// Targets of a transition value: `"b"`, `{ target: "b" }`, or an array of either.
fn targets<'t>(value: Node<'t>, src: &str) -> Vec<(String, Node<'t>)> {
    let value = unwrap_expr(value);
    match value.kind() {
        "string" => string_value(value, src).map(|t| vec![(target_state(&t), value)]).unwrap_or_default(),
        "object" => match get(value, "target", src) {
            Some(t) => targets(t, src),
            None => Vec::new(),
        },
        "array" => named_children(value).into_iter().flat_map(|v| targets(v, src)).collect(),
        _ => Vec::new(),
    }
}

fn machine(file: &SourceFile, config: Node, rule: &str) -> Option<Domain> {
    let src = file.text.as_str();
    let states_obj = get(config, "states", src).filter(|s| s.kind() == "object")?;
    let states = pairs(states_obj, src);
    if states.is_empty() {
        return None;
    }
    let name = machine_name(file, config);
    let values: Vec<String> = states.iter().map(|(k, _)| k.clone()).collect();
    let mut d = new_domain(&name, Realm::Typescript, values.clone(), loc(file, config));
    d.id = format!("xstate:{name}");
    d.explicit = true;
    let transition = |from: Option<&str>, to: String, event: Option<String>, node: Node| Transition {
        from: from.map(|f| vec![f.to_string()]).unwrap_or_default(),
        to: vec![to],
        initial: from.is_none(),
        trigger: event.clone().unwrap_or_else(|| "(start)".into()),
        owner: None,
        kind: if from.is_none() { WriteKind::Create } else { WriteKind::Update },
        from_source: if from.is_none() { FromSource::None } else { FromSource::Explicit },
        guards: Vec::new(),
        excludes_self_loop: false,
        event,
        write: loc(file, node),
        code: one_line(text(node.parent().unwrap_or(node), src), 100),
        confidence: Confidence::High,
        reason: Some("declared in a state machine definition".into()),
        rule: Some(rule.to_string()),
    };
    if let Some(initial) = get(config, "initial", src)
        && let Some(v) = string_value(initial, src)
    {
        d.initial.push(v.clone());
        d.transitions.push(transition(None, v, None, initial));
    }
    for (state, body) in &states {
        if body.kind() != "object" {
            continue;
        }
        let mut edges: Vec<(String, String, Node)> = Vec::new();
        if let Some(on) = get(*body, "on", src).filter(|o| o.kind() == "object") {
            for (event, value) in pairs(on, src) {
                for (to, node) in targets(value, src) {
                    edges.push((event.clone(), to, node));
                }
            }
        }
        // Completion and timers: `onDone`, `invoke: { onDone, onError }`, `after`, `always`.
        for key in ["onDone", "always"] {
            if let Some(v) = get(*body, key, src) {
                for (to, node) in targets(v, src) {
                    edges.push((key.to_string(), to, node));
                }
            }
        }
        if let Some(invoke) = get(*body, "invoke", src).filter(|o| o.kind() == "object") {
            for key in ["onDone", "onError"] {
                if let Some(v) = get(invoke, key, src) {
                    for (to, node) in targets(v, src) {
                        edges.push((key.to_string(), to, node));
                    }
                }
            }
        }
        if let Some(after) = get(*body, "after", src).filter(|o| o.kind() == "object") {
            for (delay, value) in pairs(after, src) {
                for (to, node) in targets(value, src) {
                    edges.push((format!("after {delay}"), to, node));
                }
            }
        }
        for (event, to, node) in edges {
            // Targets that are not top-level states (nested or external) are skipped.
            if values.contains(&to) {
                d.transitions.push(transition(Some(state), to, Some(event), node));
            }
        }
    }
    Some(d)
}
