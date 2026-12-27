//! Text exports of a graph: Mermaid state diagrams and a Markdown report.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, Graph, StateMachine, WriteKind};
use serde_json::Value;

fn mermaid_id(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

fn kind_name(k: WriteKind) -> &'static str {
    match k {
        WriteKind::Create => "create",
        WriteKind::Update => "update",
        WriteKind::Produce => "produce",
    }
}

fn confidence_name(c: Confidence) -> &'static str {
    match c {
        Confidence::High => "high",
        Confidence::Medium => "medium",
        Confidence::Low => "low",
    }
}

/// The short label of a trigger: the entry name (`mutation:setStatus` -> `setStatus`)
/// or the innermost named function. A route (`POST /orders/:id/pay`) is kept
/// whole: its `:` starts a path parameter, not an entry kind.
fn trigger_label(t: &marco_graph::Transition) -> String {
    if let Some(e) = &t.event {
        return e.clone();
    }
    let entry = |p: &&str| p.split_once(':').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
    t.trigger
        .split(" > ")
        .find(entry)
        .map(|p| p.split(':').nth(1).unwrap_or(p))
        .or_else(|| t.trigger.rsplit(" > ").next())
        .unwrap_or(&t.trigger)
        .to_string()
}

/// A transition label Mermaid accepts: a `:` would end it, so path parameters
/// (`/:id`) become `/{id}` and any other `:` a space.
pub(crate) fn mermaid_label(s: &str) -> String {
    let mut out = String::new();
    let mut param = false;
    for (i, c) in s.char_indices() {
        if c == ':' {
            param = s[..i].ends_with('/') && s[i + 1..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
            out.push(if param { '{' } else { ' ' });
            continue;
        }
        if param && !(c.is_alphanumeric() || c == '_') {
            out.push('}');
            param = false;
        }
        out.push(c);
    }
    if param {
        out.push('}');
    }
    out
}

/// A Mermaid `stateDiagram-v2` for one machine. `None` when it has no drawable transitions.
pub fn mermaid(m: &StateMachine) -> Option<String> {
    let mut needs_any = false;
    let mut edges: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    let mut node_id = |v: &str| {
        if v == "*" {
            needs_any = true;
            "ANY".to_string()
        } else {
            mermaid_id(v)
        }
    };
    for t in m.transitions.iter().filter(|t| t.kind != WriteKind::Produce) {
        let label = trigger_label(t);
        let froms: Vec<String> = if t.initial { vec!["[*]".into()] } else { t.from.iter().map(|f| node_id(f)).collect() };
        for f in &froms {
            for to in &t.to {
                edges.entry((f.clone(), node_id(to))).or_default().insert(label.clone());
            }
        }
    }
    if edges.is_empty() {
        return None;
    }
    let mut out = String::from("stateDiagram-v2\n");
    for s in &m.states {
        out.push_str(&format!("    state \"{}\" as {}\n", s.value, mermaid_id(&s.value)));
    }
    if needs_any {
        out.push_str("    state \"any state\" as ANY\n");
    }
    for ((f, g), labels) in edges {
        let labels: Vec<String> = labels.into_iter().collect();
        out.push_str(&format!("    {f} --> {g}: {}\n", mermaid_label(&labels.join(", "))));
    }
    Some(out)
}

/// Every lifecycle (or every machine with `all`) as Mermaid, each diagram
/// preceded by a `%%` comment naming it.
pub fn mermaid_all(g: &Graph, all: bool) -> String {
    let mut out = String::new();
    for m in g.state_machines.iter().filter(|m| all || m.lifecycle) {
        if let Some(d) = mermaid(m) {
            out.push_str(&format!("%% {}\n{d}\n", m.name));
        }
    }
    out
}

pub fn markdown(g: &Graph, all: bool) -> String {
    let mut out = String::new();
    let lifecycles: Vec<&StateMachine> = g.state_machines.iter().filter(|m| m.lifecycle).collect();
    let others: Vec<&StateMachine> = g.state_machines.iter().filter(|m| !m.lifecycle).collect();
    out.push_str(&format!("# State machines in {}\n\n", g.workspace.root));
    out.push_str(&format!(
        "Scanned {} files with recognizers {}. Found {} state sets: {} lifecycles (moved between states after they are first set) and {} value kinds (set when created, or only reclassified).\n\n",
        g.workspace.files,
        if g.workspace.recognizers.is_empty() { "(none)".to_string() } else { g.workspace.recognizers.join(", ") },
        g.state_machines.len(),
        lifecycles.len(),
        others.len()
    ));
    out.push_str("How to read: `*` as a source means the prior state is unknown; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).\n\n");
    let shown: Vec<&StateMachine> = if all { g.state_machines.iter().collect() } else { lifecycles };
    for m in shown {
        machine_section(&mut out, g, m);
    }
    if !all && !others.is_empty() {
        out.push_str("## Value kinds (not drawn; use --all)\n\n");
        let names: Vec<String> =
            others.iter().map(|m| format!("`{}` ({})", m.name, m.states.iter().map(|s| s.value.as_str()).collect::<Vec<_>>().join("/"))).collect();
        out.push_str(&names.join(", "));
        out.push_str("\n\n");
        let unreachable: Vec<String> = others
            .iter()
            .filter_map(|m| {
                let never: Vec<&str> = m.states.iter().filter(|s| s.never_written).map(|s| s.value.as_str()).collect();
                (!m.transitions.is_empty() && !never.is_empty()).then(|| format!("`{}`: {}", m.name, never.join(", ")))
            })
            .collect();
        if !unreachable.is_empty() {
            out.push_str("Values with no write found (unused, or written through a value marco cannot follow yet): ");
            out.push_str(&unreachable.join("; "));
            out.push('\n');
        }
    }
    let calls: Vec<_> = g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests).collect();
    if !calls.is_empty() {
        out.push_str("## Calls across layers\n\n| Caller | Endpoint | Handled by | Location | Confidence |\n|---|---|---|---|---|\n");
        for e in calls {
            let caller = g.node(&e.from).map(|n| n.name.as_str()).unwrap_or(&e.from);
            let route = g.node(&e.to).map(|n| n.name.as_str()).unwrap_or(&e.to);
            let handlers: Vec<&str> = g
                .edges
                .iter()
                .filter(|s| s.kind == marco_graph::EdgeKind::Serves && s.from == e.to)
                .map(|s| g.node(&s.to).map(|n| n.name.as_str()).unwrap_or(&s.to))
                .collect();
            let service = g.node(&e.to).is_some_and(|n| n.kind == marco_graph::NodeKind::Service);
            let handled = if e.attrs.get("via").is_some_and(|v| v == "compose") {
                "(linked in compose, no call found)".to_string()
            } else if service {
                "(any route of the service)".to_string()
            } else if handlers.is_empty() {
                match e.attrs.get("service").and_then(|s| s.as_str()).and_then(|s| g.node(s)) {
                    // Declared there, though its handler was not found.
                    _ if g.edges.iter().any(|c| c.kind == marco_graph::EdgeKind::Contains && c.to == e.to) => "(not found)".to_string(),
                    Some(s) => format!("(no matching endpoint in {})", s.name),
                    None => "(not found)".to_string(),
                }
            } else {
                handlers.join(", ")
            };
            if let Some(l) = e.locations.first() {
                out.push_str(&format!(
                    "| `{}` | `{}` | `{}` | `{}:{}` | {} |\n",
                    caller.replace('|', "\\|"),
                    route.replace('|', "\\|"),
                    handled.replace('|', "\\|"),
                    l.file,
                    l.line,
                    confidence_name(e.provenance.confidence)
                ));
            }
        }
        out.push('\n');
    }
    out
}

