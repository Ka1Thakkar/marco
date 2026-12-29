//! Elide (`com.yahoo.elide`) serves a JSON:API made from annotated models:
//! `@Include class Organization { @OneToMany List<Workspace> workspace; }` gives
//! `/organization`, `/organization/{id}`, `/organization/{id}/workspace` and so
//! on, as deep as the relations go. The routes of root models are always listed.
//! There is no end to the ones below them, so those are listed when a client
//! calls them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use marco_graph::Location;
use tree_sitter::Node;

use super::constants::Constants;
use super::domains::package_of;
use super::flow::{Class, body_members, declaration, service};
use super::{annotations, arguments, resolve};
use crate::config;
use crate::links;
use crate::source::{SourceFile, TextFile};
use crate::syntax::{loc, named_children, text};

/// A route an Elide API serves.
#[derive(Clone)]
pub(super) struct Route<'f> {
    pub verb: &'static str,
    pub path: String,
    pub at: Location,
    pub module: Option<&'f str>,
    /// How many segments of the path are the API's own (`/api/v1`).
    pub base: usize,
}

struct Model {
    name: String,
    root: bool,
    /// Relation → (class, whether to many).
    relations: HashMap<String, (usize, bool)>,
    at: Location,
}

const TO_MANY: [&str; 3] = ["OneToMany", "ManyToMany", "ToMany"];
const TO_ONE: [&str; 3] = ["ManyToOne", "OneToOne", "ToOne"];

/// The Elide API of one module.
struct Api<'f> {
    module: Option<&'f str>,
    /// The path it is served at, and the setting that says so.
    path: Vec<String>,
    at: Location,
    models: BTreeMap<usize, Model>,
}

/// The Elide APIs of the workspace, and where GraphQL is served.
pub(super) struct Apis<'f> {
    json: Vec<Api<'f>>,
    graphql: Vec<Route<'f>>,
}

impl<'f> Apis<'f> {
    /// The APIs of every module whose settings turn one on and give it a path.
    pub fn new(files: &'f [SourceFile], resources: &[TextFile], classes: &[Class], consts: &Constants) -> Self {
        let mut out = Apis { json: Vec::new(), graphql: Vec::new() };
        let modules: BTreeSet<Option<&str>> = files.iter().filter(|f| f.text.contains("@Include")).map(|f| service(&f.rel)).collect();
        for module in modules {
            let mut settings = settings(resources, module);
            let mut path = |api: &str| {
                let on = settings.get(&format!("elide.{api}.enabled")).is_some_and(|v| v.0 == "true");
                settings.remove(&format!("elide.{api}.path")).filter(|_| on)
            };
            let (json, graphql) = (path("jsonapi"), path("graphql"));
            if json.is_none() && graphql.is_none() {
                continue;
            }
            let models = models(files, classes, consts, module);
            if models.is_empty() {
                continue;
            }
            out.graphql.extend(graphql.map(|(p, at)| Route { verb: "POST", path: format!("/{}", p.trim_matches('/')), at, module, base: 0 }));
            if let Some((p, at)) = json {
                out.json.push(Api { module, path: p.split('/').filter(|p| !p.is_empty()).map(String::from).collect(), at, models });
            }
        }
        out
    }

    /// The modules that serve one.
    pub fn modules(&self) -> impl Iterator<Item = Option<&'f str>> {
        self.json.iter().map(|a| a.module).chain(self.graphql.iter().map(|r| r.module))
    }

    /// The routes that are there whoever calls them.
    pub fn roots(&self, files: &[SourceFile]) -> Vec<Route<'f>> {
        let mut out = self.graphql.clone();
        for api in &self.json {
            for m in api.models.values().filter(|m| m.root) {
                let (all, one) = (format!("/{}", m.name), format!("/{0}/:{0}Id", m.name));
                for (verb, path) in [("GET", &all), ("POST", &all), ("GET", &one), ("PATCH", &one), ("DELETE", &one)] {
                    out.push(api.route(verb, path, &m.at));
                }
            }
            // Elide 7, which moved to `jakarta.persistence`, takes several changes in one request.
            if modern(files, api.module) {
                out.push(api.route("POST", "/operations", &api.at));
            }
        }
        out
    }

    /// The routes below them that clients call. `calls` are (method, URL).
    pub fn called(&self, calls: &BTreeSet<(String, String)>) -> Vec<Route<'f>> {
        let mut out = Vec::new();
        for (method, url) in calls {
            let Some(path) = links::own_path(url) else { continue };
            for api in &self.json {
                let rest = match path.strip_prefix(api.path.as_slice()) {
                    Some(rest) => rest,
                    // The unknown start of the URL (`{?}/organization`) may hold the API's path.
                    None if url.starts_with('{') => &path[..],
                    None => continue,
                };
                out.extend(walk(&api.models, rest, method).map(|(verb, path, m)| api.route(verb, &path, &m.at)));
            }
        }
        out
    }
}

