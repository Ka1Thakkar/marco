//! Tests of the state kept in another function: one that throws
//! (`validate(order)`), one that returns an error value
//! (`order.canPay(user).onLeft { return it.left() }`), one that throws for a
//! condition it is given (`failIf(order.isPaid) { ... }`), and one that answers
//! yes or no.
//!
//! What such a call says of the state is read from the function itself: the
//! states the object may be in at each way out that is not a failure, together.
//! A way out that says nothing of the state leaves all of them open, and so
//! does a call of a function that cannot be told.
use super::*;

/// How many functions deep a guard is followed, and how many choices.
const MAX_GUARDS: usize = 3;
/// The "domain" of a Boolean parameter: its states are false (0) and true (1).
const BOOL: usize = usize::MAX;
/// Calls on a result that succeed only if it does.
const THROUGH: [&str; 7] = ["map", "mapLeft", "flatMap", "onLeft", "onRight", "also", "apply"];

/// How a call of a guard ended.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Outcome {
    /// It returned, whatever it gave.
    Returned,
    /// It did not give an error value (`Left`).
    Succeeded,
    Answered(bool),
}

/// A function (file and node), the state asked about there, and how it ended.
pub(super) type Asked = (usize, usize, Of, Outcome);

impl<'t> Reader<'t> {
    pub(super) fn size(&self, of: &Of) -> usize {
        if of.domain == BOOL { 2 } else { self.domains[of.domain].values.len() }
    }

    /// Is `cond` the Boolean parameter that is asked about?
    pub(super) fn is_flag(&self, of: &Of, cond: Node<'t>) -> bool {
        of.domain == BOOL && self.reads(of, cond, 0)
    }

