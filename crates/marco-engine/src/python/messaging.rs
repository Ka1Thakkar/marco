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
//! A call counts when its receiver was made by the library: a constructor, a
//! `with ... as` name, an annotated parameter, `self.attr` or a global, also
//! imported. A receiver whose origin is not known counts, at medium
//! confidence, only in a file that imports the library and by a telling name
//! (`self.producer.send`). Names are read like HTTP URLs (`http.rs`):
//! literals, constants, settings fields and environment reads, which
//! `topics::resolve` fills from the service's configuration. A function that
//! sends to a topic it takes as a parameter (a `publish(topic, message)`
//! wrapper) is followed one level up, to the code that names the topic; also
//! when the wrapper is handed in as a parameter of its name
//! (`publish("line_allocated", event)`), at low confidence.

use std::collections::{HashMap, HashSet};

use marco_graph::Confidence;
use tree_sitter::Node;

use super::domains::{enclosing, keyword, last};
use super::flow::{Cx, Def, Locals, fn_id, locals};
use super::http::{Scope, positional};
use crate::lang::Flow;
use crate::syntax::{loc, named_children, one_line, text, walk};
use crate::topics::{self, KAFKA, REDIS_CHANNEL, REDIS_STREAM, SQS};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Library {
    Kafka,
    Redis,
    Boto,
}

/// What a file imports from the client libraries: a local name → its library
/// and the name it has there (`from kafka import KafkaConsumer as KC`).
type Imports = HashMap<String, (Library, String)>;

fn library(module: &str) -> Option<Library> {
    match module.split('.').next().unwrap_or("") {
        "kafka" | "confluent_kafka" | "aiokafka" => Some(Library::Kafka),
        "redis" | "aioredis" | "coredis" => Some(Library::Redis),
        "boto3" | "aioboto3" | "aiobotocore" => Some(Library::Boto),
        _ => None,
    }
}

fn imports(root: Node, src: &str) -> Imports {
    let mut out = Imports::default();
    walk(root, &mut |n| {
        let from = match n.kind() {
            "import_statement" => None,
            "import_from_statement" => match n.child_by_field_name("module_name").and_then(|m| library(text(m, src))) {
                Some(lib) => Some(lib),
                None => return,
            },
            _ => return,
        };
        for name in n.children_by_field_name("name", &mut n.walk()) {
            let (dotted, alias) = match name.kind() {
                "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                _ => (Some(name), None),
            };
            let Some(dotted) = dotted.map(|d| text(d, src)) else { continue };
            let Some(lib) = from.or_else(|| library(dotted)) else { continue };
            // `import redis.asyncio` binds `redis`.
            let local = alias.map(|a| text(a, src)).unwrap_or_else(|| dotted.split('.').next().unwrap_or(dotted));
            out.insert(local.to_string(), (lib, last(dotted).to_string()));
        }
    });
    out
}

/// Which way a call moves messages.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    Consume,
    Produce,
}

/// What a call names a channel by: a name, or a parameter of the function it is in.
enum Name {
    Known(String, Confidence),
    Param(String, Confidence),
}

/// One channel a call reads from or writes to.
struct Named {
    broker: &'static str,
    way: Way,
    name: Name,
}

/// A function that sends to a channel its caller names, and the parameter that names it.
struct Sender<'a, 't> {
    def: &'a Def<'t>,
    broker: &'static str,
    param: String,
    confidence: Confidence,
}

/// Where an expression is read: its file, and the function it is in (none at module level).
#[derive(Clone, Copy)]
struct Place<'a, 't> {
    fi: usize,
    def: Option<&'a Def<'t>>,
}

const KAFKA_CONSUMERS: [&str; 2] = ["KafkaConsumer", "AIOKafkaConsumer"];
/// The methods that move messages, to pass over every other call quickly.
const METHODS: [&str; 13] = [
    "send",
    "send_and_wait",
    "produce",
    "subscribe",
    "xadd",
    "xread",
    "xreadgroup",
    "publish",
    "send_message",
    "send_messages",
    "send_message_batch",
    "receive_message",
    "receive_messages",
];

