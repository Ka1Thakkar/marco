//! Python messaging: the topics, streams and queues code reads from and
//! writes to, so a producer in one service links to the consumer in another.
//!
//! - Kafka through kafka-python, confluent-kafka and aiokafka: consumers made
//!   with topics (`KafkaConsumer("orders")`, `AIOKafkaConsumer(...)`) or
//!   subscribed (`consumer.subscribe(["orders"])`), producers that
//!   `send`, `send_and_wait` or `produce`.
//! - Redis streams (`xadd`, `xread`, `xreadgroup`) and pub/sub (`publish`, and
//!   `subscribe` on a `pubsub()`).
//! - SQS through boto3: `send_message`, `send_message_batch` and
//!   `receive_message` with a `QueueUrl`, and the `Queue` resources
//!   `get_queue_by_name` and `Queue(url)` make.
//!
//! A file counts only when it imports the library. Names are read like HTTP
//! URLs (`http.rs`): literals, constants, settings fields and environment
//! reads, which `topics::resolve` fills from the service's configuration. A
//! function that sends to a topic it takes as a parameter (a `publish(topic,
//! message)` wrapper) is followed one level up, to the code that names the
//! topic; also when the wrapper is handed in as a parameter of its name
//! (`publish("line_allocated", event)`), at low confidence.

use std::collections::HashMap;

use marco_graph::Confidence;
use tree_sitter::Node;

use super::domains::{enclosing, keyword, last};
use super::flow::{Cx, Def, Locals, fn_id, locals};
use super::http::{Scope, positional};
use crate::lang::Flow;
use crate::syntax::{loc, named_children, one_line, text, walk};
use crate::topics::{self, KAFKA, REDIS_CHANNEL, REDIS_STREAM, SQS};

/// The brokers a file imports a client library for.
#[derive(Default, Clone, Copy)]
struct Uses {
    kafka: bool,
    redis: bool,
    sqs: bool,
}

impl Uses {
    fn any(self) -> bool {
        self.kafka || self.redis || self.sqs
    }
}

fn uses(root: Node, src: &str) -> Uses {
    let mut u = Uses::default();
    walk(root, &mut |n| {
        let mut modules = Vec::new();
        match n.kind() {
            "import_statement" => {
                for name in n.children_by_field_name("name", &mut n.walk()) {
                    let dotted = if name.kind() == "aliased_import" { name.child_by_field_name("name") } else { Some(name) };
                    modules.extend(dotted.map(|d| text(d, src)));
                }
            }
            "import_from_statement" => modules.extend(n.child_by_field_name("module_name").map(|m| text(m, src))),
            _ => return,
        }
        for m in modules {
            match m.split('.').next().unwrap_or("") {
                "kafka" | "confluent_kafka" | "aiokafka" => u.kafka = true,
                "redis" | "aioredis" | "coredis" => u.redis = true,
                "boto3" | "aioboto3" | "aiobotocore" => u.sqs = true,
                _ => {}
            }
        }
    });
    u
}

/// Which way a call moves messages.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Consume,
    Produce,
}

/// One place a call names: the broker, the name as written (or the
/// parameter it comes from), and the library.
struct Named<'t> {
    broker: &'static str,
    framework: &'static str,
    way: Way,
    name: Option<String>,
    /// The parameter of the enclosing function the name is, when it is one.
    param: Option<Node<'t>>,
}

/// A function that sends to a channel its caller names: which parameter.
struct Sender {
    def: usize,
    broker: &'static str,
    framework: &'static str,
    /// Position among the parameters, `self` included, and the name.
    index: usize,
    name: String,
}

const KAFKA_CONSUMERS: [&str; 2] = ["KafkaConsumer", "AIOKafkaConsumer"];

