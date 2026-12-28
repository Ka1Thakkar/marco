//! Conservative syntax-only call graph. Unknown entry points and escaped values
//! deliberately stop inference; a missing edge must never strengthen a guard.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use crate::model::Guard;
use crate::source::SourceFile;
use crate::syntax::{args, is_function, loc, named_children, one_line, text, unwrap_expr, walk};
use crate::writes::{constraint_from, dominating_conditions};

struct Function<'a> {
    file: usize,
    node: Node<'a>,
    name: String,
    receiver: Option<String>,
    scope: Node<'a>,
    open: bool,
}

struct Call<'a> {
    file: usize,
    node: Node<'a>,
    target: usize,
}

pub(crate) struct CallIndex<'a> {
    files: &'a [SourceFile],
    functions: Vec<Function<'a>>,
    calls: Vec<Call<'a>>,
    imports: BTreeMap<(usize, String), BTreeSet<usize>>,
    /// File index by relative path, for resolving imports.
    paths: HashMap<&'a str, usize>,
    /// Functions by file and name, and by file and syntax node.
    named: HashMap<(usize, String), Vec<usize>>,
    by_node: HashMap<(usize, usize), usize>,
    /// Function → the calls that resolve to it.
    callers: HashMap<usize, Vec<usize>>,
}