    /// Which function a call is of. Read when first asked: most projects have no state.
    pub(super) fn resolver(&self) -> &Calls<'t> {
        self.resolver.get_or_init(|| Calls::new(self.code.files))
    }

    /// The states the object may be in once the call `n` has ended this way.
    pub(super) fn passing(&self, of: &Of, n: Node<'t>, outcome: Outcome, depth: usize) -> Option<States> {
        let src = self.src(of.fi);
        if of.hops >= MAX_GUARDS || depth > MAX_DEPTH {
            return None;
        }
        // `val result = order.canPay(user)`
        if n.kind() == "simple_identifier" {
            let Some(Local::Init(v, None)) = self.local(of.fi, n, text(n, src)) else { return None };
            return if self.stale(of, v, n) { None } else { self.passing(of, v, outcome, depth + 1) };
        }
        let call = Call::of(n, src)?;
        // `validator?.validate(order)` may not run.
        if n.named_child(0).and_then(|c| child(c, "navigation_suffix")).is_some_and(|s| text(s, src).starts_with("?.")) {
            return None;
        }
        if outcome == Outcome::Succeeded
            && THROUGH.contains(&call.name.as_str())
            && let Some(r) = call.receiver
        {
            return self.passing(of, r, outcome, depth + 1);
        }
        let runs = self.resolver().runs(of.fi, n).filter(|r| r.sure)?;
        // The object that is `this` in the function, where the call shows which.
        let implicit = || self.nearest(of.fi, n, None, 0);
        let this = match runs.whose {
            Whose::Receiver => call.receiver.map(|r| self.object(of.fi, r, 0)),
            Whose::Nearest => Some(implicit()),
            Whose::Around => Some(implicit()).filter(|o| o == "this"),
            Whose::Unknown => None,
        };
        // Any of the functions can have run.
        let mut all = States::new();
        for f in runs.functions {
            all.extend(self.learned(of, &call, this.as_deref(), f, outcome, depth)?);
        }
        self.telling(of, all)
    }

    /// States that say something: not none, and not all there are.
    fn telling(&self, of: &Of, states: States) -> Option<States> {
        (!states.is_empty() && states.len() < self.size(of)).then_some(states)
    }

    /// What a call of one function says of the state: by the object or state it
    /// is given, and by the conditions it is given.
    fn learned(&self, of: &Of, call: &Call<'t>, this: Option<&str>, (fi, f): (usize, Node<'t>), outcome: Outcome, depth: usize) -> Option<States> {
        let src = self.src(fi);
        let there =
            |object: Option<String>, value: Option<String>| Of { fi, domain: of.domain, object, value, hops: of.hops + 1, choices: of.choices };
        let mut known = None;
        let mut ask = |of: Of| known = both(known.take(), self.summary((fi, f), of, outcome));
        let mut flags = Vec::new();
        for (i, p) in parameters(f).into_iter().enumerate() {
            let Some(name) = child(p, "simple_identifier").map(|s| text(s, src)) else { continue };
            let Some(a) = argument(call, i, name) else { continue };
            let id = format!("{name}#{}", p.id());
            if self.reads(of, a, 0) {
                ask(there(None, Some(id)));
            } else if let Some(rest) = of.object.as_deref().and_then(|o| within(o, &self.object(of.fi, a, 0))) {
                ask(there(Some(if rest == "this" { id } else { format!("{id}.{rest}") }), None));
            } else if named_children(p).iter().any(|t| t.kind() == "user_type" && text(*t, src) == "Boolean") {
                flags.push((a, id));
            }
        }
        if let Some(on) = this {
            if call.receiver.map_or_else(|| of.value.as_deref() == Some(on), |r| self.reads(of, r, 0)) {
                ask(there(None, Some("this".into())));
            } else if let Some(rest) = of.object.as_deref().and_then(|o| within(o, on)) {
                ask(there(Some(rest), None));
            }
        }
        for (a, id) in flags {
            let flag = Of { fi, domain: BOOL, object: None, value: Some(id), hops: of.hops + 1, choices: of.choices };
            if let Some(needed) = self.summary((fi, f), flag, outcome) {
                known = both(known, self.implied(of, a, needed.contains(&1), depth + 1));
            }
        }
        known
    }

    /// The states an object may be in where a function ends this way.
    fn summary(&self, (fi, f): (usize, Node<'t>), of: Of, outcome: Outcome) -> Option<States> {
        let key = (fi, f.id(), of, outcome);
        if let Some(found) = self.asked.borrow().get(&key) {
            return found.clone();
        }
        let of = &key.2;
        let found = self.together(of, self.ends(fi, f), None, outcome, 0).and_then(|all| self.telling(of, all));
        self.asked.borrow_mut().insert(key, found.clone());
        found
    }

    /// The states possible at the places that give this outcome, together;
    /// `None` when one of them says nothing. Tests outside `until` are left out.
    fn together(&self, of: &Of, places: Vec<Node<'t>>, until: Option<Node<'t>>, outcome: Outcome, depth: usize) -> Option<States> {
        let mut all = States::new();
        for place in places {
            let Some(said) = self.given_by(of, place, outcome, depth) else { continue };
            let mut known = None;
            self.known(of, place, until, None, &mut known, &mut Vec::new());
            all.extend(both(known, said)?);
        }
        Some(all)
    }

    /// Where a function returns: each value it may give, a bare `return`, and its
    /// block when that runs to the end.
    fn ends(&self, fi: usize, f: Node<'t>) -> Vec<Node<'t>> {
        let src = self.src(fi);
        let Some(body) = child(f, "function_body") else { return vec![] };
        let mut out = Vec::new();
        self.returned(fi, body, name_of(f, src), &mut out);
        if text(body, src).starts_with('=') {
            out.extend(final_of(body).map(|v| self.values(fi, v)).unwrap_or_default());
        } else if named_children(f).iter().find(|c| is_type(c)).is_none_or(|t| text(*t, src) == "Unit") {
            // Any other function has to return a value.
            match child(body, "statements") {
                Some(s) if self.exits(fi, s) => {}
                s => out.push(s.unwrap_or(body)),
            }
        }
        out
    }

    /// What a returned value says of the state if it is of this outcome; `None` when it is not.
    fn given_by(&self, of: &Of, end: Node<'t>, outcome: Outcome, depth: usize) -> Option<Option<States>> {
        let src = self.src(of.fi);
        match outcome {
            Outcome::Returned => {
                let mut said = None;
                self.passed_by(of, end, &mut |states, _| said = both(said.take(), states));
                Some(said)
            }
            Outcome::Succeeded => match Call::of(end, src).map(|c| c.name).as_deref() {
                Some("left" | "Left" | "raise") => None,
                Some("right" | "Right") => Some(None),
                _ => Some(self.passing(of, end, outcome, depth)),
            },
            Outcome::Answered(truth) if end.kind() == "boolean_literal" => (text(end, src) == truth.to_string()).then_some(None),
            Outcome::Answered(truth) => Some(self.implied(of, end, truth, depth)),
        }
    }

    /// The states in which an `if` or `when` gives `truth`. Only so many deep:
    /// the tests inside may ask for what is being worked out.
    pub(super) fn chosen(&self, of: &Of, choice: Node<'t>, truth: bool, depth: usize) -> Option<States> {
        let values = self.values(of.fi, choice);
        if of.choices >= MAX_GUARDS || values.iter().any(|v| v.id() == choice.id()) {
            return None;
        }
        let of = Of { choices: of.choices + 1, ..of.clone() };
        self.together(&of, values, Some(choice), Outcome::Answered(truth), depth + 1).filter(|all| !all.is_empty())
    }

    /// The entries of an enum class whose Boolean constructor property is `truth`:
    /// `enum class Status(val open: Boolean) { NEW(true), DONE(false) }`.
    pub(super) fn made_with(&self, fi: usize, class: Node<'t>, name: &str, truth: bool) -> Option<States> {
        let src = self.src(fi);
        let params = named_children(child(class, "primary_constructor")?).into_iter().filter(|p| p.kind() == "class_parameter");
        let (at, param, default) =
            params.enumerate().find_map(|(i, p)| declared(p, src).filter(|(n, _, _)| *n == name).map(|(_, _, d)| (i, p, d)))?;
        // A `var` can have been set since.
        if child(param, "binding_pattern_kind").is_none_or(|k| text(k, src) != "val") {
            return None;
        }
        let entries = named_children(child(class, "enum_class_body")?).into_iter().filter(|e| e.kind() == "enum_entry");
        let mut all = States::new();
        for (state, entry) in entries.enumerate() {
            let args = child(entry, "value_arguments").map(|a| arguments(a, src)).unwrap_or_default();
            let value = args.iter().find(|(k, _)| k.as_deref() == Some(name)).or_else(|| args.get(at).filter(|(k, _)| k.is_none()));
            let value = value.map(|(_, v)| *v).or(default).filter(|v| v.kind() == "boolean_literal")?;
            if text(value, src) == truth.to_string() {
                all.insert(state);
            }
        }
        Some(all)
    }

    /// Does running this always leave the block? A project's own `error(...)` that comes back does not.
    pub(super) fn exits(&self, fi: usize, n: Node<'t>) -> bool {
        let end = end_of(n);
        exits(end, self.src(fi)) && !(end.kind() == "call_expression" && self.resolver().comes_back(fi, end))
    }

    /// Does the lambda given to a call leave the function around it?
    pub(super) fn leaves_from(&self, fi: usize, call: &Call<'t>) -> bool {
        let last = call.lambda.and_then(|l| child(l, "statements")).and_then(final_of);
        last.is_some_and(|s| self.exits(fi, s) && child(s, "label").is_none_or(|l| text(l, self.src(fi)) != call.name))
    }

    /// The values an expression may give; one that leaves instead gives none.
    fn values(&self, fi: usize, n: Node<'t>) -> Vec<Node<'t>> {
        let parts: Vec<Option<Node>> = match n.kind() {
            "parenthesized_expression" => vec![n.named_child(0)],
            "control_structure_body" | "statements" => vec![final_of(n)],
            "if_expression" => vec![n.child_by_field_name("consequence"), n.child_by_field_name("alternative")],
            "when_expression" => {
                named_children(n).into_iter().filter(|e| e.kind() == "when_entry").map(|e| child(e, "control_structure_body")).collect()
            }
            _ if self.exits(fi, n) => return vec![],
            _ => return vec![n],
        };
        // Something is left out: the whole is all there is to say.
        let Some(parts) = parts.into_iter().collect::<Option<Vec<_>>>() else { return vec![n] };
        parts.into_iter().flat_map(|p| self.values(fi, p)).collect()
    }

    /// The values of every `return` of a function, and the bare ones.
    fn returned(&self, fi: usize, n: Node<'t>, function: &str, out: &mut Vec<Node<'t>>) {
        let src = self.src(fi);
        if matches!(n.kind(), "function_declaration" | "anonymous_function" | "object_literal") || CLASSES.contains(&n.kind()) {
            return;
        }
        if n.kind() == "jump_expression" && text(n, src).starts_with("return") && child(n, "label").is_none_or(|l| text(l, src) == function) {
            match named_children(n).into_iter().rfind(|c| c.kind() != "label" && !c.kind().contains("comment")) {
                Some(v) => out.extend(self.values(fi, v)),
                None => out.push(n),
            }
        }
        for c in named_children(n) {
            self.returned(fi, c, function, out);
        }
    }

    /// The state a Boolean literal is, where a flag is asked about.
    pub(super) fn flag_value(&self, of: &Of, fi: usize, n: Node) -> Option<usize> {
        (of.domain == BOOL && n.kind() == "boolean_literal").then(|| usize::from(text(n, self.src(fi)) == "true"))
    }
}

/// An object as the function that is given `whole` sees it: `this` for itself,
/// `customer` for `order.customer` when that is given `order`.
fn within(object: &str, whole: &str) -> Option<String> {
    if object == whole {
        return Some("this".into());
    }
    if whole == "this" {
        return (!object.contains(['#', '@'])).then(|| object.to_string());
    }
    object.strip_prefix(whole)?.strip_prefix('.').map(str::to_string)
}