fn framework(broker: &str) -> &'static str {
    match broker {
        REDIS_STREAM | REDIS_CHANNEL => "redis",
        SQS => "boto3",
        _ => "kafka",
    }
}

fn weaker(a: Confidence, b: Confidence) -> Confidence {
    let rank = |c| match c {
        Confidence::High => 2,
        Confidence::Medium => 1,
        Confidence::Low => 0,
    };
    if rank(a) <= rank(b) { a } else { b }
}

/// How sure a name is, or `None` when it says nothing: `{topic}` alone, or
/// for Kafka a text no topic can have. A name with some parts unknown
/// (`orders.{region}`) is a pattern, not a topic, so it is medium.
fn certainty(name: &str, broker: &str) -> Option<Confidence> {
    if name.is_empty() || name.contains("{?}") {
        return None;
    }
    let (mut literal, mut env, mut unknown) = (String::new(), false, false);
    let mut rest = name;
    while let Some(i) = rest.find('{') {
        literal.push_str(&rest[..i]);
        let end = rest[i..].find('}')?;
        if rest[i..].starts_with("{env:") {
            env = true
        } else {
            unknown = true
        }
        rest = &rest[i + end + 1..];
    }
    literal.push_str(rest);
    if !env && !literal.contains(|c: char| c.is_alphanumeric()) {
        return None;
    }
    if broker == KAFKA && literal.contains(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))) {
        return None;
    }
    Some(if unknown { Confidence::Medium } else { Confidence::High })
}

/// An expression without `await`, parentheses, or an f-string around it alone (`f"{topic}"`).
fn bare(mut n: Node) -> Node {
    loop {
        let inner = match n.kind() {
            "await" | "parenthesized_expression" => n.named_child(0),
            "string" => {
                match named_children(n).into_iter().filter(|c| !matches!(c.kind(), "string_start" | "string_end")).collect::<Vec<_>>().as_slice() {
                    [one] if one.kind() == "interpolation" => one.child_by_field_name("expression"),
                    _ => None,
                }
            }
            _ => None,
        };
        match inner {
            Some(i) => n = i,
            None => return n,
        }
    }
}