fn enclosing_function(node: Node<'_>) -> Option<Node<'_>> {
    let mut cur = node.parent();
    while let Some(n) = cur {
        if is_function(n) {
            return Some(n);
        }
        cur = n.parent();
    }
    None
}

fn contains(outer: Node, inner: Node) -> bool {
    outer.start_byte() <= inner.start_byte() && outer.end_byte() >= inner.end_byte()
}

/// The position of a plain parameter `name` in a function's parameters (`x`, `x: T`, `x = d`).
fn parameter_index(f: Node, name: &str, src: &str) -> Option<usize> {
    if let Some(p) = f.child_by_field_name("parameter") {
        return (text(p, src) == name).then_some(0);
    }
    let params = f.child_by_field_name("parameters")?;
    // TypeScript's `this: T` is erased: it takes no argument.
    let runtime = |p: &Node| !p.kind().ends_with("comment") && p.child_by_field_name("pattern").is_none_or(|x| x.kind() != "this");
    named_children(params).into_iter().filter(runtime).position(|p| {
        let pattern = p.child_by_field_name("pattern").or_else(|| p.child_by_field_name("left")).unwrap_or(p);
        pattern.kind() == "identifier" && text(pattern, src) == name
    })
}

/// Is `name`, used at `ident`, declared again between `ident` and function `f` (a `const` in an
/// inner block, a loop variable, a `catch` parameter), so that it is not `f`'s parameter?
fn shadowed(ident: Node, f: Node, name: &str, src: &str) -> bool {
    let mut cur = ident.parent();
    while let Some(a) = cur.filter(|a| a.id() != f.id()) {
        let declares = |n: Node| {
            let mut hit = false;
            walk(n, &mut |x| hit |= x.kind() == "identifier" && text(x, src) == name);
            hit
        };
        for c in named_children(a) {
            let hit = match c.kind() {
                "lexical_declaration" | "variable_declaration" => {
                    named_children(c).into_iter().filter_map(|d| d.child_by_field_name("name")).any(declares)
                }
                _ => false,
            };
            if hit {
                return true;
            }
        }
        if (a.kind() == "for_in_statement" && a.child_by_field_name("left").is_some_and(declares))
            || (a.kind() == "catch_clause" && a.child_by_field_name("parameter").is_some_and(declares))
        {
            return true;
        }
        cur = a.parent();
    }
    false
}

fn scope(mut n: Node<'_>) -> Node<'_> {
    while let Some(p) = n.parent() {
        if matches!(p.kind(), "statement_block" | "program") {
            return p;
        }
        n = p;
    }
    n
}

fn exported(mut n: Node) -> bool {
    while let Some(p) = n.parent() {
        if p.kind() == "export_statement" {
            return true;
        }
        n = p;
    }
    false
}

// Writes, rebinding and intervening calls can make a previously checked
// state stale. Refuse to propagate across them.
fn invalidated(root: Node, start: usize, end: usize, object: &str, src: &str) -> bool {
    let mut bad = false;
    walk(root, &mut |n| {
        if n.start_byte() < start || n.end_byte() > end {
            return;
        }
        match n.kind() {
            "assignment_expression" | "augmented_assignment_expression" | "update_expression" => {
                let target = n.child_by_field_name("left").or_else(|| n.child_by_field_name("argument"));
                if let Some(target) = target.and_then(|t| simple(t, src))
                    && (target == object || target.starts_with(&format!("{object}.")))
                {
                    bad = true;
                }
            }
            "await_expression" => bad = true,
            "variable_declarator" => {
                if n.child_by_field_name("name").and_then(|n| simple(n, src)).as_deref() == Some(object) {
                    bad = true;
                }
                if let Some(value) = n.child_by_field_name("value") {
                    walk(value, &mut |part| {
                        if simple(part, src).as_deref() == Some(object) {
                            bad = true;
                        }
                    });
                }
            }
            "call_expression" | "new_expression" => {
                // Even a call with no explicit argument can mutate a captured
                // store. Calls on a path that returns/throws cannot reach `end`.
                let mut parent = n.parent();
                let mut exiting = false;
                while let Some(p) = parent {
                    if is_function(p) {
                        break;
                    }
                    if matches!(p.kind(), "return_statement" | "throw_statement") {
                        exiting = true;
                        break;
                    }
                    parent = p.parent();
                }
                bad |= !exiting;
            }
            _ => {}
        }
    });
    bad
}

fn aliased(root: Node, object: &str, src: &str) -> bool {
    let mut found = false;
    walk(root, &mut |n| {
        if n.kind() == "variable_declarator"
            && let Some(value) = n.child_by_field_name("value")
        {
            walk(value, &mut |part| {
                if simple(part, src).as_deref() == Some(object) {
                    found = true;
                }
            });
        }
    });
    found
}

fn simple(n: Node, src: &str) -> Option<String> {
    let n = unwrap_expr(n);
    match n.kind() {
        "identifier" | "this" => Some(text(n, src).into()),
        "member_expression" => Some(format!("{}.{}", simple(n.child_by_field_name("object")?, src)?, text(n.child_by_field_name("property")?, src))),
        _ => None,
    }
}

impl<'a> CallIndex<'a> {
    pub(crate) fn new(files: &'a [SourceFile]) -> Self {
        let paths = files.iter().enumerate().map(|(i, f)| (f.rel.as_str(), i)).collect();
        let mut index = Self {
            files,
            functions: Vec::new(),
            calls: Vec::new(),
            imports: BTreeMap::new(),
            paths,
            named: HashMap::new(),
            by_node: HashMap::new(),
            callers: HashMap::new(),
        };
        for (file, source) in files.iter().enumerate() {
            let src = &source.text;
            walk(source.tree_root(), &mut |node| {
                if !is_function(node) {
                    return;
                }
                let parent = node.parent();
                let name = node
                    .child_by_field_name("name")
                    .or_else(|| parent.filter(|p| p.kind() == "variable_declarator").and_then(|p| p.child_by_field_name("name")))
                    .or_else(|| parent.filter(|p| p.kind() == "pair").and_then(|p| p.child_by_field_name("key")));
                let Some(name) = name else { return };
                let mut receiver = None;
                if node.kind() == "method_definition" || parent.is_some_and(|p| p.kind() == "pair") {
                    let owner = if node.kind() == "method_definition" { node.parent() } else { parent.and_then(|p| p.parent()) };
                    receiver = owner
                        .and_then(|o| match o.kind() {
                            "object" => o.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| p.child_by_field_name("name")),
                            "class_body" => o.parent().and_then(|p| p.child_by_field_name("name")),
                            _ => None,
                        })
                        .map(|n| text(n, src).to_string());
                    if receiver.is_none() {
                        return;
                    }
                }
                index.functions.push(Function { file, node, name: text(name, src).into(), receiver, scope: scope(node), open: exported(node) });
            });
        }
        for (id, f) in index.functions.iter().enumerate() {
            index.named.entry((f.file, f.name.clone())).or_default().push(id);
            index.by_node.insert((f.file, f.node.id()), id);
        }
        let mut exports = BTreeMap::<(usize, String), BTreeSet<usize>>::new();
        for (id, f) in index.functions.iter().enumerate() {
            if exported(f.node) {
                let mut n = f.node;
                while let Some(p) = n.parent() {
                    if p.kind() == "export_statement" {
                        let name = if text(p, &files[f.file].text).starts_with("export default") { "default" } else { &f.name };
                        exports.entry((f.file, name.into())).or_default().insert(id);
                        break;
                    }
                    n = p;
                }
            }
        }
        let mut by_name = HashMap::<(usize, &str), Vec<usize>>::new();
        for (id, f) in index.functions.iter().enumerate() {
            by_name.entry((f.file, f.name.as_str())).or_default().push(id);
        }
        for (file, source) in files.iter().enumerate() {
            walk(source.tree_root(), &mut |n| {
                if n.kind() != "export_specifier" {
                    return;
                }
                let Some(name) = n.child_by_field_name("name") else { return };
                let alias = n.child_by_field_name("alias").unwrap_or(name);
                for &id in by_name.get(&(file, text(name, &source.text))).into_iter().flatten() {
                    exports.entry((file, text(alias, &source.text).into())).or_default().insert(id);
                }
            });
        }
        drop(by_name);
        for (file, source) in files.iter().enumerate() {
            let mut imports = BTreeMap::<String, BTreeSet<usize>>::new();
            walk(source.tree_root(), &mut |n| {
                if n.kind() != "import_statement" {
                    return;
                }
                let Some(path) = n.child_by_field_name("source").and_then(|s| crate::syntax::string_value(s, &source.text)) else { return };
                let Some(target_file) = index.relative_file(file, &path) else { return };
                walk(n, &mut |spec| {
                    let (original, alias) = if spec.kind() == "import_specifier" {
                        let Some(original) = spec.child_by_field_name("name") else { return };
                        (text(original, &source.text), spec.child_by_field_name("alias").unwrap_or(original))
                    } else if spec.kind() == "identifier" && spec.parent().is_some_and(|p| p.kind() == "import_clause") {
                        ("default", spec)
                    } else {
                        return;
                    };
                    if let Some(ids) = exports.get(&(target_file, original.to_string())) {
                        imports.entry(text(alias, &source.text).into()).or_default().extend(ids);
                    }
                });
            });
            index.imports.extend(imports.into_iter().map(|(name, ids)| ((file, name), ids)));
        }
        // Collect calls first, then flag references that cannot be accounted for
        // as direct calls (callbacks, aliases, exports, computed access, etc.).
        for (file, source) in files.iter().enumerate() {
            walk(source.tree_root(), &mut |node| {
                if node.kind() == "call_expression"
                    && let Some(callee) = crate::syntax::callee(node)
                    && let Some(target) = index.resolve(file, callee)
                {
                    index.calls.push(Call { file, node, target });
                }
            });
        }
        for (i, c) in index.calls.iter().enumerate() {
            index.callers.entry(c.target).or_default().push(i);
        }
        // One pass per file: every identifier by its text, and whether `this` is
        // used other than as `this.x`. Checking each function against these is
        // linear; walking the file once per function was quadratic.
        let mut names: Vec<HashMap<&str, Vec<Node>>> = Vec::with_capacity(files.len());
        let mut bare_this = vec![false; files.len()];
        for (file, source) in files.iter().enumerate() {
            let mut map = HashMap::<&str, Vec<Node>>::new();
            walk(source.tree_root(), &mut |n| match n.kind() {
                "this" if !n.parent().is_some_and(|p| p.kind() == "member_expression") => bare_this[file] = true,
                "identifier" | "property_identifier" | "shorthand_property_identifier" => map.entry(text(n, &source.text)).or_default().push(n),
                _ => {}
            });
            names.push(map);
        }
        let called: HashSet<(usize, usize, usize)> =
            index.calls.iter().filter_map(|c| crate::syntax::callee(c.node).map(|f| (c.file, f.id(), c.target))).collect();
        for (id, f) in index.functions.iter_mut().enumerate() {
            let map = &names[f.file];
            if f.receiver.is_some() && bare_this[f.file] {
                f.open = true;
            }
            if let Some(receiver) = f.receiver.as_deref() {
                for &n in map.get(receiver).into_iter().flatten().filter(|n| n.kind() == "identifier") {
                    let binding = n.parent().is_some_and(|p| {
                        matches!(p.kind(), "variable_declarator" | "class_declaration")
                            && p.child_by_field_name("name").is_some_and(|x| x.id() == n.id())
                    });
                    let method_call = n
                        .parent()
                        .filter(|p| p.kind() == "member_expression")
                        .and_then(|p| {
                            p.parent().filter(|c| c.kind() == "call_expression" && crate::syntax::callee(*c).is_some_and(|x| x.id() == p.id()))
                        })
                        .is_some();
                    if !binding && !method_call {
                        f.open = true;
                    }
                    // A second binding of the owner can shadow the object.
                    if binding
                        && n.parent()
                            .is_some_and(|p| p.kind() == "variable_declarator" && p.child_by_field_name("value").is_none_or(|v| v.kind() != "object"))
                    {
                        f.open = true;
                    }
                }
            }
            for &n in map.get(f.name.as_str()).into_iter().flatten() {
                if f.node.child_by_field_name("name").is_some_and(|x| x.id() == n.id())
                    || f.node
                        .parent()
                        .is_some_and(|p| p.kind() == "variable_declarator" && p.child_by_field_name("name").is_some_and(|x| x.id() == n.id()))
                    || f.node.parent().is_some_and(|p| p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|x| x.id() == n.id()))
                {
                    continue;
                }
                let p = n.parent();
                let callee = if p.is_some_and(|p| p.kind() == "member_expression") { p.unwrap() } else { n };
                if !called.contains(&(f.file, callee.id(), id)) {
                    f.open = true;
                }
            }
        }
        index
    }

    /// Every resolved call: (caller file, call node, callee file, callee function node).
    pub(crate) fn resolved(&self) -> impl Iterator<Item = (usize, Node<'a>, usize, Node<'a>)> + '_ {
        self.calls.iter().map(|c| {
            let f = &self.functions[c.target];
            (c.file, c.node, f.file, f.node)
        })
    }

    fn function_at(&self, file: usize, node: Node) -> Option<usize> {
        self.by_node.get(&(file, node.id())).copied()
    }

    fn resolve(&self, file: usize, callee: Node) -> Option<usize> {
        let src = &self.files[file].text;
        let (name, receiver) = match callee.kind() {
            "identifier" => (text(callee, src), None),
            "member_expression" => (text(callee.child_by_field_name("property")?, src), Some(simple(callee.child_by_field_name("object")?, src)?)),
            _ => return None,
        };
        let receiver = if receiver.as_deref() == Some("this") {
            let enclosing = enclosing_function(callee)?;
            self.functions[self.function_at(file, enclosing)?].receiver.clone()
        } else {
            receiver
        };
        let mut matches: Vec<_> = self
            .named
            .get(&(file, name.to_string()))
            .into_iter()
            .flatten()
            .map(|&id| (id, &self.functions[id]))
            .filter(|(_, f)| f.receiver == receiver && contains(f.scope, callee))
            .collect();
        matches.sort_by_key(|(_, f)| f.scope.end_byte() - f.scope.start_byte());
        if let Some((id, first)) = matches.first() {
            if matches.get(1).is_some_and(|(_, second)| first.scope.id() == second.scope.id()) {
                return None;
            }
            return Some(*id);
        }
        if receiver.is_some() {
            return None;
        }
        // Exports remain open to external callers, even when an import resolves.
        let targets = self.imports.get(&(file, name.to_string()))?;
        (targets.len() == 1).then(|| *targets.first().unwrap())
    }

    /// What a wrapper is passed. `ident` names a parameter of the function around it, such as
    /// `command` in `const invoke = (command) => __TAURI__.core.invoke(command)`, or `path` in
    /// `const api = (path) => fetch(`/api${path}`)`. Returns the argument each resolved caller
    /// passes in its place, as (caller file, call, argument). An argument that is itself a
    /// parameter of the caller is followed to its callers, through at most three wrappers.
    /// Empty when `ident` is not a parameter (or a local shadows it) or nothing calls the
    /// wrapper, so the caller keeps its own reading.
    pub(crate) fn passed(&self, file: usize, ident: Node<'a>) -> Vec<(usize, Node<'a>, Node<'a>)> {
        let mut out = Vec::new();
        self.passed_in(file, ident, 0, &mut out);
        out
    }

    fn passed_in(&self, file: usize, ident: Node<'a>, depth: usize, out: &mut Vec<(usize, Node<'a>, Node<'a>)>) {
        let src = &self.files[file].text;
        let name = text(ident, src);
        let Some(f) = enclosing_function(ident) else { return };
        let Some(id) = self.function_at(file, f) else { return };
        if shadowed(ident, f, name, src) {
            return;
        }
        let Some(index) = parameter_index(f, name, src) else { return };
        for &ci in self.callers.get(&id).into_iter().flatten() {
            let c = &self.calls[ci];
            let Some(&arg) = args(c.node).get(index) else { continue };
            let arg = unwrap_expr(arg);
            let before = out.len();
            if depth < 2 && arg.kind() == "identifier" {
                self.passed_in(c.file, arg, depth + 1, out);
            }
            if out.len() == before {
                out.push((c.file, c.node, arg));
            }
        }
    }

    /// The calls of a function: (file, call).
    pub(crate) fn calls_of(&self, file: usize, function: Node) -> Vec<(usize, Node<'a>)> {
        let callers = self.function_at(file, function).and_then(|id| self.callers.get(&id));
        callers.into_iter().flatten().map(|&i| (self.calls[i].file, self.calls[i].node)).collect()
    }

    /// The function a name or `obj.method` refers to, by scope or a relative
    /// import: (file, function node).
    pub(crate) fn function_for(&self, file: usize, reference: Node) -> Option<(usize, Node<'a>)> {
        let f = &self.functions[self.resolve(file, reference)?];
        Some((f.file, f.node))
    }

    /// The workspace file a relative import path (`./books`) names, when exactly one does.
    pub(crate) fn relative_file(&self, file: usize, path: &str) -> Option<usize> {
        if !path.starts_with('.') {
            return None;
        }
        // Workspace paths are `/`-separated on every platform; `std::path` would
        // join with `\\` on Windows and match nothing.
        let rel = &self.files[file].rel;
        let mut parts: Vec<&str> = rel.rsplit_once('/').map(|(dir, _)| dir.split('/').collect()).unwrap_or_default();
        for seg in path.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                s => parts.push(s),
            }
        }
        let base = parts.join("/");
        let base = base.as_str();
        let mut candidates = BTreeSet::new();
        candidates.extend(self.paths.get(base).copied());
        for ext in ["ts", "tsx", "js", "jsx", "mts", "cts", "mjs", "cjs"] {
            candidates.extend(self.paths.get(format!("{base}.{ext}").as_str()).copied());
            candidates.extend(self.paths.get(format!("{base}/index.{ext}").as_str()).copied());
        }
        (candidates.len() == 1).then(|| *candidates.first().unwrap())
    }

    fn module_store(&self, file: usize, object: &str) -> bool {
        let source = &self.files[file];
        let mut valid = false;
        let mut bindings = 0;
        walk(source.tree_root(), &mut |n| {
            if n.kind() == "identifier"
                && text(n, &source.text) == object
                && let Some(p) = n.parent()
                && (p.child_by_field_name("name").is_some_and(|x| x.id() == n.id())
                    || matches!(p.kind(), "required_parameter" | "optional_parameter"))
            {
                bindings += 1;
                valid |= p.kind() == "variable_declarator"
                    && scope(p).kind() == "program"
                    && !exported(p)
                    && p.child_by_field_name("value").is_some_and(|v| v.kind() == "object")
                    && p.parent().is_some_and(|d| text(d, &source.text).starts_with("const "));
            }
        });
        valid && bindings == 1
    }

    pub(crate) fn infer(&self, file: usize, write: Node, object: Node, field: &str, domain: &[String]) -> Option<(BTreeSet<String>, Vec<Guard>)> {
        let function = enclosing_function(write)?;
        let id = self.function_at(file, function)?;
        let object = simple(object, &self.files[file].text)?;
        if aliased(function, &object, &self.files[file].text)
            || invalidated(function, function.start_byte(), write.start_byte(), &object, &self.files[file].text)
        {
            return None;
        }
        self.prior(id, &object, field, domain, 2, &mut BTreeSet::new())
    }

    fn prior(
        &self,
        id: usize,
        object: &str,
        field: &str,
        domain: &[String],
        depth: usize,
        seen: &mut BTreeSet<usize>,
    ) -> Option<(BTreeSet<String>, Vec<Guard>)> {
        let f = &self.functions[id];
        if depth == 0 || f.open || !seen.insert(id) {
            return None;
        }
        let result = (|| {
            let src = &self.files[f.file].text;
            let params = f
                .node
                .child_by_field_name("parameters")
                .map(named_children)
                .unwrap_or_else(|| f.node.child_by_field_name("parameter").into_iter().collect());
            let parameter = params.iter().position(|p| {
                let p = p.child_by_field_name("pattern").unwrap_or(*p);
                p.kind() == "identifier" && text(p, src) == object
            });
            let mut union = BTreeSet::new();
            let mut guards = Vec::new();
            let callers: Vec<_> = self.calls.iter().filter(|c| c.target == id).collect();
            if callers.is_empty() {
                return None;
            }
            for call in callers {
                let file = &self.files[call.file];
                let mapped = if let Some(i) = parameter {
                    simple(call.node.child_by_field_name("arguments")?.named_child(u32::try_from(i).ok()?)?, &file.text)?
                } else if object == "this" {
                    simple(crate::syntax::callee(call.node)?.child_by_field_name("object")?, &file.text)?
                } else if call.file == f.file && self.module_store(f.file, object) {
                    object.to_string()
                } else {
                    return None;
                };
                let mut allowed: Option<BTreeSet<String>> = None;
                let caller_node = enclosing_function(call.node);
                if aliased(caller_node.unwrap_or(file.tree_root()), &mapped, &file.text) {
                    return None;
                }
                let caller = caller_node.and_then(|n| self.function_at(call.file, n));
                for (cond, positive) in dominating_conditions(call.node) {
                    // constraint_from intentionally accepts any receiver for local
                    // inference. Here require every tested state receiver to match.
                    let mut wrong = false;
                    walk(cond, &mut |n| {
                        if n.kind() == "member_expression"
                            && n.child_by_field_name("property").is_some_and(|p| text(p, &file.text) == field)
                            && n.child_by_field_name("object").and_then(|o| simple(o, &file.text)).as_deref() != Some(&mapped)
                        {
                            wrong = true;
                        }
                    });
                    if wrong || invalidated(caller_node.unwrap_or(file.tree_root()), cond.end_byte(), call.node.start_byte(), &mapped, &file.text) {
                        continue;
                    }
                    if let Some(set) = constraint_from(cond, field, positive, domain, &file.text).allowed {
                        allowed = Some(match allowed {
                            Some(prev) => &prev & &set,
                            None => set,
                        });
                        let shown = one_line(text(cond, &file.text), 90);
                        guards.push(Guard {
                            caller: Some(caller.map(|i| self.functions[i].name.clone()).unwrap_or_else(|| "(module scope)".into())),
                            text: if positive { shown } else { format!("not ({shown})") },
                            about_state: true,
                            location: loc(file, cond),
                        });
                    }
                }
                let set = match allowed {
                    Some(set) => set,
                    None => {
                        if invalidated(caller_node?, caller_node?.start_byte(), call.node.start_byte(), &mapped, &file.text) {
                            return None;
                        }
                        let (set, inherited) = self.prior(caller?, &mapped, field, domain, depth - 1, seen)?;
                        guards.extend(inherited);
                        set
                    }
                };
                union.extend(set);
            }
            Some((union, guards))
        })();
        seen.remove(&id);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_imports_resolve_named_default_and_export_aliases() {
        let files = [
            SourceFile::parse(
                "helpers/index.ts",
                "export function markPaid(o) {} function done(o) {} export { done as finish }; export default function fallback(o) {}".into(),
            ),
            SourceFile::parse(
                "routes/pay.ts",
                "import fallback, { markPaid as pay, finish } from '../helpers'; pay(o); finish(o); fallback(o);".into(),
            ),
        ];
        let calls = CallIndex::new(&files);
        let names: Vec<_> = calls.calls.iter().map(|c| calls.functions[c.target].name.as_str()).collect();
        assert_eq!(names, ["markPaid", "done", "fallback"]);
        assert!(calls.functions.iter().all(|f| f.open));
    }
}
