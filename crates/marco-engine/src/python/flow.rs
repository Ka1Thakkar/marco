//! Python flow: what starts the functions that write state.
//!
//! - HTTP routes: FastAPI/Starlette and Flask decorators (`@router.post("/x")`,
//!   `@app.route("/x", methods=["POST"])`), under `APIRouter(prefix=...)` or
//!   `Blueprint(url_prefix=...)` and mounted with `include_router` or
//!   `register_blueprint`; Django `urlpatterns` (`path`, `re_path`, `include`).
//! - Jobs: Celery tasks (`@shared_task`, `@app.task`) with the calls that queue
//!   them (`.delay`, `.apply_async`, `send_task`), Celery beat schedules and
//!   APScheduler jobs.
//! - Calls between project functions, resolved through `self`, imports,
//!   annotated parameters and locals made from a class.
//!
//! Function ids are `fn:{file}:{name}`, the scheme transitions use.

use std::collections::{BTreeMap, HashMap};

use marco_graph::{Confidence, Graph};
use serde_json::json;
use tree_sitter::Node;

use super::domains::{Index, enclosing, keyword, last, name_of, string};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, text, walk};

const VERBS: &[&str] = &["get", "post", "put", "patch", "delete", "head", "options"];

/// A function definition: its file, class (for a method), name and node.
struct Def<'t> {
    fi: usize,
    class: Option<usize>,
    name: String,
    node: Node<'t>,
}

struct Defs<'t> {
    all: Vec<Def<'t>>,
    /// (file, name) → module-level functions.
    top: HashMap<(usize, String), usize>,
    /// (class, name) → methods.
    methods: HashMap<(usize, String), usize>,
}

fn fn_id(file: &SourceFile, def: &Def) -> String {
    format!("fn:{}:{}", file.rel, def.name)
}

pub(super) fn flow(files: &[SourceFile], graph: &Graph) -> Flow {
    let mut flow = Flow::default();
    let ix = Index::new(files);
    let defs = defs(&ix);
    let globals = ix
        .files
        .iter()
        .map(|file| {
            let mut out = HashMap::new();
            for a in super::domains::assignments(file.tree_root()) {
                if let (Some(l), Some(r)) = (a.child_by_field_name("left"), a.child_by_field_name("right")) {
                    out.entry(text(l, &file.text)).or_insert(r);
                }
            }
            out
        })
        .collect();
    let cx = Cx { ix: &ix, defs: &defs, globals };
    cx.routes(&mut flow);
    cx.django(&mut flow);
    let tasks = cx.tasks(&mut flow);
    cx.calls(&tasks, &mut flow);
    flow.prune(graph);
    flow
}

fn defs<'t>(ix: &Index<'t>) -> Defs<'t> {
    let mut all = Vec::new();
    for (fi, file) in ix.files.iter().enumerate() {
        let src = file.text.as_str();
        walk(file.tree_root(), &mut |n| {
            if n.kind() != "function_definition" {
                return;
            }
            // A method is a function directly in a class body (through decorators).
            let mut up = n.parent();
            if up.is_some_and(|p| p.kind() == "decorated_definition") {
                up = up.and_then(|p| p.parent());
            }
            let class = up
                .filter(|b| b.kind() == "block")
                .and_then(|b| b.parent())
                .filter(|c| c.kind() == "class_definition")
                .and_then(|c| ix.class(name_of(c, src), fi));
            let top = up.is_some_and(|p| p.kind() == "module");
            if class.is_some() || top {
                all.push(Def { fi, class, name: name_of(n, src).to_string(), node: n });
            }
        });
    }
    let mut top = HashMap::new();
    let mut methods = HashMap::new();
    for (i, d) in all.iter().enumerate() {
        match d.class {
            Some(c) => {
                methods.insert((c, d.name.clone()), i);
            }
            None => {
                top.insert((d.fi, d.name.clone()), i);
            }
        }
    }
    Defs { all, top, methods }
}