impl<'t> Cx<'_, 't> {
    /// Message consumers become channel endpoints they serve; producers request them.
    pub(super) fn messaging(&self, flow: &mut Flow) {
        let uses: Vec<Uses> = self.ix.files.iter().map(|f| uses(f.tree_root(), &f.text)).collect();
        if !uses.iter().any(|u| u.any()) {
            return;
        }
        let mut sends: Vec<(usize, Node<'t>, Named<'t>)> = Vec::new();
        let mut senders: Vec<Sender> = Vec::new();
        for (di, def) in self.defs.all.iter().enumerate() {
            let u = uses[def.fi];
            if !u.any() {
                continue;
            }
            let file = &self.ix.files[def.fi];
            let src = file.text.as_str();
            let locals = locals(def.node, src);
            let mut calls = Vec::new();
            walk(def.node, &mut |n| {
                if n.kind() == "call" && enclosing(n, "function_definition").is_some_and(|f| f.id() == def.node.id()) {
                    calls.push(n);
                }
            });
            for call in calls {
                for named in self.named(u, def, call, &locals) {
                    match (named.way, &named.name, named.param) {
                        (Way::Consume, Some(name), _) => {
                            let handler = self.handler(def);
                            let id = fn_id(&self.ix.files[handler.fi], handler);
                            flow.function(&id, &self.display(handler), loc(&self.ix.files[handler.fi], handler.node));
                            let (key, label) = topics::channel(named.broker, name);
                            let attrs = topics::attrs(named.broker, name, named.framework);
                            flow.endpoint("topic", &key, label, loc(file, call), attrs, &id);
                        }
                        (Way::Produce, Some(_), _) => sends.push((di, call, named)),
                        (Way::Produce, None, Some(p)) => {
                            let params = def.node.child_by_field_name("parameters").map(named_children).unwrap_or_default();
                            let name = text(p, src);
                            if let Some(index) = params.iter().position(|q| param_name(*q, src) == Some(name)) {
                                senders.push(Sender { def: di, broker: named.broker, framework: named.framework, index, name: name.to_string() });
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // Producers after consumers, so a channel keeps its consumer's location.
        for (di, call, named) in sends {
            let def = &self.defs.all[di];
            let file = &self.ix.files[def.fi];
            let name = named.name.expect("named");
            let (key, label) = topics::channel(named.broker, &name);
            let id = flow.endpoint("topic", &key, label, loc(file, call), topics::attrs(named.broker, &name, named.framework), "");
            let from = fn_id(file, def);
            flow.function(&from, &self.display(def), loc(file, def.node));
            let reason = format!("sends to the {} {}", what(named.broker), name);
            flow.request(&from, &id, loc(file, call), named.framework, one_line(text(call, &file.text), 100), (Confidence::High, &reason));
        }
        if !senders.is_empty() {
            self.wrapped(&senders, flow);
        }
    }

    /// The channels a call reads from or writes to.
    fn named(&self, u: Uses, def: &Def<'t>, call: Node<'t>, locals: &Locals<'t>) -> Vec<Named<'t>> {
        let src = self.src(def.fi);
        let scope = Scope { fi: def.fi, class: def.class, locals: Some(locals), at: call.start_byte() };
        let Some(f) = call.child_by_field_name("function") else { return Vec::new() };
        let method = match f.kind() {
            "attribute" => f.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or(""),
            "identifier" => text(f, src),
            _ => return Vec::new(),
        };
        // The project's own function (a `publish` wrapper) is not the library's.
        if self.callee(def, f, locals).is_some() {
            return Vec::new();
        }
        let receiver = f.child_by_field_name("object").filter(|_| f.kind() == "attribute");
        let args = || -> Vec<Node<'t>> {
            call.child_by_field_name("arguments")
                .map(|a| {
                    named_children(a)
                        .into_iter()
                        .filter(|x| !matches!(x.kind(), "keyword_argument" | "comment" | "list_splat" | "dictionary_splat"))
                        .collect()
                })
                .unwrap_or_default()
        };
        // A name, or the parameter it is.
        let read = |n: Node<'t>, sqs: bool| -> (Option<String>, Option<Node<'t>>) {
            if n.kind() == "identifier" && self.is_param(def, n, locals) {
                return (None, Some(n));
            }
            let v = if sqs { self.queue(scope, n, 0) } else { self.value(scope, n, 0) };
            (if v.contains("{?}") || v.is_empty() { None } else { Some(v) }, None)
        };
        let one = |broker, framework, way, n: Node<'t>, sqs| {
            let (name, param) = read(n, sqs);
            Named { broker, framework, way, name, param }
        };
        // Every name in a list, a tuple or a dict's keys, or the value itself.
        let many = |n: Node<'t>| -> Vec<Node<'t>> {
            match n.kind() {
                "list" | "tuple" | "set" => named_children(n),
                "dictionary" => named_children(n).into_iter().filter(|p| p.kind() == "pair").filter_map(|p| p.child_by_field_name("key")).collect(),
                _ => vec![n],
            }
        };
        let mut out = Vec::new();
        if u.kafka {
            if KAFKA_CONSUMERS.contains(&last(method)) {
                out.extend(args().into_iter().map(|a| one(KAFKA, "kafka", Way::Consume, a, false)));
            }
            match method {
                "send" | "send_and_wait" | "produce" => {
                    // A message besides the topic, so `websocket.send(text)` is not a topic.
                    let message = positional(call, 1).is_some() || ["value", "key"].iter().any(|k| keyword(call, k, src).is_some());
                    if message && let Some(t) = positional(call, 0).or_else(|| keyword(call, "topic", src)) {
                        out.push(one(KAFKA, "kafka", Way::Produce, t, false));
                    }
                }
                "subscribe" if !(u.redis && receiver.is_some_and(|r| self.pubsub(def, r, locals))) => {
                    if let Some(t) = positional(call, 0).or_else(|| keyword(call, "topics", src)) {
                        out.extend(many(t).into_iter().map(|a| one(KAFKA, "kafka", Way::Consume, a, false)));
                    }
                }
                _ => {}
            }
        }
        if u.redis {
            match method {
                "xadd" if positional(call, 1).is_some() || keyword(call, "fields", src).is_some() => {
                    if let Some(s) = positional(call, 0).or_else(|| keyword(call, "name", src)) {
                        out.push(one(REDIS_STREAM, "redis", Way::Produce, s, false));
                    }
                }
                "xread" | "xreadgroup" => {
                    let at = if method == "xread" { 0 } else { 2 };
                    if let Some(s) = positional(call, at).or_else(|| keyword(call, "streams", src)) {
                        out.extend(many(s).into_iter().map(|a| one(REDIS_STREAM, "redis", Way::Consume, a, false)));
                    }
                }
                "publish" if positional(call, 1).is_some() => {
                    if let Some(c) = positional(call, 0) {
                        out.push(one(REDIS_CHANNEL, "redis", Way::Produce, c, false));
                    }
                }
                "subscribe" if !u.kafka || receiver.is_some_and(|r| self.pubsub(def, r, locals)) => {
                    out.extend(args().into_iter().flat_map(many).map(|a| one(REDIS_CHANNEL, "redis", Way::Consume, a, false)));
                }
                _ => {}
            }
        }
        if u.sqs {
            let way = match method {
                "send_message" | "send_messages" | "send_message_batch" => Some(Way::Produce),
                "receive_message" | "receive_messages" => Some(Way::Consume),
                _ => None,
            };
            if let Some(way) = way {
                if let Some(q) = keyword(call, "QueueUrl", src) {
                    out.push(one(SQS, "boto3", way, q, true));
                } else if let Some(q) = receiver.and_then(|r| self.queue_resource(def, r, locals)) {
                    out.push(one(SQS, "boto3", way, q, true));
                }
            }
        }
        out
    }

    /// Is `n` one of the function's parameters, not bound again before it is read?
    fn is_param(&self, def: &Def<'t>, n: Node<'t>, locals: &Locals<'t>) -> bool {
        let src = self.src(def.fi);
        let name = text(n, src);
        if locals.get(name).is_some_and(|b| b.iter().any(|(at, _, _)| *at <= n.start_byte())) {
            return false;
        }
        def.node.child_by_field_name("parameters").map(named_children).unwrap_or_default().into_iter().any(|p| param_name(p, src) == Some(name))
    }

    /// Is a receiver a Redis `pubsub()` object: a local, `self.attr` or global made by one?
    fn pubsub(&self, def: &Def<'t>, receiver: Node<'t>, locals: &Locals<'t>) -> bool {
        self.made_by(def, receiver, locals).iter().any(|(fi, v)| text(*v, self.src(*fi)).contains("pubsub("))
    }

    /// The values a receiver was made from: its local binding, the
    /// `self.attr = ...` assignments of its class, or a module global.
    fn made_by(&self, def: &Def<'t>, receiver: Node<'t>, locals: &Locals<'t>) -> Vec<(usize, Node<'t>)> {
        let src = self.src(def.fi);
        match receiver.kind() {
            "identifier" => {
                let name = text(receiver, src);
                if let Some((_, v, _)) = locals.get(name).and_then(|b| b.iter().rev().find(|b| b.0 <= receiver.start_byte())) {
                    return vec![(def.fi, *v)];
                }
                // `with ... as name` / `async with ... as name`
                let mut found = Vec::new();
                walk(def.node, &mut |n| {
                    if n.kind() == "as_pattern" && n.child_by_field_name("alias").is_some_and(|a| text(a, src) == name) {
                        found.extend(n.named_child(0).map(|v| (def.fi, v)));
                    }
                });
                found.extend(self.globals[def.fi].get(name).map(|v| (def.fi, *v)));
                found
            }
            "attribute" if receiver.child_by_field_name("object").is_some_and(|o| text(o, src) == "self") => {
                let (Some(class), Some(attr)) = (def.class, receiver.child_by_field_name("attribute")) else { return Vec::new() };
                self.self_assignments(class, text(attr, src)).into_iter().map(|(m, v)| (m.fi, v)).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The queue a boto3 `Queue` resource stands for: what `get_queue_by_name(QueueName=...)`
    /// or `Queue(url)` was given.
    fn queue_resource(&self, def: &Def<'t>, receiver: Node<'t>, locals: &Locals<'t>) -> Option<Node<'t>> {
        self.made_by(def, receiver, locals).into_iter().find_map(|(fi, v)| {
            let fsrc = self.src(fi);
            let v = if v.kind() == "await" { v.named_child(0)? } else { v };
            if v.kind() != "call" {
                return None;
            }
            match last(text(v.child_by_field_name("function")?, fsrc)) {
                "get_queue_by_name" => keyword(v, "QueueName", fsrc),
                "Queue" => positional(v, 0).or_else(|| keyword(v, "url", fsrc)),
                _ => None,
            }
        })
    }

    /// A queue's name or URL: `client.get_queue_url(QueueName="jobs")["QueueUrl"]`
    /// (also through a local) is the name it asks for; anything else is read
    /// like any value.
    fn queue(&self, scope: Scope<'_, 't>, n: Node<'t>, depth: usize) -> String {
        let src = self.src(scope.fi);
        if depth < 4 {
            if n.kind() == "subscript"
                && let Some(v) = n.child_by_field_name("value")
            {
                let v = if v.kind() == "await" { v.named_child(0).unwrap_or(v) } else { v };
                if v.kind() == "call"
                    && v.child_by_field_name("function").is_some_and(|f| last(text(f, src)) == "get_queue_url")
                    && let Some(q) = keyword(v, "QueueName", src)
                {
                    return self.value(scope, q, 0);
                }
            }
            if n.kind() == "identifier"
                && let Some((at, v, false)) = scope.locals.and_then(|l| l.get(text(n, src))).and_then(|b| b.iter().rev().find(|b| b.0 <= scope.at))
            {
                return self.queue(Scope { at: *at, ..scope }, *v, depth + 1);
            }
        }
        self.value(scope, n, 0)
    }

    /// The function that handles a consumer's messages: the one it is made in,
    /// or, for one made in `__init__`, the method of its class that reads it.
    fn handler<'a>(&'a self, def: &'a Def<'t>) -> &'a Def<'t> {
        if def.name != "__init__" {
            return def;
        }
        const READS: [&str; 9] = ["poll(", "getmany(", "getone(", "consume(", "async for", "xreadgroup(", "xread(", "receive_message", "listen("];
        self.defs
            .all
            .iter()
            .filter(|m| m.class.is_some() && m.class == def.class && m.name != "__init__")
            .find(|m| {
                let t = text(m.node, self.src(m.fi));
                READS.iter().any(|r| t.contains(r)) || (t.contains("for ") && t.contains(" in self."))
            })
            .unwrap_or(def)
    }

    /// Calls to a function that sends to the channel a parameter names: the
    /// caller names it, so the caller is the producer.
    fn wrapped(&self, senders: &[Sender], flow: &mut Flow) {
        let by_def: HashMap<usize, Vec<&Sender>> = senders.iter().fold(HashMap::new(), |mut m, s| {
            m.entry(s.def).or_default().push(s);
            m
        });
        for caller in &self.defs.all {
            let fi = caller.fi;
            let file = &self.ix.files[fi];
            let src = file.text.as_str();
            let locals = locals(caller.node, src);
            let mut calls = Vec::new();
            walk(caller.node, &mut |n| {
                if n.kind() == "call" && enclosing(n, "function_definition").is_some_and(|f| f.id() == caller.node.id()) {
                    calls.push(n);
                }
            });
            for call in calls {
                let Some(f) = call.child_by_field_name("function") else { continue };
                // A sender handed in as a parameter (`publish: Callable = bus.publish`)
                // is told by its name alone: only when one sender has it.
                let injected = || {
                    let name = text(f, src);
                    let mut found = senders.iter().map(|s| &self.defs.all[s.def]).filter(|d| d.name == name);
                    let one = found.next()?;
                    (f.kind() == "identifier" && self.is_param(caller, f, &locals) && found.all(|d| std::ptr::eq(d, one)))
                        .then_some((one, Confidence::Low))
                };
                let Some((target, confidence)) = self.callee(caller, f, &locals).or_else(injected) else { continue };
                let Some(ti) = self.defs.all.iter().position(|d| std::ptr::eq(d, target)) else { continue };
                let Some(list) = by_def.get(&ti) else { continue };
                let scope = Scope { fi, class: caller.class, locals: Some(&locals), at: call.start_byte() };
                // A method's `self` is not an argument at the call: it is bound
                // through the receiver, or already when it was handed in.
                let skip = usize::from(target.class.is_some() && (f.kind() == "attribute" || confidence == Confidence::Low));
                for s in list {
                    let Some(arg) = s.index.checked_sub(skip).and_then(|i| positional(call, i)).or_else(|| keyword(call, &s.name, src)) else {
                        continue;
                    };
                    let name = if s.broker == SQS { self.queue(scope, arg, 0) } else { self.value(scope, arg, 0) };
                    if name.contains("{?}") || name.is_empty() {
                        continue;
                    }
                    let (key, label) = topics::channel(s.broker, &name);
                    let id = flow.endpoint("topic", &key, label, loc(file, call), topics::attrs(s.broker, &name, s.framework), "");
                    let from = fn_id(file, caller);
                    flow.function(&from, &self.display(caller), loc(file, caller.node));
                    let reason = format!("names the {} {name} for {}, which sends to it", what(s.broker), self.display(target));
                    flow.request(&from, &id, loc(file, call), s.framework, one_line(text(call, src), 100), (confidence, &reason));
                }
            }
        }
    }

    /// The project function a call runs, and how sure that is.
    fn callee(&self, caller: &Def<'t>, f: Node<'t>, locals: &Locals<'t>) -> Option<(&Def<'t>, Confidence)> {
        let fi = caller.fi;
        let src = self.src(fi);
        match f.kind() {
            "identifier" => self.function(fi, f).map(|d| (d, Confidence::High)),
            "attribute" => {
                let object = f.child_by_field_name("object")?;
                let method = text(f.child_by_field_name("attribute")?, src);
                let scope = Scope { fi, class: caller.class, locals: Some(locals), at: f.start_byte() };
                let class = self.class_of(fi, object, caller.node, locals).or_else(|| self.class_of_value(scope, object, 0));
                if let Some(d) = class.and_then(|c| self.method(c, method)) {
                    return Some((d, Confidence::High));
                }
                if let Some(d) = self.function(fi, f) {
                    return Some((d, Confidence::High));
                }
                self.named_like(fi, object, locals).and_then(|c| self.method(c, method)).map(|d| (d, Confidence::Medium))
            }
            _ => None,
        }
    }
}

fn param_name<'s>(p: Node, src: &'s str) -> Option<&'s str> {
    match p.kind() {
        "identifier" => Some(text(p, src)),
        "typed_parameter" => named_children(p).into_iter().find(|c| c.kind() == "identifier").map(|c| text(c, src)),
        "default_parameter" | "typed_default_parameter" => p.child_by_field_name("name").map(|c| text(c, src)),
        _ => None,
    }
}

fn what(broker: &str) -> &'static str {
    match broker {
        REDIS_STREAM => "Redis stream",
        REDIS_CHANNEL => "Redis channel",
        SQS => "SQS queue",
        _ => "Kafka topic",
    }
}
