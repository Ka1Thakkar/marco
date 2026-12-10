//! Internal analysis model; converted to the public graph in `build.rs`.

use std::collections::BTreeSet;

use marco_graph::{Confidence, DataShape, FromSource, Location, WriteKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Realm {
    /// Declared as a Convex validator (database documents).
    Convex,
    /// Declared as a Prisma schema enum (database rows).
    Prisma,
    /// Declared as a TypeScript type.
    Typescript,
    /// Declared in another language; the id names its adapter (`lang.rs`).
    Lang(&'static str),
}

impl Realm {
    /// Declared by a database schema: the values live in stored records.
    pub fn is_database(self) -> bool {
        matches!(self, Realm::Convex | Realm::Prisma)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Holder {
    /// The type or table that has the field.
    pub owner: String,
    pub field: String,
    pub location: Location,
    /// The value a new record gets when a create leaves the field out: a
    /// column default (`@default(DRAFT)`, `@Column({ default: "open" })`).
    pub default: Option<String>,
    /// A variable local to a component (`useState`): only its own setter writes it.
    pub local: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Domain {
    pub id: String,
    pub name: String,
    pub realm: Realm,
    pub values: Vec<String>,
    pub location: Location,
    pub holders: Vec<Holder>,
    pub initial: Vec<String>,
    pub transitions: Vec<Transition>,
    pub shapes: Vec<DataShape>,
    /// Set for machines declared in code (XState).
    pub explicit: bool,
}

/// `*` in `from` means the prior state could not be narrowed; `*` in `to`
/// means the written value is dynamic (any state of the domain).
#[derive(Debug, Clone)]
pub(crate) struct Transition {
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub initial: bool,
    pub trigger: String,
    /// The class or `impl` of the function that writes, from `syntax::owner_type`.
    pub owner: Option<String>,
    pub kind: WriteKind,
    pub from_source: FromSource,
    pub guards: Vec<Guard>,
    pub excludes_self_loop: bool,
    pub event: Option<String>,
    pub write: Location,
    pub code: String,
    pub confidence: Confidence,
    /// Why the write was matched to this machine.
    pub reason: Option<String>,
    /// Recognizer rule that classified the write, if any.
    pub rule: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Guard {
    pub caller: Option<String>,
    pub text: String,
    /// The condition narrows the state field itself.
    pub about_state: bool,
    pub location: Location,
}

impl Domain {
    /// Declared states that no write or declared transition ever reaches (dynamic writes count as all).
    pub fn never_written(&self) -> Vec<String> {
        if self.transitions.iter().any(|t| t.to.iter().any(|v| v == "*")) {
            return Vec::new();
        }
        self.values.iter().filter(|v| !self.transitions.iter().any(|t| t.to.contains(v))).cloned().collect()
    }

    pub fn update_count(&self) -> usize {
        self.transitions.iter().filter(|t| t.kind == WriteKind::Update).count()
    }

    /// A lifecycle is a field that is changed after it is first set. Fields only
    /// ever set at creation (kinds, roles, discriminators) are value kinds.
    ///
    /// Being changed once is not enough: code reclassifies values too (`node.kind = Ui`,
    /// `edge.confidence = Medium`). Unless the set is declared as a machine or named like
    /// a state, its updates must reach two or more values or one guarded by a prior
    /// state, and a set named as a
    /// classification (`NodeKind`, `type`, `role`) stays a value kind.
    pub fn is_lifecycle(&self) -> bool {
        if self.explicit || (self.update_count() > 0 && self.name_hint()) {
            return true;
        }
        let moved: BTreeSet<&str> =
            self.transitions.iter().filter(|t| t.kind == WriteKind::Update).flat_map(|t| t.to.iter().map(String::as_str)).collect();
        // An update guarded by a specific prior state is a step, even when it is the only one.
        let stepped = self.transitions.iter().any(|t| t.kind == WriteKind::Update && !t.from.is_empty() && !t.from.iter().any(|f| f == "*"));
        (moved.len() >= 2 || stepped) && !self.classification()
    }

    /// Named as a classification rather than a state: the set's name or a holder's field
    /// ends in kind, type, category, source, confidence, role, level, priority or severity.
    fn classification(&self) -> bool {
        const WORDS: [&str; 9] = ["kind", "type", "category", "source", "confidence", "role", "level", "priority", "severity"];
        let last = self.name.rsplit('.').next().unwrap_or(&self.name).to_ascii_lowercase();
        std::iter::once(last).chain(self.holders.iter().map(|h| h.field.to_ascii_lowercase())).any(|n| WORDS.iter().any(|w| n.ends_with(w)))
    }

    pub fn name_hint(&self) -> bool {
        self.holders.iter().any(|h| {
            let f = h.field.to_ascii_lowercase();
            ["status", "state", "phase", "stage", "step", "lifecycle"].iter().any(|k| f.contains(k))
        })
    }
}