/// `{id}` (FastAPI), `<int:id>` (Flask, Django) and `(?P<id>...)` → `:id`.
fn normalize(path: &str) -> String {
    let mut out = String::new();
    let mut rest = path.trim_start_matches('^').trim_end_matches('$');
    while let Some(c) = rest.chars().next() {
        let (piece, used) = match c {
            '{' => match rest.find('}') {
                Some(e) => (format!(":{}", rest[1..e].split(':').next().unwrap_or("")), e + 1),
                None => (c.to_string(), 1),
            },
            '<' => match rest.find('>') {
                Some(e) => (format!(":{}", rest[1..e].rsplit(':').next().unwrap_or("")), e + 1),
                None => (c.to_string(), 1),
            },
            '(' if rest.starts_with("(?P<") => match (rest.find('>'), rest.find(')')) {
                (Some(g), Some(e)) if g < e => (format!(":{}", &rest[4..g]), e + 1),
                _ => (c.to_string(), 1),
            },
            _ => (c.to_string(), c.len_utf8()),
        };
        out.push_str(&piece);
        rest = &rest[used..];
    }
    let joined = format!("/{}", out.trim_start_matches('/'));
    if joined.len() > 1 { joined.trim_end_matches('/').to_string() } else { joined }
}

fn join(prefix: &str, path: &str) -> String {
    let path = path.trim_start_matches('^').trim_end_matches('$');
    normalize(&format!("{}/{}", prefix.trim_end_matches('/'), path.trim_start_matches('/')))
}

/// What a Django URL pattern includes.
enum Included<'t> {
    Files(Vec<usize>),
    List(Node<'t>),
}

/// A router or blueprint: the file and the module-level variable that holds it.
type Router = (usize, String);

/// A literal or a builtin container: `{}`, `[]`, `"x"`, `dict(...)`, `defaultdict(list)`.
fn builtin(value: Node, src: &str) -> bool {
    match value.kind() {
        "call" => value.child_by_field_name("function").is_some_and(|f| {
            matches!(
                last(text(f, src)),
                "dict"
                    | "list"
                    | "set"
                    | "tuple"
                    | "frozenset"
                    | "str"
                    | "bytes"
                    | "int"
                    | "float"
                    | "bool"
                    | "defaultdict"
                    | "OrderedDict"
                    | "Counter"
                    | "deque"
                    | "ChainMap"
                    | "SimpleNamespace"
            )
        }),
        kind => matches!(
            kind,
            "dictionary"
                | "list"
                | "set"
                | "tuple"
                | "string"
                | "concatenated_string"
                | "integer"
                | "float"
                | "true"
                | "false"
                | "none"
                | "dictionary_comprehension"
                | "list_comprehension"
                | "set_comprehension"
                | "generator_expression"
        ),
    }
}

