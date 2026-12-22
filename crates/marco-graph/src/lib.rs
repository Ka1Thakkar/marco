//! marco's code graph: the language-neutral format the engine writes and every
//! client (the web UI, the CLI, future editor plugins) reads.
//!
//! Every node, edge and transition carries a source location and a
//! [`Provenance`] saying which analysis produced it and how sure it is. The
//! canonical description is the JSON Schema in `schema/graph.schema.json`,
//! generated from these types by `marco schema`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Version of the graph format. Bump the minor version for additive changes.
pub const SCHEMA_VERSION: &str = "0.2";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Graph {
    pub schema_version: String,
    pub workspace: Workspace,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub state_machines: Vec<StateMachine>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Workspace {
    /// The indexed folder, as given on the command line.
    pub root: String,
    /// Number of source files analysed.
    pub files: usize,
    /// Recognizers that ran (framework support that applied to this code).
    pub recognizers: Vec<String>,
}

/// A position in a file; lines and columns are 1-based.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
pub struct Location {
    /// Path relative to the workspace root, with `/` separators.
    pub file: String,
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

/// Which analysis produced a fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Language-level syntax analysis (tree-sitter).
    Syntax,
    /// A framework recognizer rule.
    Recognizer,
    /// A SCIP index (precise cross-references).
    Scip,
    /// A language server.
    Lsp,
    /// Configuration files (compose, Helm, application.yml).
    Config,
    /// State machine inference.
    Inference,
    /// Runtime traces.
    Runtime,
    /// An AI model; never treated as fact.
    Ai,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Provenance {
    pub source: Source,
    /// The recognizer and rule that produced the fact, e.g. `convex/db-patch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    pub confidence: Confidence,
    /// Why the confidence is what it is, in a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum NodeKind {
    Service,
    Module,
    File,
    Function,
    Class,
    /// A type, interface or record shape.
    Type,
    Field,
    /// A field or variable that holds a state: an entity column, a store slice, component state.
    StateHolder,
    /// The closed set of values a state holder can take.
    StateDomain,
    /// An HTTP route, gRPC method or backend function (for example a Convex mutation).
    Endpoint,
    /// A message topic, queue or event name.
    Topic,
    /// A database, table or collection.
    Datastore,
    UiComponent,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Node {
    /// Stable id: kind, then a qualified name.
    pub id: String,
    pub kind: NodeKind,
    pub name: String,
    /// Definition first.
    pub locations: Vec<Location>,
    /// Kind-specific attributes.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Value>,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum EdgeKind {
    Contains,
    Calls,
    Reads,
    Writes,
    /// Topic producer.
    Emits,
    /// Topic consumer.
    Handles,
    /// Code that calls an endpoint in another layer: a client request, a
    /// Convex `api.x.y` reference, an IPC or Tauri `invoke`.
    Requests,
    /// From an endpoint to the function that handles it.
    Serves,
    /// From a UI component to the function one of its events runs
    /// (`onClick={save}`); the event is the `event` attribute.
    Triggers,
    /// Between two state domains that declare the same states in different
    /// layers (a database validator and the TypeScript type the client uses).
    Mirrors,
    /// A holder's type, or a domain used by a holder.
    TypeOf,
    PersistsTo,
    /// From a service to infrastructure it runs on: a config server, service
    /// registry, message broker or monitoring (the target's `infrastructure`).
    Uses,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Edge {
    pub id: String,
    pub kind: EdgeKind,
    pub from: String,
    pub to: String,
    pub locations: Vec<Location>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attrs: BTreeMap<String, Value>,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MachineKind {
    /// Declared in code (an XState machine, a transition table).
    Explicit,
    /// Inferred from the code that writes the state.
    Inferred,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StateMachine {
    pub id: String,
    pub name: String,
    /// The `stateDomain` node.
    pub domain: String,
    /// The `stateHolder` nodes that hold this state.
    pub holders: Vec<String>,
    pub kind: MachineKind,
    /// True when some write changes an existing value. Sets only written when a
    /// record is created are kinds or discriminators, not lifecycles.
    pub lifecycle: bool,
    pub states: Vec<State>,
    pub transitions: Vec<Transition>,
    /// The structure of the values that hold the state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shapes: Vec<DataShape>,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct State {
    pub value: String,
    pub initial: bool,
    /// No outgoing transition was found. A hint, never asserted.
    pub terminal_candidate: bool,
    /// No write of this value was found (unused, or written through a value we can't follow).
    pub never_written: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WriteKind {
    /// A new record or initial value.
    Create,
    /// A change to an existing value.
    Update,
    /// A value built and handed on (returned, passed); not a state change by itself.
    Produce,
}

/// How the prior state ("from") of a transition was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum FromSource {
    /// Every visible caller checks the prior state (up to two calls deep).
    Caller,
    /// A guard on the state dominates the write.
    Guard,
    /// An earlier write in the same flow set the prior state.
    Sequence,
    /// Declared in an explicit machine.
    Explicit,
    /// Could not be narrowed: `from` is `["*"]`.
    Unknown,
    /// The write creates the value: no prior state.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Transition {
    pub id: String,
    /// Prior states; `["*"]` when unknown, empty for initial writes.
    pub from: Vec<String>,
    /// Written states; `["*"]` when the value is dynamic.
    pub to: Vec<String>,
    pub initial: bool,
    pub kind: WriteKind,
    pub from_source: FromSource,
    /// Entry point or function that performs the write, e.g. `mutation:resolveConflict`.
    pub trigger: String,
    /// Graph id of the function node that performs the write. A method's id names its type
    /// (`fn:src/order.rs:Order.place`), so methods of one name in one file stay apart.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub function: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<Guard>,
    /// A guard like `x.status === args.status` rules out writing the same state again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub excludes_self_loop: bool,
    /// For explicit machines: the event that triggers the transition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    pub write: Location,
    /// The writing code, on one line.
    pub code: String,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Guard {
    /// Function containing a caller guard; absent for guards at the write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    /// The condition as written, negated with `not (...)` when the write runs only if it is false.
    pub text: String,
    /// The condition narrows the state itself.
    pub about_state: bool,
    pub location: Location,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DataShape {
    /// The type or table that holds the state.
    pub owner: String,
    pub location: Location,
    /// JSON Schema (2020-12) of the whole value.
    pub schema: Value,
    /// One example per state when each state carries different fields; otherwise one under `*`.
    pub examples: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional_fields: Vec<String>,
    /// Nested fields that can take several shapes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternatives: Vec<Alternatives>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Alternatives {
    /// Dotted path to the field.
    pub path: String,
    /// The field that tells the shapes apart, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discriminator: Option<String>,
    pub variants: Vec<Variant>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Variant {
    pub label: String,
    pub example: Value,
}

/// The JSON Schema of [`Graph`].
pub fn json_schema() -> Value {
    serde_json::to_value(schemars::schema_for!(Graph)).expect("schema serializes")
}

impl Graph {
    pub fn node(&self, id: &str) -> Option<&Node> {
        self.nodes.iter().find(|n| n.id == id)
    }
}

#[cfg(test)]
mod tests {
    /// `schema/graph.schema.json` must match the types. Regenerate with
    /// `cargo run -p marco -- schema -o schema/graph.schema.json`.
    #[test]
    fn schema_file_is_current() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../schema/graph.schema.json");
        let on_disk: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).expect("schema file")).expect("schema JSON");
        assert!(
            on_disk == super::json_schema(),
            "schema/graph.schema.json is out of date: run `cargo run -p marco -- schema -o schema/graph.schema.json`"
        );
    }
}