impl<'f> Api<'f> {
    fn route(&self, verb: &'static str, path: &str, at: &Location) -> Route<'f> {
        let own: String = self.path.iter().map(|p| format!("/{p}")).collect();
        Route { verb, path: own + path, at: at.clone(), module: self.module, base: self.path.len() }
    }
}

/// The module's own `elide.*` settings that hold in every profile: name without
/// dashes, in lower case → value and where it is set.
fn settings(resources: &[TextFile], module: Option<&str>) -> BTreeMap<String, (String, Location)> {
    let mut out = BTreeMap::new();
    for r in resources.iter().filter(|r| service(&r.rel) == module && r.text.contains("elide")) {
        for p in config::spring_properties(&r.rel, &r.text) {
            let key = p.key.replace('-', "").to_ascii_lowercase();
            if key.starts_with("elide.") && p.profile.is_empty() && !p.value.contains("${") {
                out.entry(key).or_insert((p.value, Location { file: r.rel.clone(), line: p.line, column: 1 }));
            }
        }
    }
    out
}

fn modern(files: &[SourceFile], module: Option<&str>) -> bool {
    files.iter().any(|f| service(&f.rel) == module && f.text.contains("import jakarta.persistence"))
}

/// The models among the module's classes, by class. One of a version of its own
/// (`@ApiVersion`) is served to clients that ask for it, and one in a package with
/// marks of its own (`package-info.java`) goes by another name: both are left out.
fn models(files: &[SourceFile], classes: &[Class], consts: &Constants, module: Option<&str>) -> BTreeMap<usize, Model> {
    let within = || files.iter().filter(|f| service(&f.rel) == module);
    let marked: Vec<String> = within()
        .filter(|f| f.rel.ends_with("package-info.java") && ["@Include", "@Exclude", "@ApiVersion"].iter().any(|m| f.text.contains(m)))
        .map(package_of)
        .collect();
    let plain = |p: &str| !marked.iter().any(|m| p.strip_prefix(m.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')));
    let own = |c: &Class| service(&files[c.file].rel) == module && plain(&c.package);
    let named: Vec<(&str, &str)> = classes.iter().map(|c| (c.package.as_str(), c.name.as_str())).collect();
    let mut out = BTreeMap::new();
    let root_level = |include: Option<Node>, src: &str| arguments(include, &["rootLevel"], src).first().map(|v| text(*v, src) == "true");
    // A model is a root unless it says not. In Elide 4 it had to say so: a model that does, in
    // a module from before `jakarta.persistence`, may be from then.
    let says_so = |c: &Class| {
        let src = files[c.file].text.as_str();
        let marks = declaration(&files[c.file], c).map(|d| annotations(d, src)).unwrap_or_default();
        marks.iter().any(|(n, a)| n == "Include" && root_level(*a, src) == Some(true))
    };
    let by_default = modern(files, module) || !classes.iter().any(|c| own(c) && files[c.file].text.contains("rootLevel") && says_so(c));
    for (i, class) in classes.iter().enumerate().filter(|(_, c)| own(c) && files[c.file].text.contains("@Include")) {
        let file = &files[class.file];
        let src = file.text.as_str();
        let Some(decl) = declaration(file, class) else { continue };
        let marks = annotations(decl, src);
        let given = |mark: &str| marks.iter().find(|(n, _)| n == mark).map(|(_, a)| *a);
        let Some(include) = given("Include") else { continue };
        if !src.contains("elide.annotation") || given("Exclude").is_some() || given("ApiVersion").is_some() {
            continue;
        }
        let value = |args: Option<Node>, key: &str| arguments(args, &[key], src).first().and_then(|v| consts.value(class.file, *v));
        let name = value(include, "name")
            .or_else(|| value(include, "type"))
            .or_else(|| given("Entity").and_then(|a| value(a, "name")))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| uncapitalized(&class.name));
        let root = root_level(include, src).unwrap_or(by_default);
        let mut relations = HashMap::new();
        let mut next = Some(i);
        let mut seen = BTreeSet::new();
        // A base class (`@MappedSuperclass`) gives its relations too.
        while let Some(c) = next.filter(|c| seen.insert(*c)) {
            let class = &classes[c];
            let file = &files[class.file];
            for (relation, ty, many) in declaration(file, class).into_iter().flat_map(|d| fields(d, &file.text)) {
                if let Some(to) = resolve(&named, file, &package_of(file), &ty) {
                    relations.entry(relation).or_insert((to, many));
                }
            }
            next = class.supers.iter().filter_map(|s| resolve(&named, file, &package_of(file), s)).find(|s| !classes[*s].interface);
        }
        out.insert(i, Model { name, root, relations, at: loc(file, decl) });
    }
    out
}

/// The relations a class declares, on fields or getters: name, model, whether to many.
fn fields(decl: Node, src: &str) -> Vec<(String, String, bool)> {
    let mut out = Vec::new();
    for m in body_members(decl) {
        let marks = annotations(m, src);
        let is = |names: &[&str]| marks.iter().any(|(n, _)| names.contains(&n.as_str()));
        if is(&["Exclude"]) || !(is(&TO_MANY) || is(&TO_ONE)) {
            continue;
        }
        let Some(ty) = m.child_by_field_name("type").map(|t| text(t, src)) else { continue };
        let ty = ty.split_once('<').map_or(ty, |(_, inner)| inner.trim_end_matches('>')).trim().to_string();
        let names: Vec<String> = match m.kind() {
            "field_declaration" => named_children(m)
                .into_iter()
                .filter(|d| d.kind() == "variable_declarator")
                .filter_map(|d| d.child_by_field_name("name"))
                .map(|n| text(n, src).to_string())
                .collect(),
            "method_declaration" => {
                m.child_by_field_name("name").and_then(|n| text(n, src).strip_prefix("get")).map(uncapitalized).into_iter().collect()
            }
            _ => continue,
        };
        out.extend(names.into_iter().map(|n| (n, ty.clone(), is(&TO_MANY))));
    }
    out
}

fn uncapitalized(name: &str) -> String {
    let mut chars = name.chars();
    chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default()
}

/// The route a client's path is, when the models lead there and it takes the method:
/// `/organization/{orgId}/workspace` → `/organization/:organizationId/workspace`.
fn walk<'m>(models: &'m BTreeMap<usize, Model>, path: &[String], method: &str) -> Option<(&'static str, String, &'m Model)> {
    // `workspace{query}`: an unknown value after the last word is a query.
    let word = |i: usize| {
        let p = path.get(i)?;
        let known = p.split('{').next().unwrap_or(p);
        (known == p || (i + 1 == path.len() && p.ends_with('}'))).then_some(known).filter(|w| !w.is_empty())
    };
    let first = word(0)?;
    let mut model = models.values().find(|m| m.root && m.name == first)?;
    let mut route = format!("/{first}");
    let mut i = 1;
    let mut verbs: &[&str] = &["GET", "POST"];
    while i < path.len() {
        // An id: an unknown value or one with digits, not another word.
        if !path[i].contains(|c: char| c == '{' || c.is_ascii_digit()) {
            return None;
        }
        route.push_str(&format!("/:{}Id", model.name));
        verbs = &["GET", "PATCH", "DELETE"];
        i += 1;
        if i == path.len() {
            break;
        }
        let link = word(i) == Some("relationships");
        if link {
            route.push_str("/relationships");
            i += 1;
        }
        let relation = word(i)?;
        let (to, many) = model.relations.get(relation)?;
        model = models.get(to)?;
        route.push_str(&format!("/{relation}"));
        i += 1;
        if link {
            verbs = if *many { &["GET", "POST", "PATCH", "DELETE"] } else { &["GET", "PATCH"] };
            // Nothing is below the link itself.
            if i < path.len() {
                return None;
            }
        } else {
            verbs = &["GET", "POST"];
        }
    }
    let verb = verbs.iter().find(|v| **v == method)?;
    Some((verb, route, model))
}
