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

/// The routes of every module whose settings turn an Elide API on and give it a path. `calls`
/// are the requests clients make: (method, URL).
pub(super) fn routes<'f>(
    files: &'f [SourceFile],
    resources: &[TextFile],
    classes: &[Class],
    consts: &Constants,
    calls: &BTreeSet<(String, String)>,
) -> Vec<Route<'f>> {
    let mut out = Vec::new();
    let modules: BTreeSet<Option<&str>> = files.iter().filter(|f| f.text.contains("Include")).map(|f| service(&f.rel)).collect();
    for module in modules {
        let settings = settings(resources, module);
        let on = |api: &str| settings.get(&format!("elide.{api}.enabled")).is_some_and(|v| v.0 == "true");
        let path = |api: &str| settings.get(&format!("elide.{api}.path")).filter(|_| on(api));
        let mut add = |verb, path: String, at: &Location, base| out.push(Route { verb, path, at: at.clone(), module, base });
        let own = |c: &Class| service(&files[c.file].rel) == module;
        let models = models(files, classes, consts, own);
        if models.is_empty() {
            continue;
        }
        if let Some((path, at)) = path("graphql") {
            add("POST", format!("/{}", path.trim_matches('/')), at, 0);
        }
        let Some((base, at)) = path("jsonapi") else { continue };
        let base: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
        let under = |rest: &str| base.iter().map(|b| format!("/{b}")).collect::<String>() + rest;
        for m in models.values().filter(|m| m.root) {
            let (all, one) = (format!("/{}", m.name), format!("/{0}/:{0}Id", m.name));
            for (verb, path) in [("GET", &all), ("POST", &all), ("GET", &one), ("PATCH", &one), ("DELETE", &one)] {
                add(verb, under(path), &m.at, base.len());
            }
        }
        // Elide 7, which moved to `jakarta.persistence`, takes several changes in one request.
        if modern(files, module) {
            add("POST", under("/operations"), at, base.len());
        }
        for (method, url) in calls {
            let Some(path) = links::own_path(url) else { continue };
            let inside = path.len() >= base.len() && path.iter().zip(&base).all(|(p, b)| p == b);
            let rest = match inside {
                true => &path[base.len()..],
                // The unknown start of the URL (`{?}/organization`) may hold the API's path.
                false if url.starts_with('{') => &path[..],
                false => continue,
            };
            if let Some((verb, path, m)) = walk(&models, rest, method) {
                add(verb, under(&path), &m.at, base.len());
            }
        }
    }
    out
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

/// The models among the module's `own` classes, by class.
fn models(files: &[SourceFile], classes: &[Class], consts: &Constants, own: impl Fn(&Class) -> bool) -> BTreeMap<usize, Model> {
    let named: Vec<(&str, &str)> = classes.iter().map(|c| (c.package.as_str(), c.name.as_str())).collect();
    let mut out = BTreeMap::new();
    for (i, class) in classes.iter().enumerate().filter(|(_, c)| own(c) && files[c.file].text.contains("@Include")) {
        let file = &files[class.file];
        let src = file.text.as_str();
        let Some(decl) = declaration(file, class) else { continue };
        let marks = annotations(decl, src);
        let given = |mark: &str| marks.iter().find(|(n, _)| n == mark).map(|(_, a)| *a);
        let Some(include) = given("Include") else { continue };
        if !src.contains("elide.annotation") || given("Exclude").is_some() {
            continue;
        }
        let value = |args: Option<Node>, key: &str| arguments(args, &[key], src).first().and_then(|v| consts.value(class.file, *v));
        let name = value(include, "name")
            .or_else(|| value(include, "type"))
            .or_else(|| given("Entity").and_then(|a| value(a, "name")))
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| uncapitalized(&class.name));
        // Before Elide 6 a model was a root only when it said so.
        let root = match arguments(include, &["rootLevel"], src).first() {
            Some(v) => text(*v, src) == "true",
            None => src.contains("import jakarta.persistence"),
        };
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
