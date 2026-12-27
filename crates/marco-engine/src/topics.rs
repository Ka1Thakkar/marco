//! Message channels: Kafka topics, Redis streams and pub/sub channels, and
//! SQS queues, as `endpoint:topic:...` nodes that consumers serve and
//! producers request.
//!
//! Code often names a topic through the environment (`os.getenv("TOPIC")`, a
//! settings field); an adapter then writes `{env:TOPIC}` into the name. Once
//! the services are known, [`resolve`] fills each marker from the settings of
//! the service the code runs in, so a producer in one service and a consumer
//! in another meet on the same node.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, EdgeKind, Graph, NodeKind};
use serde_json::{Value, json};

use crate::services::Services;

/// The broker a channel belongs to, as the `broker` attribute writes it.
pub(crate) const KAFKA: &str = "kafka";
pub(crate) const REDIS_STREAM: &str = "redis-stream";
pub(crate) const REDIS_CHANNEL: &str = "redis-channel";
pub(crate) const SQS: &str = "sqs";

/// The endpoint key and display name of a channel. Kafka topics and SQS
/// queues share the plain namespace Java's listeners use (`@KafkaListener`,
/// `@SqsListener`); Redis names are their own.
pub(crate) fn channel(broker: &str, value: &str) -> (String, String) {
    match broker {
        REDIS_STREAM => (format!("redis-stream:{value}"), format!("stream {value}")),
        REDIS_CHANNEL => (format!("redis-channel:{value}"), format!("channel {value}")),
        SQS => {
            let q = queue_name(value);
            (q.to_string(), format!("queue {q}"))
        }
        _ => (value.to_string(), format!("topic {value}")),
    }
}

/// The attributes of a channel endpoint.
pub(crate) fn attrs(broker: &str, value: &str, framework: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([("topic".into(), json!(value)), ("broker".into(), json!(broker)), ("framework".into(), json!(framework))])
}

/// An SQS queue's name from its URL (`https://sqs.eu-west-1.amazonaws.com/123/orders`)
/// or ARN (`arn:aws:sqs:eu-west-1:123:orders`). A name still waiting for the
/// environment is left alone.
pub(crate) fn queue_name(value: &str) -> &str {
    if value.contains("{env:") {
        value
    } else if value.contains("://") {
        value.trim_end_matches('/').rsplit('/').next().unwrap_or(value)
    } else if value.starts_with("arn:") {
        value.rsplit(':').next().unwrap_or(value)
    } else {
        value
    }
}

/// Fill the `{env:...}` markers in channel names from the services'
/// settings, and move the edges onto the channel they name.
pub(crate) fn resolve(graph: &mut Graph, services: &Services) {
    // id → (broker, name as written, framework)
    let pending: BTreeMap<String, (String, String, Value)> = graph
        .nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Endpoint && n.id.starts_with("endpoint:topic:") && n.id.contains("{env:"))
        .filter_map(|n| {
            let broker = n.attrs.get("broker")?.as_str()?.to_string();
            let topic = n.attrs.get("topic")?.as_str()?.to_string();
            Some((n.id.clone(), (broker, topic, n.attrs.get("framework").cloned().unwrap_or(Value::Null))))
        })
        .collect();
    if pending.is_empty() {
        return;
    }
    let mut existing: BTreeSet<String> = graph.nodes.iter().map(|n| n.id.clone()).collect();
    let mut made = Vec::new();
    for e in graph.edges.iter_mut() {
        let at_from = e.kind == EdgeKind::Serves && pending.contains_key(&e.from);
        let at_to = e.kind == EdgeKind::Requests && pending.contains_key(&e.to);
        if !at_from && !at_to {
            continue;
        }
        let old = if at_from { e.from.clone() } else { e.to.clone() };
        let (broker, written, framework) = &pending[&old];
        let file = e.locations.first().map(|l| l.file.as_str()).unwrap_or("");
        // The most specific value the caller's service gives; for code no
        // service owns, the value its users agree on.
        let Some(own) = services.expand(file, written).into_iter().next() else { continue };
        let shared = if own.via.is_empty() { services.agreed(file, written) } else { None };
        let agreed = shared.is_some();
        let x = shared.unwrap_or(own);
        let (key, name) = channel(broker, &x.url);
        let id = format!("endpoint:topic:{key}");
        if existing.insert(id.clone()) {
            let mut node = graph.nodes.iter().find(|n| n.id == old).cloned().expect("pending node");
            node.id = id.clone();
            node.name = name;
            node.attrs.insert("topic".into(), json!(x.url));
            node.attrs.insert("framework".into(), framework.clone());
            made.push(node);
        }
        let mut reasons = Vec::new();
        if !x.via.is_empty() {
            let settings: Vec<Value> = x
                .via
                .iter()
                .map(|(k, s)| json!({"variable": k, "value": crate::secrets::shown(k, &s.value), "file": s.at.file, "line": s.at.line}))
                .collect();
            reasons.extend(x.via.iter().map(|(k, s)| format!("{k} is {} in {}:{}", crate::secrets::shown(k, &s.value), s.at.file, s.at.line)));
            e.attrs.insert("config".into(), json!(settings));
            if agreed {
                reasons.push("the code is shared, and every service that sets the name agrees on it".to_string());
                if e.provenance.confidence == Confidence::High {
                    e.provenance.confidence = Confidence::Medium;
                }
            }
        } else if x.url.contains('{') {
            reasons.push("the name is read from the environment, and no setting gives it".to_string());
            e.provenance.confidence = Confidence::Low;
        } else {
            reasons.push("the name is the default in code; the deployment may set another".to_string());
            if e.provenance.confidence == Confidence::High {
                e.provenance.confidence = Confidence::Medium;
            }
        }
        e.attrs.insert("resolvedTopic".into(), json!(x.url));
        e.provenance.reason = Some(format!("{}; {}", e.provenance.reason.clone().unwrap_or_default(), reasons.join("; ")));
        if at_from {
            e.id = format!("serves:{id}->{}", e.to);
            e.from = id;
        } else {
            e.to = id;
        }
    }
    graph.nodes.extend(made);
    // The same handler serving one channel twice is one edge.
    let mut seen = BTreeSet::new();
    graph.edges.retain(|e| seen.insert(e.id.clone()));
    let used: BTreeSet<String> = graph.edges.iter().flat_map(|e| [e.from.clone(), e.to.clone()]).collect();
    graph.nodes.retain(|n| !pending.contains_key(&n.id) || used.contains(&n.id));
    graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
    graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_names() {
        assert_eq!(channel(KAFKA, "orders"), ("orders".into(), "topic orders".into()));
        assert_eq!(channel(REDIS_STREAM, "events"), ("redis-stream:events".into(), "stream events".into()));
        assert_eq!(channel(SQS, "https://sqs.eu-west-1.amazonaws.com/123/jobs"), ("jobs".into(), "queue jobs".into()));
        assert_eq!(channel(SQS, "arn:aws:sqs:eu-west-1:123:jobs"), ("jobs".into(), "queue jobs".into()));
        assert_eq!(queue_name("{env:Q=https://x/1/jobs}"), "{env:Q=https://x/1/jobs}");
    }
}