/// A function's local bindings by name: (byte where the binding takes effect,
/// value, bound by a `for` loop).
type Locals<'t> = HashMap<&'t str, Vec<(usize, Node<'t>, bool)>>;

/// The bindings a function makes in its own scope (not in nested functions,
/// lambdas or classes), in source order.
fn locals<'t>(func: Node<'t>, src: &'t str) -> Locals<'t> {
    let mut out: Locals<'t> = HashMap::new();
    let mut todo: Vec<Node<'t>> = func.child_by_field_name("body").into_iter().collect();
    while let Some(n) = todo.pop() {
        if matches!(n.kind(), "function_definition" | "lambda" | "class_definition") {
            continue;
        }
        if matches!(n.kind(), "assignment" | "for_statement")
            && let (Some(l), Some(r)) = (n.child_by_field_name("left"), n.child_by_field_name("right"))
            && l.kind() == "identifier"
        {
            // `x = x.save()` still calls the old `x`; a loop's body sees its variable.
            let from = if n.kind() == "for_statement" { r.end_byte() } else { n.end_byte() };
            out.entry(text(l, src)).or_default().push((from, r, n.kind() == "for_statement"));
        }
        todo.extend(named_children(n));
    }
    for bindings in out.values_mut() {
        bindings.sort_by_key(|b| b.0);
    }
    out
}

/// `parent.include_router(child, prefix=...)` or `parent.register_blueprint(child, url_prefix=...)`.
struct Mount {
    child: Router,
    parent: Router,
    /// The prefix the mount gives, when it gives one.
    prefix: Option<String>,
    /// Flask: a mount's `url_prefix` replaces the blueprint's own; FastAPI adds to it.
    replaces: bool,
}

/// Path pieces joined with one `/` between them; empty pieces are skipped.
fn concat(parts: &[&str]) -> String {
    let kept: Vec<&str> = parts.iter().map(|p| p.trim_matches('/')).filter(|p| !p.is_empty()).collect();
    format!("/{}", kept.join("/"))
}

struct Cx<'a, 't> {
    ix: &'a Index<'t>,
    defs: &'a Defs<'t>,
    /// Per file, the first module-level value of each name.
    globals: Vec<HashMap<&'t str, Node<'t>>>,
}

impl<'t> Cx<'_, 't> {
    fn src(&self, fi: usize) -> &'t str {
        self.ix.src(fi)
    }

    /// The decorators on a function, as their expressions.
    fn decorators(&self, def: Node<'t>) -> Vec<Node<'t>> {
        def.parent()
            .filter(|p| p.kind() == "decorated_definition")
            .map(|p| named_children(p).into_iter().filter(|d| d.kind() == "decorator").filter_map(|d| named_children(d).into_iter().next()).collect())
            .unwrap_or_default()
    }

    /// The module-level value a name has in a file.
    fn global(&self, fi: usize, name: &str) -> Option<Node<'t>> {
        self.globals[fi].get(name).copied()
    }

    /// Where a router or blueprint named by an expression is defined: (file, variable).
    fn router(&self, fi: usize, n: Node) -> Option<Router> {
        let src = self.src(fi);
        match n.kind() {
            "identifier" => {
                let name = text(n, src);
                if self.global(fi, name).is_some() {
                    return Some((fi, name.to_string()));
                }
                let imp = self.ix.imports[fi].get(name)?;
                imp.files.iter().copied().find(|f| self.global(*f, &imp.name).is_some()).map(|f| (f, imp.name.clone()))
            }
            // `items.router`, where `items` is an imported module.
            "attribute" => {
                let object = n.child_by_field_name("object").filter(|o| o.kind() == "identifier")?;
                let attr = text(n.child_by_field_name("attribute")?, src);
                let imp = self.ix.imports[fi].get(text(object, src))?;
                imp.modules.iter().copied().find(|f| self.global(*f, attr).is_some()).map(|f| (f, attr.to_string()))
            }
            _ => None,
        }
    }

    /// Every prefix a router's routes are served under: its own
    /// (`APIRouter(prefix=)`, `Blueprint(url_prefix=)`) after each mount's.
    fn prefixes(&self, at: &Router, mounts: &[Mount], depth: usize) -> Vec<String> {
        let src = self.src(at.0);
        let own = self
            .global(at.0, &at.1)
            .filter(|v| v.kind() == "call")
            .and_then(|c| keyword(c, "prefix", src).or_else(|| keyword(c, "url_prefix", src)))
            .and_then(|p| string(p, src))
            .unwrap_or_default();
        let parents: Vec<&Mount> = mounts.iter().filter(|m| &m.child == at).collect();
        if parents.is_empty() || depth > 6 {
            return vec![own];
        }
        let mut out = Vec::new();
        for m in parents {
            let mount = m.prefix.as_deref().unwrap_or("");
            let own = if m.replaces && m.prefix.is_some() { "" } else { own.as_str() };
            for p in self.prefixes(&m.parent, mounts, depth + 1) {
                out.push(concat(&[&p, mount, own]));
            }
        }
        out
    }

    /// FastAPI and Flask routes.
    fn routes(&self, flow: &mut Flow) {
        // `app.include_router(items.router, prefix="/api")`, `app.register_blueprint(bp, url_prefix="/x")`
        let mut mounts: Vec<Mount> = Vec::new();
        for (fi, file) in self.ix.files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "call" {
                    return;
                }
                let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "attribute") else { return };
                let method = f.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or("");
                if !matches!(method, "include_router" | "register_blueprint") {
                    return;
                }
                let Some(arg) = n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()) else { return };
                let (Some(child), Some(parent)) = (self.router(fi, arg), f.child_by_field_name("object").and_then(|o| self.router(fi, o))) else {
                    return;
                };
                let prefix = keyword(n, "prefix", src).or_else(|| keyword(n, "url_prefix", src)).and_then(|p| string(p, src));
                mounts.push(Mount { child, parent, prefix, replaces: method == "register_blueprint" });
            });
        }
        for def in &self.defs.all {
            let file = &self.ix.files[def.fi];
            let src = file.text.as_str();
            for d in self.decorators(def.node) {
                let Some(f) = (d.kind() == "call").then(|| d.child_by_field_name("function")).flatten().filter(|f| f.kind() == "attribute") else {
                    continue;
                };
                let method = text(f.child_by_field_name("attribute").unwrap_or(f), src);
                let verbs: Vec<String> = if VERBS.contains(&method) {
                    vec![method.to_ascii_uppercase()]
                } else if matches!(method, "route" | "api_route" | "websocket") {
                    let given: Vec<String> = keyword(d, "methods", src)
                        .map(|l| named_children(l).into_iter().filter_map(|m| string(m, src)).map(|m| m.to_ascii_uppercase()).collect())
                        .unwrap_or_default();
                    if given.is_empty() { vec!["GET".into()] } else { given }
                } else {
                    continue;
                };
                let first = d.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next());
                let Some(path) = first.and_then(|p| string(p, src)).or_else(|| keyword(d, "path", src).and_then(|p| string(p, src))) else {
                    continue;
                };
                let Some(at) = f.child_by_field_name("object").and_then(|o| self.router(def.fi, o)) else { continue };
                let framework = if matches!(method, "route")
                    || self
                        .global(at.0, &at.1)
                        .is_some_and(|v| text(v, self.src(at.0)).contains("Blueprint") || text(v, self.src(at.0)).contains("Flask"))
                {
                    "flask"
                } else {
                    "fastapi"
                };
                let id = fn_id(file, def);
                flow.function(&id, &self.display(def), loc(file, def.node));
                for prefix in self.prefixes(&at, &mounts, 0) {
                    for verb in &verbs {
                        flow.http_route(verb, &join(&prefix, &path), loc(file, d), &id, framework, None);
                    }
                }
            }
        }
    }

    fn display(&self, def: &Def) -> String {
        match def.class {
            Some(c) => format!("{}.{}", self.ix.classes[c].name, def.name),
            None => def.name.clone(),
        }
    }

    /// Django `urlpatterns`, from each root URLconf down through `include()`.
    fn django(&self, flow: &mut Flow) {
        let urlconfs: Vec<usize> = (0..self.ix.files.len()).filter(|&fi| !self.urlpatterns(fi).is_empty()).collect();
        let mut included: Vec<usize> = Vec::new();
        for &fi in &urlconfs {
            for n in self.patterns(fi, &self.urlpatterns(fi)) {
                if let Some(Included::Files(files)) = self.include(fi, n) {
                    included.extend(files);
                }
            }
        }
        for &root in urlconfs.iter().filter(|f| !included.contains(f)) {
            self.urlconf(root, &self.urlpatterns(root), "", flow, 0);
        }
    }

    /// What `urlpatterns` is built from: `urlpatterns = [...] + more`, `urlpatterns += [...]`.
    fn urlpatterns(&self, fi: usize) -> Vec<Node<'t>> {
        let src = self.src(fi);
        named_children(self.ix.files[fi].tree_root())
            .into_iter()
            .filter(|s| s.kind() == "expression_statement")
            .filter_map(|s| named_children(s).into_iter().next())
            .filter(|a| matches!(a.kind(), "assignment" | "augmented_assignment"))
            .filter(|a| a.child_by_field_name("left").is_some_and(|l| text(l, src) == "urlpatterns"))
            .filter_map(|a| a.child_by_field_name("right"))
            .collect()
    }

    /// The `path(...)`/`re_path(...)` entries of pattern lists, through `+`
    /// and module-level list variables.
    fn patterns(&self, fi: usize, lists: &[Node<'t>]) -> Vec<Node<'t>> {
        let src = self.src(fi);
        let mut out = Vec::new();
        let mut todo: Vec<(Node<'t>, usize)> = lists.iter().map(|l| (*l, 0)).collect();
        while let Some((n, depth)) = todo.pop() {
            match n.kind() {
                "list" | "tuple" => out.extend(named_children(n).into_iter().filter(|c| {
                    c.kind() == "call" && c.child_by_field_name("function").is_some_and(|x| matches!(last(text(x, src)), "path" | "re_path" | "url"))
                })),
                "binary_operator" | "parenthesized_expression" => todo.extend(named_children(n).into_iter().map(|c| (c, depth))),
                "identifier" if depth < 4 && text(n, src) != "urlpatterns" => {
                    todo.extend(self.global(fi, text(n, src)).map(|v| (v, depth + 1)));
                }
                _ => {}
            }
        }
        out.sort_by_key(|n| n.start_byte());
        out
    }

    /// What a pattern includes: URLconf modules (`include("app.urls")`,
    /// `include(app.urls)`) or a list (`include(extra)`, `include([...])`).
    fn include(&self, fi: usize, pattern: Node<'t>) -> Option<Included<'t>> {
        let src = self.src(fi);
        let view = named_children(pattern.child_by_field_name("arguments")?).into_iter().filter(|a| a.kind() != "keyword_argument").nth(1)?;
        if view.kind() != "call" || view.child_by_field_name("function").is_none_or(|x| last(text(x, src)) != "include") {
            return None;
        }
        let mut target = named_children(view.child_by_field_name("arguments")?).into_iter().next()?;
        // `include((patterns, "app_name"))`
        if target.kind() == "tuple" {
            target = named_children(target).into_iter().next()?;
        }
        if target.kind() == "list" {
            return Some(Included::List(target));
        }
        if target.kind() == "identifier" {
            if let Some(list) = self.global(fi, text(target, src)) {
                return Some(Included::List(list));
            }
            // `from . import child_urls as child` … `include(child)`
            if let Some(imp) = self.ix.imports[fi].get(text(target, src)).filter(|i| !i.modules.is_empty()) {
                return Some(Included::Files(imp.modules.clone()));
            }
        }
        let module = string(target, src).unwrap_or_else(|| text(target, src).to_string());
        let want = module.replace('.', "/");
        let found = (0..self.ix.files.len())
            .filter(|&f| {
                let path = self.ix.files[f].rel.trim_end_matches(".py");
                path == want || path.ends_with(&format!("/{want}"))
            })
            .collect();
        Some(Included::Files(found))
    }

    /// A route string: a literal, a module-level string, or an f-string of those.
    fn route(&self, fi: usize, n: Node) -> Option<String> {
        let src = self.src(fi);
        match n.kind() {
            "string" => {
                let mut out = String::new();
                for c in named_children(n) {
                    match c.kind() {
                        "string_content" => out.push_str(text(c, src)),
                        "interpolation" => {
                            let e = named_children(c).into_iter().next().filter(|e| e.kind() == "identifier")?;
                            out.push_str(&self.global(fi, text(e, src)).and_then(|v| string(v, src))?);
                        }
                        _ => {}
                    }
                }
                Some(out)
            }
            "identifier" => self.global(fi, text(n, src)).and_then(|v| string(v, src)),
            _ => None,
        }
    }

    fn urlconf(&self, fi: usize, lists: &[Node<'t>], prefix: &str, flow: &mut Flow, depth: usize) {
        if depth > 6 {
            return;
        }
        for n in self.patterns(fi, lists) {
            let args: Vec<Node> = n
                .child_by_field_name("arguments")
                .map(named_children)
                .unwrap_or_default()
                .into_iter()
                .filter(|a| a.kind() != "keyword_argument")
                .collect();
            let (Some(route), Some(view)) = (args.first().and_then(|r| self.route(fi, *r)), args.get(1)) else { continue };
            let path = join(prefix, &route);
            match self.include(fi, n) {
                Some(Included::Files(files)) => {
                    for f in files {
                        self.urlconf(f, &self.urlpatterns(f), &path, flow, depth + 1);
                    }
                }
                Some(Included::List(list)) => self.urlconf(fi, &[list], &path, flow, depth + 1),
                None => {
                    for (verb, def) in self.views(fi, *view) {
                        let file = &self.ix.files[def.fi];
                        let id = fn_id(file, def);
                        flow.function(&id, &self.display(def), loc(file, def.node));
                        flow.http_route(&verb, &path, loc(&self.ix.files[fi], n), &id, "django", None);
                    }
                }
            }
        }
    }

    /// The functions a Django view serves: a function (`views.detail`), or a
    /// class's `get`/`post`/... methods (`OrderView.as_view()`).
    fn views(&self, fi: usize, view: Node) -> Vec<(String, &Def<'t>)> {
        let src = self.src(fi);
        if view.kind() == "call" {
            let Some(f) = view.child_by_field_name("function").filter(|f| f.kind() == "attribute") else { return vec![] };
            if f.child_by_field_name("attribute").is_none_or(|a| text(a, src) != "as_view") {
                return vec![];
            }
            let Some(class) = f.child_by_field_name("object").and_then(|o| self.ix.class(text(o, src), fi)) else { return vec![] };
            let family: Vec<usize> = self.ix.family(class).iter().filter_map(|n| self.ix.class(n, self.ix.classes[class].fi)).collect();
            let mut out = Vec::new();
            for verb in VERBS {
                if let Some(&d) = family.iter().find_map(|c| self.defs.methods.get(&(*c, verb.to_string()))) {
                    out.push((verb.to_ascii_uppercase(), &self.defs.all[d]));
                }
            }
            return out;
        }
        self.function(fi, view).map(|d| vec![("*".to_string(), d)]).unwrap_or_default()
    }

    /// The module-level function an expression names: `fn`, an imported `fn`, or `module.fn`.
    fn function(&self, fi: usize, n: Node) -> Option<&Def<'t>> {
        let src = self.src(fi);
        let at = |f: usize, name: &str| self.defs.top.get(&(f, name.to_string())).map(|&d| &self.defs.all[d]);
        match n.kind() {
            "identifier" => {
                let name = text(n, src);
                at(fi, name).or_else(|| {
                    let imp = self.ix.imports[fi].get(name)?;
                    imp.files.iter().find_map(|f| at(*f, &imp.name))
                })
            }
            "attribute" => {
                let object = n.child_by_field_name("object").filter(|o| o.kind() == "identifier")?;
                let attr = text(n.child_by_field_name("attribute")?, src);
                let imp = self.ix.imports[fi].get(text(object, src))?;
                imp.modules.iter().find_map(|f| at(*f, attr))
            }
            _ => None,
        }
    }

    /// Celery tasks and scheduled jobs; returns each task's function index and queue name.
    fn tasks(&self, flow: &mut Flow) -> HashMap<usize, String> {
        let mut tasks = HashMap::new();
        for (i, def) in self.defs.all.iter().enumerate() {
            let file = &self.ix.files[def.fi];
            let src = file.text.as_str();
            for d in self.decorators(def.node) {
                let (head, call) = if d.kind() == "call" { (d.child_by_field_name("function"), Some(d)) } else { (Some(d), None) };
                let Some(head) = head else { continue };
                let what = last(text(head, src));
                let id = fn_id(file, def);
                if matches!(what, "task" | "shared_task") {
                    let module = file.rel.trim_end_matches(".py").replace('/', ".");
                    let name =
                        call.and_then(|c| keyword(c, "name", src)).and_then(|n| string(n, src)).unwrap_or_else(|| format!("{module}.{}", def.name));
                    flow.function(&id, &self.display(def), loc(file, def.node));
                    let attrs = BTreeMap::from([("topic".into(), json!(name)), ("framework".into(), json!("celery"))]);
                    flow.endpoint("topic", &name, format!("task {name}"), loc(file, d), attrs, &id);
                    tasks.insert(i, name);
                } else if what == "scheduled_job" {
                    let when = call
                        .and_then(|c| c.child_by_field_name("arguments"))
                        .map(|a| one_line(text(a, src).trim_matches(|c| c == '(' || c == ')'), 60))
                        .unwrap_or_else(|| "on a schedule".into());
                    flow.function(&id, &self.display(def), loc(file, def.node));
                    let key = self.display(def);
                    let attrs = BTreeMap::from([("schedule".into(), json!(when))]);
                    flow.endpoint("schedule", &key, format!("{key} ({when})"), loc(file, d), attrs, &id);
                }
            }
        }
        // Celery beat: `{"name": {"task": "app.tasks.sweep", "schedule": ...}}`
        for (fi, file) in self.ix.files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                if n.kind() != "dictionary" {
                    return;
                }
                let mut task = None;
                let mut when = None;
                for pair in named_children(n).into_iter().filter(|p| p.kind() == "pair") {
                    let (Some(k), Some(v)) = (pair.child_by_field_name("key"), pair.child_by_field_name("value")) else { continue };
                    match string(k, src).as_deref() {
                        Some("task") => task = string(v, src),
                        Some("schedule") => when = Some(one_line(text(v, src), 60)),
                        _ => {}
                    }
                }
                let (Some(task), Some(when)) = (task, when) else { return };
                let Some((&d, _)) = tasks.iter().find(|(_, name)| **name == task) else { return };
                let def = &self.defs.all[d];
                let id = fn_id(&self.ix.files[def.fi], def);
                let attrs = BTreeMap::from([("schedule".into(), json!(when))]);
                flow.endpoint("schedule", &task, format!("{task} ({when})"), loc(&self.ix.files[fi], n), attrs, &id);
            });
        }
        tasks
    }

    /// The class of a receiver: `self`, a local made from a class, or an annotated parameter.
    fn class_of(&self, fi: usize, object: Node, func: Node, locals: &Locals<'t>) -> Option<usize> {
        let src = self.src(fi);
        if object.kind() != "identifier" {
            return None;
        }
        let name = text(object, src);
        if name == "self" || name == "cls" {
            return enclosing(func, "class_definition").and_then(|c| self.ix.class(name_of(c, src), fi));
        }
        if name.starts_with(|c: char| c.is_ascii_uppercase()) {
            return self.ix.class(name, fi);
        }
        if let Some(local) = self.local(fi, locals, name, object.start_byte()) {
            return local;
        }
        for p in func.child_by_field_name("parameters").map(named_children).unwrap_or_default() {
            let (pname, ty) = match p.kind() {
                "typed_parameter" => (named_children(p).into_iter().find(|c| c.kind() == "identifier"), p.child_by_field_name("type")),
                "typed_default_parameter" => (p.child_by_field_name("name"), p.child_by_field_name("type")),
                _ => continue,
            };
            if pname.is_some_and(|v| text(v, src) == name)
                && let Some(t) = ty
            {
                // `service: Service = Depends()`, `repo: "Repo"`, `Annotated[Service, Depends()]`, `Check | None`
                let t = text(t, src).trim_matches(|c| c == '"' || c == '\'');
                let t = t.strip_prefix("Annotated[").map(|x| x.split(',').next().unwrap_or("")).unwrap_or(t);
                let t = t.strip_prefix("Optional[").map(|x| x.trim_end_matches(']')).unwrap_or(t);
                if let Some(c) = t.split('|').map(str::trim).find(|x| *x != "None").and_then(|x| self.ix.class(x, fi)) {
                    return Some(c);
                }
            }
        }
        None
    }

    /// The class a local holds at a call: its last binding before the call in
    /// the function's own scope (`check = Check(...)`, `Check.objects.get(...)`,
    /// `get_object_or_404(Check, ...)`, `for check in Check.objects.all()`).
    /// `None` inside means the name is bound to something else.
    fn local(&self, fi: usize, locals: &Locals<'t>, name: &str, at: usize) -> Option<Option<usize>> {
        let (_, value, many) = locals.get(name)?.iter().rev().find(|(from, _, _)| *from <= at)?;
        Some(self.made(fi, *value, *many))
    }

    /// The model class an expression makes or loads: `Check(...)` (not for a
    /// loop), `Check.objects.get(...)`, `get_object_or_404(Check, ...)`.
    fn made(&self, fi: usize, n: Node, many: bool) -> Option<usize> {
        let src = self.src(fi);
        let n = if n.kind() == "await" { named_children(n).into_iter().next()? } else { n };
        if n.kind() != "call" {
            return None;
        }
        let f = n.child_by_field_name("function")?;
        match f.kind() {
            "identifier" if !many => match text(f, src) {
                "get_object_or_404" | "aget_object_or_404" => named_children(n.child_by_field_name("arguments")?)
                    .into_iter()
                    .next()
                    .filter(|a| a.kind() == "identifier")
                    .and_then(|a| self.ix.class(text(a, src), fi)),
                name => self.ix.class(name, fi),
            },
            "attribute" => {
                // The root of `Check.objects.filter(...).select_related(...).first()`
                let mut root = f;
                let mut managed = false;
                while let Some(o) = root.child_by_field_name("object") {
                    if root.child_by_field_name("attribute").is_some_and(|a| text(a, src) == "objects") {
                        managed = true;
                    }
                    root = if o.kind() == "call" { o.child_by_field_name("function")? } else { o };
                }
                (managed && root.kind() == "identifier").then(|| self.ix.class(text(root, src), fi)).flatten()
            }
            _ => None,
        }
    }

    /// The project class a value is named after: `workflow_state` or
    /// `self.workflow_state` → `WorkflowState`.
    ///
    /// Only a name nothing else explains: a local last bound to a literal or a
    /// builtin container (`data = {}`) is not a project object, and an
    /// attribute counts only directly on `self` or `cls`.
    fn named_like(&self, fi: usize, object: Node, locals: &Locals<'t>) -> Option<usize> {
        let src = self.src(fi);
        let name = match object.kind() {
            "identifier" => {
                let name = text(object, src);
                let bound = locals.get(name).and_then(|b| b.iter().rev().find(|(from, _, _)| *from <= object.start_byte()));
                if bound.is_some_and(|(_, value, many)| !many && builtin(*value, src)) {
                    return None;
                }
                name
            }
            "attribute" => {
                let owner = object.child_by_field_name("object")?;
                if !matches!(text(owner, src), "self" | "cls") {
                    return None;
                }
                text(object.child_by_field_name("attribute")?, src)
            }
            _ => return None,
        };
        let name = name.trim_start_matches('_');
        if matches!(name, "self" | "cls") || !name.contains(|c: char| c.is_ascii_lowercase()) {
            return None;
        }
        let class: String = name
            .split('_')
            .flat_map(|w| {
                let mut c = w.chars();
                c.next().map(|f| f.to_uppercase().chain(c)).into_iter().flatten()
            })
            .collect();
        self.ix.class(&class, fi)
    }

    /// A method of a class or its ancestors.
    fn method(&self, class: usize, name: &str) -> Option<&Def<'t>> {
        let fi = self.ix.classes[class].fi;
        self.ix
            .family(class)
            .iter()
            .filter_map(|n| self.ix.class(n, fi))
            .find_map(|c| self.defs.methods.get(&(c, name.to_string())))
            .map(|&d| &self.defs.all[d])
    }

    /// Calls between project functions, and calls that queue a Celery task.
    fn calls(&self, tasks: &HashMap<usize, String>, flow: &mut Flow) {
        for caller in &self.defs.all {
            let fi = caller.fi;
            let file = &self.ix.files[fi];
            let src = file.text.as_str();
            let from = fn_id(file, caller);
            let locals = locals(caller.node, src);
            walk(caller.node, &mut |n| {
                if n.kind() != "call" || enclosing(n, "function_definition").is_none_or(|f| f.id() != caller.node.id()) {
                    return;
                }
                let Some(f) = n.child_by_field_name("function") else { return };
                // `task.delay(...)`, `task.apply_async(...)`, `app.send_task("name")`
                if f.kind() == "attribute" {
                    let method = f.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or("");
                    let object = f.child_by_field_name("object");
                    let queued = match method {
                        // `.s()`/`.si()` only build a signature; it may never be sent.
                        "delay" | "apply_async" => object
                            .and_then(|o| self.function(fi, o))
                            .and_then(|d| self.defs.all.iter().position(|x| std::ptr::eq(x, d)))
                            .and_then(|i| tasks.get(&i).cloned()),
                        "send_task" => {
                            n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().next()).and_then(|a| string(a, src))
                        }
                        _ => None,
                    };
                    if let Some(task) = queued {
                        flow.function(&from, &self.display(caller), loc(file, caller.node));
                        flow.request(
                            &from,
                            &format!("endpoint:topic:{task}"),
                            loc(file, n),
                            "celery",
                            one_line(text(n, src), 100),
                            (Confidence::High, "queues the Celery task"),
                        );
                        return;
                    }
                }
                let positional = |i: usize| {
                    n.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().filter(|x| x.kind() != "keyword_argument").nth(i))
                };
                let method = f.child_by_field_name("attribute").map(|a| text(a, src)).unwrap_or("");
                // A function handed off to run later: `background_tasks.add_task(fn, ...)`,
                // `pool.submit(fn)`, `loop.run_in_executor(None, fn)`, `Thread(target=fn)`.
                let handed = match (f.kind(), method) {
                    ("attribute", "add_task" | "submit") => positional(0),
                    ("attribute", "run_in_executor") => positional(1),
                    _ => keyword(n, "target", src).filter(|_| last(text(f, src)) == "Thread"),
                };
                let sure = |t| (t, Confidence::High, "calls this function");
                let (target, confidence, why) = match (f.kind(), handed) {
                    (_, Some(h)) => (self.function(fi, h), Confidence::High, "runs this function in the background"),
                    ("identifier", _) => match self.ix.class(text(f, src), fi) {
                        Some(c) => sure(self.method(c, "__init__")),
                        None => sure(self.function(fi, f)),
                    },
                    ("attribute", _) => {
                        let object = f.child_by_field_name("object");
                        match object.and_then(|o| self.class_of(fi, o, caller.node, &locals)) {
                            Some(c) => sure(self.method(c, method)),
                            None => match self.function(fi, f) {
                                Some(d) => sure(Some(d)),
                                // `self.workflow_state.cancel()`: the receiver's type is unknown, but
                                // Python names a value after its class.
                                None => (
                                    object.and_then(|o| self.named_like(fi, o, &locals)).and_then(|c| self.method(c, method)),
                                    Confidence::Medium,
                                    "calls this method on a value named after its class",
                                ),
                            },
                        }
                    }
                    _ => (None, Confidence::High, ""),
                };
                let Some(target) = target else { return };
                let to = fn_id(&self.ix.files[target.fi], target);
                if to == from {
                    return;
                }
                flow.function(&from, &self.display(caller), loc(file, caller.node));
                flow.function(&to, &self.display(target), loc(&self.ix.files[target.fi], target.node));
                flow.call(&from, &to, loc(file, n), confidence, why);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::normalize;

    #[test]
    fn paths_use_colon_parameters() {
        assert_eq!(normalize("/items/{item_id}"), "/items/:item_id");
        assert_eq!(normalize("/items/{path:path}"), "/items/:path");
        assert_eq!(normalize("/users/<int:user_id>/"), "/users/:user_id");
        assert_eq!(normalize("orders/<slug>/pay/"), "/orders/:slug/pay");
        assert_eq!(normalize("^jobs/(?P<pk>[0-9]+)/$"), "/jobs/:pk");
        assert_eq!(normalize(""), "/");
    }
}