fn json_block(v: &Value) -> String {
    format!("```json\n{}\n```\n\n", serde_json::to_string_pretty(v).unwrap_or_default())
}

fn machine_section(out: &mut String, g: &Graph, m: &StateMachine) {
    let domain = g.node(&m.domain);
    let realm = domain.and_then(|d| d.attrs.get("realm")).and_then(|r| r.as_str()).unwrap_or("");
    let kind = match realm {
        "convex" => "Convex validator",
        "prisma" => "Prisma enum",
        "xstate" => "XState machine",
        "sql" => "SQL column",
        "typescript" | "" => "TypeScript union",
        other => crate::lang::by_id(other).map(|l| l.domain_label()).unwrap_or("TypeScript union"),
    };
    out.push_str(&format!("## {} ({kind})\n\n", m.name));
    let values: Vec<&str> = m.states.iter().map(|s| s.value.as_str()).collect();
    if let Some(l) = domain.and_then(|d| d.locations.first()) {
        out.push_str(&format!("States: {}. Declared at `{}:{}`.\n\n", values.join(", "), l.file, l.line));
    }
    let holders: Vec<String> = m
        .holders
        .iter()
        .filter_map(|h| g.node(h))
        .map(|n| match n.locations.first() {
            Some(l) => format!("`{}` ({}:{})", n.name, l.file, l.line),
            None => format!("`{}`", n.name),
        })
        .collect();
    if !holders.is_empty() {
        out.push_str(&format!("Held by: {}\n\n", holders.join(", ")));
    }
    for sh in &m.shapes {
        out.push_str(&format!("Shape of `{}` (`{}:{}`):\n\n", sh.owner, sh.location.file, sh.location.line));
        if sh.examples.len() == 1 && sh.examples.contains_key("*") {
            out.push_str(&json_block(&sh.examples["*"]));
        } else {
            // Each state carries its own fields: one example per state.
            for v in &values {
                if let Some(ex) = sh.examples.get(*v) {
                    out.push_str(&format!("When `{v}`:\n\n{}", json_block(ex)));
                }
            }
        }
        if !sh.optional_fields.is_empty() {
            out.push_str(&format!("Optional fields: {}.\n\n", sh.optional_fields.join(", ")));
        }
        for alt in &sh.alternatives {
            let by = alt.discriminator.as_ref().map(|d| format!(", told apart by `{d}`")).unwrap_or_default();
            out.push_str(&format!("`{}` has {} possible shapes{by}.", alt.path, alt.variants.len()));
            // Print the fields every shape shares once, then only what each shape adds.
            let shared: Vec<(String, Value)> = match alt.variants.first().map(|v| &v.example) {
                Some(Value::Object(first)) => first
                    .iter()
                    .filter(|(k, v)| alt.variants.iter().all(|x| x.example.get(k.as_str()) == Some(*v)))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
                _ => Vec::new(),
            };
            if !shared.is_empty() {
                let obj: serde_json::Map<String, Value> = shared.iter().cloned().collect();
                out.push_str(&format!(" Every shape has `{}`; each adds:", serde_json::to_string(&obj).unwrap_or_default()));
            }
            out.push_str("\n\n");
            for v in &alt.variants {
                let own = match &v.example {
                    Value::Object(o) => {
                        Value::Object(o.iter().filter(|(k, _)| !shared.iter().any(|(s, _)| s == *k)).map(|(k, v)| (k.clone(), v.clone())).collect())
                    }
                    other => other.clone(),
                };
                out.push_str(&format!("- `{}`: `{}`\n", v.label, serde_json::to_string(&own).unwrap_or_default()));
            }
            out.push('\n');
        }
    }
    let never: Vec<&str> = m.states.iter().filter(|s| s.never_written).map(|s| s.value.as_str()).collect();
    if m.transitions.is_empty() {
        out.push_str("No writes found.\n\n");
        return;
    }
    if !never.is_empty() {
        let what = if realm == "xstate" { "No transition reaches" } else { "No write found for" };
        out.push_str(&format!("{what}: {}\n\n", never.join(", ")));
    }
    if let Some(d) = mermaid(m) {
        out.push_str(&format!("```mermaid\n{d}```\n\n"));
    }
    out.push_str("| Kind | From | To | Trigger | State guards | Write | Confidence |\n|---|---|---|---|---|---|---|\n");
    for t in &m.transitions {
        let from = if t.initial {
            "(initial)".to_string()
        } else {
            let f = t.from.join(", ");
            if t.from_source == marco_graph::FromSource::Sequence { format!("{f} (earlier write)") } else { f }
        };
        let mut parts: Vec<String> = t.guards.iter().filter(|g| g.about_state).map(|g| g.text.clone()).collect();
        if t.excludes_self_loop {
            parts.push("no self loop".into());
        }
        let other = t.guards.iter().filter(|g| !g.about_state).count();
        if other > 0 {
            parts.push(format!("+{other} other condition{}", if other == 1 { "" } else { "s" }));
        }
        let trigger = match &t.event {
            Some(e) => format!("on {e}"),
            None => t.trigger.clone(),
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | `{}:{}` | {} |\n",
            kind_name(t.kind),
            from,
            t.to.join(", "),
            trigger.replace('|', "\\|"),
            parts.join("; ").replace('|', "\\|").replace('`', "'"),
            t.write.file,
            t.write.line,
            confidence_name(t.provenance.confidence)
        ));
    }
    out.push('\n');
}
