//! Turning the analysis model into the public graph.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{
    Confidence, Edge, EdgeKind, Graph, MachineKind, Node, NodeKind, Provenance, SCHEMA_VERSION, Source, State, StateMachine, Transition, Workspace,
    WriteKind,
};
use serde_json::json;

use crate::model::{Domain, Realm};

fn provenance(source: Source, rule: Option<String>, confidence: Confidence) -> Provenance {
    Provenance { source, rule, confidence, reason: None }
}

/// Lifecycles first, then by name hint, number of updates and id.
pub(crate) fn sort_domains(domains: &mut [Domain]) {
    domains.sort_by(|a, b| {
        b.is_lifecycle()
            .cmp(&a.is_lifecycle())
            .then(b.name_hint().cmp(&a.name_hint()))
            .then(b.update_count().cmp(&a.update_count()))
            .then(a.id.cmp(&b.id))
    });
}

pub(crate) fn graph(root: String, files: usize, recognizers: Vec<String>, domains: &[Domain]) -> Graph {
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    let mut edges: BTreeMap<String, Edge> = BTreeMap::new();
    let mut machines = Vec::new();

    for d in domains {
        let source = if d.explicit { Source::Recognizer } else { Source::Syntax };
        let domain_id = format!("domain:{}", d.id);
        let mut attrs = BTreeMap::new();
        attrs.insert("values".into(), json!(d.values));
        attrs.insert(
            "realm".into(),
            json!(match (d.explicit, d.realm) {
                (true, _) => "xstate",
                (_, Realm::Convex) => "convex",
                (_, Realm::Prisma) => "prisma",
                (_, Realm::Typescript) => "typescript",
                (_, Realm::Lang(id)) => id,
            }),
        );
        nodes.insert(
            domain_id.clone(),
            Node {
                id: domain_id.clone(),
                kind: NodeKind::StateDomain,
                name: d.name.clone(),
                locations: vec![d.location.clone()],
                attrs,
                provenance: provenance(source, None, Confidence::High),
            },
        );

        let mut holder_ids = Vec::new();
        for h in &d.holders {
            let holder_id = format!("holder:{}.{}", h.owner, h.field);
            holder_ids.push(holder_id.clone());
            nodes
                .entry(holder_id.clone())
                .and_modify(|n| {
                    if !n.locations.contains(&h.location) {
                        n.locations.push(h.location.clone());
                    }
                })
                .or_insert_with(|| Node {
                    id: holder_id.clone(),
                    kind: NodeKind::StateHolder,
                    name: format!("{}.{}", h.owner, h.field),
                    locations: vec![h.location.clone()],
                    attrs: BTreeMap::new(),
                    provenance: provenance(Source::Syntax, None, Confidence::High),
                });
            let (owner_id, owner_kind) = match d.realm {
                Realm::Convex | Realm::Prisma | Realm::Lang("sql") => (format!("table:{}", h.owner), NodeKind::Datastore),
                Realm::Typescript | Realm::Lang(_) => (format!("type:{}", h.owner), NodeKind::Type),
            };
            nodes.entry(owner_id.clone()).or_insert_with(|| Node {
                id: owner_id.clone(),
                kind: owner_kind,
                name: h.owner.clone(),
                locations: d.shapes.iter().filter(|s| s.owner == h.owner).map(|s| s.location.clone()).collect(),
                attrs: BTreeMap::new(),
                provenance: provenance(Source::Syntax, None, Confidence::High),
            });
            for (kind, from, to) in [(EdgeKind::Contains, &owner_id, &holder_id), (EdgeKind::TypeOf, &holder_id, &domain_id)] {
                let id = format!("{}:{from}->{to}", edge_name(kind));
                edges.entry(id.clone()).or_insert_with(|| Edge {
                    id,
                    kind,
                    from: from.clone(),
                    to: to.clone(),
                    locations: vec![h.location.clone()],
                    attrs: BTreeMap::new(),
                    provenance: provenance(Source::Syntax, None, Confidence::High),
                });
            }
        }

        let machine_id = format!("machine:{}", d.id);
        let mut transitions = Vec::new();
        for (i, t) in d.transitions.iter().enumerate() {
            let source = if t.rule.is_some() { Source::Recognizer } else { Source::Syntax };
            transitions.push(Transition {
                id: format!("{machine_id}#{i}"),
                from: t.from.clone(),
                to: t.to.clone(),
                initial: t.initial,
                kind: t.kind,
                from_source: t.from_source,
                trigger: t.trigger.clone(),
                function: if d.explicit { String::new() } else { crate::lang::fn_id(&t.write.file, t.owner.as_deref(), &t.trigger) },
                guards: t
                    .guards
                    .iter()
                    .map(|g| marco_graph::Guard {
                        caller: g.caller.clone(),
                        text: g.text.clone(),
                        about_state: g.about_state,
                        location: g.location.clone(),
                    })
                    .collect(),
                excludes_self_loop: t.excludes_self_loop,
                event: t.event.clone(),
                write: t.write.clone(),
                code: t.code.clone(),
                provenance: Provenance { reason: t.reason.clone(), ..provenance(source, t.rule.clone(), t.confidence) },
            });
            // The code that writes the state, as a function node with a writes edge.
            if !d.explicit {
                let fn_id = crate::lang::fn_id(&t.write.file, t.owner.as_deref(), &t.trigger);
                nodes.entry(fn_id.clone()).or_insert_with(|| Node {
                    id: fn_id.clone(),
                    kind: NodeKind::Function,
                    name: t.owner.as_ref().map_or_else(|| t.trigger.clone(), |o| format!("{o}.{}", t.trigger)),
                    locations: vec![t.write.clone()],
                    attrs: BTreeMap::new(),
                    provenance: provenance(Source::Syntax, None, Confidence::High),
                });
                let id = format!("writes:{fn_id}->{domain_id}");
                let edge = edges.entry(id.clone()).or_insert_with(|| Edge {
                    id,
                    kind: EdgeKind::Writes,
                    from: fn_id.clone(),
                    to: domain_id.clone(),
                    locations: Vec::new(),
                    attrs: BTreeMap::new(),
                    provenance: provenance(source, t.rule.clone(), t.confidence),
                });
                edge.locations.push(t.write.clone());
            }
        }

        let never: BTreeSet<String> = d.never_written().into_iter().collect();
        let states = d
            .values
            .iter()
            .map(|v| {
                let reached = d.transitions.iter().any(|t| t.to.contains(v));
                let leaves = d.transitions.iter().any(|t| t.kind == WriteKind::Update && !t.initial && t.from.iter().any(|f| f == v || f == "*"));
                State { value: v.clone(), initial: d.initial.contains(v), terminal_candidate: reached && !leaves, never_written: never.contains(v) }
            })
            .collect();
        let (m_confidence, m_reason) = machine_confidence(d.explicit, &transitions);
        machines.push(StateMachine {
            id: machine_id,
            name: d.name.clone(),
            domain: domain_id,
            holders: holder_ids,
            kind: if d.explicit { MachineKind::Explicit } else { MachineKind::Inferred },
            lifecycle: d.is_lifecycle(),
            states,
            transitions,
            shapes: d.shapes.clone(),
            provenance: Provenance {
                reason: Some(m_reason),
                ..provenance(if d.explicit { Source::Recognizer } else { Source::Inference }, None, m_confidence)
            },
        });
    }

    Graph {
        schema_version: SCHEMA_VERSION.into(),
        workspace: Workspace { root, files, recognizers },
        nodes: nodes.into_values().collect(),
        edges: edges.into_values().collect(),
        state_machines: machines,
    }
}

fn edge_name(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Contains => "contains",
        EdgeKind::TypeOf => "typeOf",
        EdgeKind::Writes => "writes",
        _ => "edge",
    }
}

/// A machine is as certain as the writes that make it up: high when most of them
/// are certainly its own, low when none are.
fn machine_confidence(explicit: bool, transitions: &[Transition]) -> (Confidence, String) {
    if explicit {
        return (Confidence::High, "declared as a state machine".into());
    }
    let n = transitions.len();
    let high = transitions.iter().filter(|t| t.provenance.confidence == Confidence::High).count();
    let low = transitions.iter().filter(|t| t.provenance.confidence == Confidence::Low).count();
    let reason = format!("{high} of {n} writes are certainly this machine's");
    let c = if n == 0 {
        Confidence::Medium
    } else if high * 2 >= n {
        Confidence::High
    } else if low == n {
        Confidence::Low
    } else {
        Confidence::Medium
    };
    (c, if n == 0 { "no writes found".into() } else { reason })
}