impl<'t> Cx<'_, 't> {
    /// Message consumers become channel endpoints they serve; producers request them.
    pub(super) fn messaging(&self, flow: &mut Flow) {
        let imports: Vec<Imports> = self.ix.files.iter().map(|f| imports(f.tree_root(), &f.text)).collect();
        if imports.iter().all(HashMap::is_empty) {
            return;
        }
        let mut sends: Vec<(&Def<'t>, Node<'t>, &'static str, String, Confidence)> = Vec::new();
        let mut senders: Vec<Sender> = Vec::new();
        for def in &self.defs.all {
            let file = &self.ix.files[def.fi];
            for call in self.calls_in(def, |name| METHODS.contains(&name) || imports[def.fi].contains_key(name) || KAFKA_CONSUMERS.contains(&name)) {
                for named in self.named(&imports, def, call) {
                    match (named.way, named.name) {
                        (Way::Consume, Name::Known(name, confidence)) => {
                            let handler = self.handler(def);
                            let id = fn_id(&self.ix.files[handler.fi], handler);
                            flow.function(&id, &self.display(handler), loc(&self.ix.files[handler.fi], handler.node));
                            let (key, label) = topics::channel(named.broker, &name);
                            let attrs = topics::attrs(named.broker, &name, framework(named.broker));
                            let endpoint = flow.endpoint("topic", &key, label, loc(file, call), attrs, &id);
                            if let Some(e) = flow.edges.get_mut(&format!("serves:{endpoint}->{id}")) {
                                e.provenance.confidence = weaker(e.provenance.confidence, confidence);
                            }
                        }
                        (Way::Produce, Name::Known(name, confidence)) => sends.push((def, call, named.broker, name, confidence)),
                        (Way::Produce, Name::Param(param, confidence)) => senders.push(Sender { def, broker: named.broker, param, confidence }),
                        (Way::Consume, Name::Param(..)) => {}
                    }
                }
            }
        }
        // Producers after consumers, so a channel keeps its consumer's location.
        for (def, call, broker, name, confidence) in sends {
            let reason = format!("sends to the {} {name}", what(broker));
            self.send(flow, def, call, broker, &name, (confidence, &reason));
        }
        if !senders.is_empty() {
            self.wrapped(&senders, flow);
        }
    }

    /// One `requests` edge from the function a call is in to a channel.
    fn send(&self, flow: &mut Flow, def: &Def<'t>, call: Node<'t>, broker: &'static str, name: &str, why: (Confidence, &str)) {
        let file = &self.ix.files[def.fi];
        let (key, label) = topics::channel(broker, name);
        let id = flow.endpoint("topic", &key, label, loc(file, call), topics::attrs(broker, name, framework(broker)), "");
        let from = fn_id(file, def);
        flow.function(&from, &self.display(def), loc(file, def.node));
        flow.request(&from, &id, loc(file, call), framework(broker), one_line(text(call, &file.text), 100), why);
    }

    /// The calls a function makes itself (not in nested functions) to something `wanted` by name.
    fn calls_in(&self, def: &Def<'t>, wanted: impl Fn(&str) -> bool) -> Vec<Node<'t>> {
        let src = self.src(def.fi);
        let mut out = Vec::new();
        walk(def.node, &mut |n| {
            if n.kind() == "call"
                && n.child_by_field_name("function").is_some_and(|f| match f.kind() {
                    "identifier" => wanted(text(f, src)),
                    "attribute" => f.child_by_field_name("attribute").is_some_and(|a| wanted(text(a, src))),
                    _ => false,
                })
                && enclosing(n, "function_definition").is_some_and(|f| f.id() == def.node.id())
            {
                out.push(n);
            }
        });
        out
    }

    /// The channels a call reads from or writes to.
    fn named(&self, imports: &[Imports], def: &Def<'t>, call: Node<'t>) -> Vec<Named> {
        let src = self.src(def.fi);
        let place = Place { fi: def.fi, def: Some(def) };
        let Some(f) = call.child_by_field_name("function") else { return Vec::new() };
        let args = |splats: bool| -> Vec<Node<'t>> {
            let skip = |x: &Node| matches!(x.kind(), "keyword_argument" | "comment" | "list_splat") || (x.kind() == "dictionary_splat" && !splats);
            call.child_by_field_name("arguments").map(|a| named_children(a).into_iter().filter(|x| !skip(x)).collect()).unwrap_or_default()
        };
        // Every name in a list, a tuple or a dict's keys (also `**{...}`), or the value itself.
        fn many(n: Node) -> Vec<Node> {
            match n.kind() {
                "list" | "tuple" | "set" => named_children(n),
                "dictionary_splat" => named_children(n).into_iter().filter(|c| c.kind() == "dictionary").flat_map(many).collect(),
                "dictionary" => named_children(n).into_iter().filter(|p| p.kind() == "pair").filter_map(|p| p.child_by_field_name("key")).collect(),
                _ => vec![n],
            }
        }
        let mut out = Vec::new();
        let mut add = |broker, way, sure: Confidence, n: Node<'t>| {
            if let Some(name) = self.name(place, n, broker) {
                let name = match name {
                    Name::Known(v, c) => Name::Known(v, weaker(c, sure)),
                    Name::Param(p, c) => Name::Param(p, weaker(c, sure)),
                };
                out.push(Named { broker, way, name });
            }
        };
        // `KafkaConsumer("orders")`, `kafka.KafkaConsumer("orders")`
        let made = match f.kind() {
            "identifier" => imports[def.fi].get(text(f, src)).map(|(l, n)| (*l, n.as_str())),
            _ => f
                .child_by_field_name("object")
                .filter(|o| o.kind() == "identifier")
                .and_then(|o| imports[def.fi].get(text(o, src)))
                .map(|(l, _)| (*l, last(text(f, src)))),
        };
        if made.is_some_and(|(l, n)| l == Library::Kafka && KAFKA_CONSUMERS.contains(&n)) {
            args(false).into_iter().flat_map(many).for_each(|a| add(KAFKA, Way::Consume, Confidence::High, a));
            return out;
        }
        let (Some(receiver), Some(method)) = (f.child_by_field_name("object"), f.child_by_field_name("attribute")) else { return out };
        let method = text(method, src);
        let Some((lib, sure)) = self.library_of(imports, def, f, receiver, method) else { return out };
        match (lib, method) {
            (Library::Kafka, "send" | "send_and_wait" | "produce") => {
                positional(call, 0).or_else(|| keyword(call, "topic", src)).into_iter().for_each(|t| add(KAFKA, Way::Produce, sure, t));
            }
            (Library::Kafka, "subscribe") => {
                let topics = positional(call, 0).or_else(|| keyword(call, "topics", src));
                topics.into_iter().flat_map(many).for_each(|a| add(KAFKA, Way::Consume, sure, a));
            }
            (Library::Redis, "xadd") => {
                positional(call, 0).or_else(|| keyword(call, "name", src)).into_iter().for_each(|s| add(REDIS_STREAM, Way::Produce, sure, s));
            }
            (Library::Redis, "xread" | "xreadgroup") => {
                let at = if method == "xread" { 0 } else { 2 };
                let streams = positional(call, at).or_else(|| keyword(call, "streams", src));
                streams.into_iter().filter(|s| s.kind() == "dictionary").flat_map(many).for_each(|a| add(REDIS_STREAM, Way::Consume, sure, a));
            }
            (Library::Redis, "publish") => {
                positional(call, 0).or_else(|| keyword(call, "channel", src)).into_iter().for_each(|c| add(REDIS_CHANNEL, Way::Produce, sure, c));
            }
            (Library::Redis, "subscribe") => {
                args(true).into_iter().flat_map(many).for_each(|a| add(REDIS_CHANNEL, Way::Consume, sure, a));
            }
            (Library::Boto, _) => {
                let way = if method.starts_with("receive_") { Way::Consume } else { Way::Produce };
                match keyword(call, "QueueUrl", src) {
                    Some(q) => add(SQS, way, sure, q),
                    // A `Queue` resource knows its own queue.
                    None => out.extend(self.queue_resource(place, receiver, 0).map(|name| Named { broker: SQS, way, name })),
                }
            }
            _ => {}
        }
        out
    }

    /// The library whose client a method is called on, and how sure that is.
    fn library_of(&self, imports: &[Imports], def: &Def<'t>, f: Node<'t>, receiver: Node<'t>, method: &str) -> Option<(Library, Confidence)> {
        if let Some(lib) = self.client(imports, Place { fi: def.fi, def: Some(def) }, receiver, 0) {
            return Some((lib, Confidence::High));
        }
        // The project's own method (a `publish` wrapper) is not the library's.
        let src = self.src(def.fi);
        let call = f.parent()?;
        if let Some((d, sure)) = self.callee(def, f, &locals(def.node, src)) {
            // Told by the receiver's name alone, it is not the class the call is
            // in (`self.producer` in `Producer`), nor a method the arguments do not fit.
            let guessed = sure == Confidence::Medium && (d.class == def.class || !fits(d.node, call));
            if !guessed && !std::ptr::eq(d, def) {
                return None;
            }
        }
        // `QueueUrl` says SQS whatever the client is called.
        if method.contains("_message") && keyword(call, "QueueUrl", src).is_some() {
            return Some((Library::Boto, Confidence::High));
        }
        // Where it comes from is not known: the file must use the library, and the name must fit.
        let uses = |lib| imports[def.fi].values().any(|(l, _)| *l == lib);
        let name = last(text(receiver, src)).to_ascii_lowercase();
        let called = |words: &[&str]| words.iter().any(|w| name.contains(w));
        let lib = match method {
            "produce" | "send_and_wait" => Library::Kafka,
            "send" if called(&["producer", "kafka"]) => Library::Kafka,
            "subscribe" if called(&["consumer", "kafka"]) => Library::Kafka,
            "xadd" | "xread" | "xreadgroup" => Library::Redis,
            "publish" | "subscribe" if called(&["redis", "pubsub"]) => Library::Redis,
            _ => return None,
        };
        uses(lib).then_some((lib, Confidence::Medium))
    }

    /// The library that made a value: `producer` where `producer = KafkaProducer()`,
    /// `self.redis` set from a `redis: Redis` parameter, `r.pubsub()` where `r = redis.Redis()`.
    fn client<'a>(&'a self, imports: &[Imports], place: Place<'a, 't>, n: Node<'t>, depth: usize) -> Option<Library> {
        if depth > 6 {
            return None;
        }
        let n = bare(n);
        let src = self.src(place.fi);
        match n.kind() {
            "identifier" => {
                if let Some(p) = place.def.and_then(|d| self.param(d, n)) {
                    let mut found = None;
                    walk(p.child_by_field_name("type")?, &mut |t| {
                        if found.is_none() && t.kind() == "identifier" {
                            found = imports[place.fi].get(text(t, src)).map(|(l, _)| *l);
                        }
                    });
                    return found;
                }
                self.bindings(place, n)
                    .into_iter()
                    .find_map(|(p, v)| self.client(imports, p, v, depth + 1))
                    .or_else(|| imports[place.fi].get(text(n, src)).map(|(l, _)| *l))
            }
            "attribute" => self
                .bindings(place, n)
                .into_iter()
                .find_map(|(p, v)| self.client(imports, p, v, depth + 1))
                .or_else(|| self.client(imports, place, n.child_by_field_name("object")?, depth + 1)),
            "call" => self.client(imports, place, n.child_by_field_name("function")?, depth + 1),
            // `producer or KafkaProducer()`
            "boolean_operator" | "conditional_expression" => named_children(n).into_iter().find_map(|c| self.client(imports, place, c, depth + 1)),
            _ => None,
        }
    }

    /// The function's parameter a name is, unless it is bound again before it is read.
    fn param(&self, def: &Def<'t>, n: Node<'t>) -> Option<Node<'t>> {
        let src = self.src(def.fi);
        let name = text(n, src);
        let p = params(def.node).into_iter().find(|p| param_name(*p, src) == Some(name))?;
        let bound = locals(def.node, src).get(name).is_some_and(|b| b.iter().any(|(at, _, _)| *at <= n.start_byte()));
        (!bound).then_some(p)
    }

    /// The values a name was given: a local's last binding, a `with ... as`
    /// name, a global (also imported, also `module.name`), or every
    /// `self.attr = ...` in the class and its ancestors.
    fn bindings<'a>(&'a self, place: Place<'a, 't>, n: Node<'t>) -> Vec<(Place<'a, 't>, Node<'t>)> {
        let src = self.src(place.fi);
        let global = |f: usize, name: &str| -> Vec<(Place<'a, 't>, Node<'t>)> {
            let set = self.set_globally(f, name);
            self.globals[f].get(name).copied().into_iter().chain(set).map(|v| (Place { fi: f, def: None }, v)).collect()
        };
        match n.kind() {
            "identifier" => {
                let name = text(n, src);
                if let Some(def) = place.def {
                    if let Some((_, v, many)) = locals(def.node, src).get(name).and_then(|b| b.iter().rev().find(|b| b.0 <= n.start_byte())) {
                        return if *many { Vec::new() } else { vec![(place, *v)] };
                    }
                    let mut found = None;
                    walk(def.node, &mut |w| {
                        if w.kind() == "as_pattern"
                            && w.start_byte() < n.start_byte()
                            && w.child_by_field_name("alias").is_some_and(|a| text(a, src) == name)
                        {
                            found = w.named_child(0);
                        }
                    });
                    if let Some(v) = found {
                        return vec![(place, v)];
                    }
                    if self.param(def, n).is_some() {
                        return Vec::new();
                    }
                }
                let own = global(place.fi, name);
                if !own.is_empty() {
                    return own;
                }
                let Some(imp) = self.ix.imports[place.fi].get(name) else { return Vec::new() };
                imp.files.iter().map(|&f| global(f, &imp.name)).find(|v| !v.is_empty()).unwrap_or_default()
            }
            "attribute" => {
                let (Some(object), Some(attr)) = (n.child_by_field_name("object"), n.child_by_field_name("attribute")) else { return Vec::new() };
                let attr = text(attr, src);
                if text(object, src) == "self" {
                    let Some(class) = place.def.and_then(|d| d.class) else { return Vec::new() };
                    let set = |c: &usize| self.self_assignments(*c, attr);
                    return self.ix.lineage(class).iter().flat_map(set).map(|(m, v)| (Place { fi: m.fi, def: Some(m) }, v)).collect();
                }
                let Some(imp) = self.ix.imports[place.fi].get(text(object, src)) else { return Vec::new() };
                imp.modules.iter().map(|&f| global(f, attr)).find(|v| !v.is_empty()).unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    /// What functions that declare `global name` set it to (a client made on first use).
    fn set_globally(&self, fi: usize, name: &str) -> Vec<Node<'t>> {
        let src = self.src(fi);
        let mut out = Vec::new();
        if !src.contains("global ") {
            return out;
        }
        walk(self.ix.files[fi].tree_root(), &mut |n| {
            if n.kind() == "global_statement"
                && named_children(n).into_iter().any(|c| text(c, src) == name)
                && let Some(f) = enclosing(n, "function_definition")
            {
                out.extend(locals(f, src).get(name).into_iter().flatten().filter(|b| !b.2).map(|b| b.1));
            }
        });
        out
    }

    /// The text of a value where it is written.
    fn read(&self, place: Place<'_, 't>, n: Node<'t>) -> String {
        let locals = place.def.map(|d| locals(d.node, self.src(place.fi)));
        let scope = Scope { fi: place.fi, class: place.def.and_then(|d| d.class), locals: locals.as_ref(), at: n.start_byte() };
        self.value(scope, n, 0)
    }

    /// What an expression names a channel by.
    fn name(&self, place: Place<'_, 't>, n: Node<'t>, broker: &'static str) -> Option<Name> {
        let n = bare(n);
        if n.kind() == "identifier" && place.def.is_some_and(|d| self.param(d, n).is_some()) {
            return Some(Name::Param(text(n, self.src(place.fi)).to_string(), Confidence::High));
        }
        let asked = if broker == SQS { self.queue_url(place, n, 0) } else { None };
        let name = asked.unwrap_or_else(|| self.read(place, n));
        certainty(&name, broker).map(|c| Name::Known(name, c))
    }

    /// The queue a URL was asked for by name: `client.get_queue_url(QueueName="jobs")["QueueUrl"]`,
    /// there or through a local, a global or `self.attr`.
    fn queue_url(&self, place: Place<'_, 't>, n: Node<'t>, depth: usize) -> Option<String> {
        if depth > 4 {
            return None;
        }
        let n = bare(n);
        let src = self.src(place.fi);
        match n.kind() {
            "subscript" => self.queue_url(place, n.child_by_field_name("value")?, depth + 1),
            "call" if matches!(last(text(n.child_by_field_name("function")?, src)), "get_queue_url" | "create_queue") => {
                keyword(n, "QueueName", src).map(|q| self.read(place, q))
            }
            "identifier" | "attribute" => self.bindings(place, n).into_iter().find_map(|(p, v)| self.queue_url(p, v, depth + 1)),
            _ => None,
        }
    }

    /// The queue a boto3 `Queue` resource stands for: what `get_queue_by_name(QueueName=...)`
    /// or `Queue(url)` was given.
    fn queue_resource(&self, place: Place<'_, 't>, n: Node<'t>, depth: usize) -> Option<Name> {
        if depth > 4 {
            return None;
        }
        let n = bare(n);
        let src = self.src(place.fi);
        match n.kind() {
            "call" => {
                let given = match last(text(n.child_by_field_name("function")?, src)) {
                    "get_queue_by_name" | "create_queue" => keyword(n, "QueueName", src)?,
                    "Queue" => positional(n, 0).or_else(|| keyword(n, "url", src))?,
                    _ => return None,
                };
                // A parameter is the sender's own only where the resource is made on the spot or in a local.
                self.name(place, given, SQS)
            }
            "identifier" | "attribute" => self.bindings(place, n).into_iter().find_map(|(p, v)| {
                let name = self.queue_resource(p, v, depth + 1)?;
                let own = matches!((p.def, place.def), (Some(a), Some(b)) if std::ptr::eq(a, b));
                (own || matches!(name, Name::Known(..))).then_some(name)
            }),
            _ => None,
        }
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
    fn wrapped(&self, senders: &[Sender<'_, 't>], flow: &mut Flow) {
        let mut by_def: HashMap<*const Def<'t>, Vec<&Sender>> = HashMap::new();
        let mut by_name: HashMap<&str, HashSet<*const Def<'t>>> = HashMap::new();
        for s in senders {
            by_def.entry(std::ptr::from_ref(s.def)).or_default().push(s);
            by_name.entry(&s.def.name).or_default().insert(std::ptr::from_ref(s.def));
        }
        for caller in &self.defs.all {
            let src = self.src(caller.fi);
            let calls = self.calls_in(caller, |name| by_name.contains_key(name));
            if calls.is_empty() {
                continue;
            }
            let locals = locals(caller.node, src);
            for call in calls {
                let Some(f) = call.child_by_field_name("function") else { continue };
                // A sender handed in as a parameter (`publish: Callable = bus.publish`)
                // is told by its name alone: only when one sender has it.
                let injected = || {
                    let mut found = by_name.get(text(f, src)).filter(|d| d.len() == 1 && f.kind() == "identifier")?.iter();
                    self.param(caller, f)?;
                    Some((by_def[found.next()?][0].def, Confidence::Low))
                };
                let Some((target, confidence)) = self.callee(caller, f, &locals).or_else(injected) else { continue };
                let Some(list) = by_def.get(&std::ptr::from_ref(target)) else { continue };
                let tsrc = self.src(target.fi);
                let params = params(target.node);
                // `self` or `cls` is bound already, so it is not an argument at the call.
                let bound = target.class.is_some() && params.first().is_some_and(|p| matches!(param_name(*p, tsrc), Some("self" | "cls")));
                for s in list {
                    let Some(index) = params.iter().position(|p| param_name(*p, tsrc) == Some(s.param.as_str())) else { continue };
                    let here = Place { fi: caller.fi, def: Some(caller) };
                    let given = keyword(call, &s.param, src).or_else(|| positional(call, index.checked_sub(usize::from(bound))?)).map(|a| (here, a));
                    // Left out, it is the parameter's default.
                    let default = || Some((Place { fi: target.fi, def: None }, params[index].child_by_field_name("value")?));
                    let Some((place, arg)) = given.or_else(default) else { continue };
                    let Some(Name::Known(name, sure)) = self.name(place, arg, s.broker) else { continue };
                    let reason = format!("names the {} {name} for {}, which sends to it", what(s.broker), self.display(target));
                    self.send(flow, caller, call, s.broker, &name, (weaker(weaker(confidence, sure), s.confidence), &reason));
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

/// Can a call's positional arguments go to a method's parameters (after `self`)?
fn fits(method: Node, call: Node) -> bool {
    let params = params(method);
    let given = call.child_by_field_name("arguments").map(named_children).unwrap_or_default();
    let given = given.iter().filter(|a| !matches!(a.kind(), "keyword_argument" | "dictionary_splat" | "comment")).count();
    params.iter().any(|p| p.kind() == "list_splat_pattern") || given < params.len()
}

fn params(func: Node) -> Vec<Node> {
    func.child_by_field_name("parameters")
        .map(|p| named_children(p).into_iter().filter(|c| !matches!(c.kind(), "comment" | "keyword_separator" | "positional_separator")).collect())
        .unwrap_or_default()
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
