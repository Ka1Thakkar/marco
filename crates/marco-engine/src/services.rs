//! Services: the deployable units of a workspace and how they find each other.
//!
//! A service is a docker-compose service, a folder with a Dockerfile, a Helm
//! chart, a Kubernetes workload, or (when nothing else covers it) a folder with a
//! package manifest.
//! Each has the folder its code is in, the host names other services reach it
//! by (compose service name, `container_name`, `hostname`, network aliases,
//! chart names), the ports it publishes on the host, and its environment
//! (compose `environment` and `env_file`, Helm values, `.env` files in its
//! folder, Dockerfile `ENV`), every value with the line that sets it.
//!
//! Client code names a URL through a placeholder (`{env:PRODUCT_URL}`); the
//! service the code runs in says what that variable is set to, and the host in
//! the value says which service is called. Nothing is run and nothing is
//! guessed beyond what the files say.

mod ingress;
mod kubernetes;
mod proxy;
pub(crate) mod zuul;

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, Edge, EdgeKind, Graph, Location, Node as GraphNode, NodeKind, Provenance, Source};
use serde_json::json;

use crate::config::{self, ConfigFile, Kind, Yaml, dir, join};

/// A value set for a variable, and where.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Setting {
    pub value: String,
    pub at: Location,
}

#[derive(Debug)]
pub(crate) struct Service {
    pub name: String,
    /// The folder the service's code is in (`""` is the workspace root);
    /// `None` for a service that only runs an image.
    pub root: Option<String>,
    /// What declared it: `compose`, `dockerfile`, `helm`, `kubernetes`, `package`, or `proxy`
    /// for a server only its configuration file shows.
    pub source: &'static str,
    pub image: Option<String>,
    pub hosts: BTreeSet<String>,
    /// Ports published on the host machine (`8001:8000` publishes 8001).
    pub ports: BTreeSet<u16>,
    /// Variable → values, the most specific first.
    pub env: BTreeMap<String, Vec<Setting>>,
    /// Spring Boot property → values, the file for every profile first.
    pub props: BTreeMap<String, Vec<Setting>>,
    /// Is `spring.cloud.config.enabled` set for every profile, not only some?
    pub config_switch: bool,
    /// Does its start command set a property that says how it is found or routes?
    pub started_with: bool,
    /// The image its Dockerfile builds on (`FROM`), for a service built from one.
    pub from: Option<String>,
    /// Compose services it `depends_on`, and where.
    pub depends: Vec<(String, Location)>,
    /// The folders of the compose files that declare it, and whether they build it.
    pub projects: BTreeMap<String, bool>,
    /// The projects (folders) whose Kubernetes manifests deploy it.
    pub clusters: BTreeSet<String>,
    /// The namespaces those say it is in; `None` is one that says none.
    pub namespaces: BTreeSet<Option<String>>,
    /// Compose services its older `links` name, and where.
    pub links: Vec<(String, Location)>,
    /// Workspace files and folders compose mounts, and where in the container.
    pub mounts: Vec<(String, String)>,
    /// The Dockerfiles it is built from.
    pub dockerfiles: Vec<String>,
    /// Does it share the host's network (`network_mode: host`)?
    pub host_network: bool,
    pub at: Location,
}

impl Service {
    fn new(name: String, source: &'static str, at: Location) -> Service {
        Service {
            name,
            root: None,
            source,
            image: None,
            hosts: BTreeSet::new(),
            ports: BTreeSet::new(),
            env: BTreeMap::new(),
            props: BTreeMap::new(),
            config_switch: false,
            started_with: false,
            from: None,
            depends: Vec::new(),
            projects: BTreeMap::new(),
            clusters: BTreeSet::new(),
            namespaces: BTreeSet::new(),
            links: Vec::new(),
            mounts: Vec::new(),
            dockerfiles: Vec::new(),
            host_network: false,
            at,
        }
    }

    pub fn id(&self) -> String {
        format!("service:{}", self.name)
    }

    fn set(&mut self, key: &str, value: String, at: Location) {
        let values = self.env.entry(key.to_string()).or_default();
        if !values.iter().any(|s| s.value == value) {
            values.push(Setting { value, at });
        }
    }

    fn owns(&self, rel: &str) -> Option<usize> {
        let root = self.root.as_deref()?;
        if root.is_empty() {
            Some(0)
        } else if rel.starts_with(root) && rel.as_bytes().get(root.len()) == Some(&b'/') {
            Some(root.len())
        } else {
            None
        }
    }
}

/// A service that a setting of another one names, and the setting.
pub(crate) struct Reached {
    /// Its index in [`Services::list`].
    pub service: usize,
    pub variable: String,
    pub setting: Setting,
}

#[derive(Default, Debug)]
pub(crate) struct Services {
    pub list: Vec<Service>,
    /// Files a config server hands to another service, and that service.
    served: BTreeMap<String, usize>,
    /// Files a config server hands to every service.
    shared: BTreeSet<String>,
    /// Does a config server hand out files of the workspace?
    hands_out: bool,
    /// Services whose build file, or a parent of it, has a client library for settings kept elsewhere
    /// (Spring Cloud Config, Consul, Vault), and those libraries.
    outside: BTreeMap<usize, Vec<String>>,
    /// Service → the infrastructure it is.
    infra: BTreeMap<usize, Infra>,
    /// Service → the infrastructure its build file has a client library for:
    /// the product, the library and where it is declared.
    clients: BTreeMap<usize, Vec<(&'static str, String, Location)>>,
    /// The files with Kubernetes objects.
    manifests: BTreeSet<String>,
    /// What reverse proxies forward to other services.
    forwards: Vec<proxy::Forward>,
}

/// Infrastructure other services run on: `config`, `registry`, `broker` or
/// `monitoring`, and the product.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Infra {
    role: &'static str,
    product: &'static str,
}

/// A URL a client may call, with the settings that gave its placeholders values.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Expanded {
    pub url: String,
    /// The same with its secrets hidden.
    pub shown: String,
    pub via: Vec<(String, Setting)>,
}

/// The service a URL's host names, and whether the match is by name (`true`)
/// or only by a published port on localhost (`false`).
pub(crate) struct Target<'s> {
    pub service: &'s Service,
    pub by_name: bool,
}

fn location(rel: &str, line: usize, column: usize) -> Location {
    Location { file: rel.into(), line, column }
}

fn yaml_at(rel: &str, y: &Yaml) -> Location {
    location(rel, y.line, y.column)
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// A host port from a compose port: `"8001:8000"`, `"127.0.0.1:8001:8000"`,
/// `{published: 8001}`. A bare container port publishes no fixed host port.
fn published(port: &Yaml) -> Option<u16> {
    if let Some(p) = port.get("published") {
        return p.str()?.parse().ok();
    }
    let s = port.str()?;
    let s = s.split('/').next()?;
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    parts[parts.len() - 2].parse().ok()
}

/// Settings from a compose `environment`: a list of `KEY=value` or a map.
/// A key with no value comes from the shell and is skipped.
fn environment(env: &Yaml) -> Vec<(String, String, &Yaml)> {
    let mut out = Vec::new();
    for item in env.items() {
        if let Some((k, v)) = item.str().and_then(|s| s.split_once('=')) {
            out.push((k.trim().to_string(), v.to_string(), item));
        }
    }
    for (k, v) in env.entries() {
        if let Some(s) = v.str() {
            out.push((k.clone(), s.to_string(), v));
        }
    }
    out
}

const ENV_KEYS: [&str; 9] = ["env", "extraEnv", "extraEnvs", "environment", "envVars", "extraEnvVars", "envs", "variables", "configMap"];

/// Variables a Helm values file sets: maps of `KEY: value` and lists of
/// `{name, value}` under keys named like `env`, at any depth.
fn helm_env<'y>(values: &'y Yaml, out: &mut Vec<(String, String, &'y Yaml)>, depth: usize) {
    if depth > 8 {
        return;
    }
    for (k, v) in values.entries() {
        if ENV_KEYS.iter().any(|e| e.eq_ignore_ascii_case(k)) {
            for item in v.items() {
                if let (Some(name), Some(value)) = (item.get("name").and_then(Yaml::str), item.get("value"))
                    && let Some(s) = value.str()
                {
                    out.push((name.to_string(), s.to_string(), value));
                }
            }
            for (name, value) in v.entries() {
                if let Some(s) = value.str()
                    && config::env_name(name)
                {
                    out.push((name.clone(), s.to_string(), value));
                }
            }
        }
        helm_env(v, out, depth + 1);
    }
}

/// How specific a `.env` file is: the real file first, then local and
/// environment variants, then templates and examples.
fn env_rank(rel: &str) -> u8 {
    let name = basename(rel).to_ascii_lowercase();
    if name == ".env" {
        0
    } else if name.contains("example") || name.contains("sample") || name.contains("template") || name.contains("dist") {
        3
    } else if name.contains("local") || name.contains("dev") {
        1
    } else {
        2
    }
}

/// The repository an image names, lowercased: `registry/org/name:tag@sha256:…`
/// without its tag or digest.
fn repository(image: &str) -> String {
    let image = image.split('@').next().unwrap_or(image);
    let last = image.rsplit('/').next().unwrap_or(image);
    let cut = image.len() - last.len() + last.find(':').unwrap_or(last.len());
    let image = image[..cut].to_ascii_lowercase();
    // Docker Hub's own images may be written in full: `docker.io/library/nginx`.
    let hub = ["docker.io/", "index.docker.io/", "registry-1.docker.io/"].iter().find_map(|h| image.strip_prefix(h)).unwrap_or(&image);
    hub.strip_prefix("library/").unwrap_or(hub).to_string()
}

/// A name with its case and separators dropped: `OrderService`, `order-service`.
fn plain(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

/// The module whose build writes to `folder`: `orders` for `orders/target` with a
/// `pom.xml` in `orders`, and for `orders/build/libs` with a `build.gradle`. `None`
/// for any other folder in `build`, which may be the project's own (`build/nginx`),
/// and for the root of a build of several modules, whose output is no single one's.
/// `modules` are the build and package files of each folder that has any.
fn output_of<'a>(folder: &str, modules: &BTreeMap<&'a str, BTreeSet<&str>>) -> Option<&'a str> {
    let inside = |m: &str| if m.is_empty() { Some(folder) } else { folder.strip_prefix(m).and_then(|r| r.strip_prefix('/')) };
    if modules.contains_key(folder) {
        return None;
    }
    let (module, files, rest) = modules.iter().filter_map(|(m, files)| Some((*m, files, inside(m)?))).max_by_key(|(m, ..)| m.len())?;
    let mut parts = rest.split('/');
    let writes = match (parts.next(), parts.next()) {
        (Some("target"), _) => files.contains("pom.xml"),
        (Some("build"), None | Some("libs" | "install" | "distributions")) => files.iter().any(|f| f.starts_with("build.gradle")),
        _ => false,
    };
    let jvm = || modules.values().filter(|files| files.iter().any(|f| config::jvm_build(f))).count();
    (writes && (!module.is_empty() || jvm() == 1)).then_some(module)
}

/// The folder of the module a Dockerfile at `folder` packages. A folder that
/// only holds build files (`orders/docker`, `orders/src/main/docker`) belongs to
/// the module around it. `None` for one at the root of a Maven or Gradle build of
/// several modules (`builds`), where it is shared by them and deploys none in
/// particular; any other root is a module with code of its own.
fn packaged(folder: &str, modules: &BTreeSet<&str>, builds: &BTreeSet<&str>) -> Option<String> {
    if folder.is_empty() || modules.contains(folder) {
        return Some(folder.to_string());
    }
    let inside = |m: &str| if m.is_empty() { Some(folder) } else { folder.strip_prefix(m).and_then(|r| r.strip_prefix('/')) };
    let Some((module, rest)) = modules.iter().filter_map(|m| Some((*m, inside(m)?))).max_by_key(|(m, _)| m.len()) else {
        return Some(folder.to_string());
    };
    if !rest.starts_with("src/main/") && !basename(folder).eq_ignore_ascii_case("docker") {
        return Some(folder.to_string());
    }
    let aggregator = module.is_empty() && builds.contains("") && builds.len() > 1;
    (!aggregator).then(|| module.to_string())
}

/// Join each compose service or Kubernetes workload that only names an image to the folder the image
/// is built from, so one service is not listed twice. A shared name is not
/// enough: `temporalio/ui` is not built from `ui/`. The image's publisher has to
/// be this repository's: its images and the compose services running them are
/// called like two or more folders, or one is called like a folder twice over
/// (`orders: shop/orders`). Then each of its images joins the folder it, or its
/// compose service, is called or ends in (`shop/basic-orders`, `shop-orders`),
/// or whose application (`named`) the compose service is called after. The
/// same goes for images several of which put one prefix before folder names.
fn join_images(list: &mut Vec<Service>, named: &BTreeMap<String, String>) {
    // Folder → the names it goes by.
    let folders: Vec<(String, String, Option<String>)> = list
        .iter()
        .filter(|s| matches!(s.source, "dockerfile" | "package"))
        .filter_map(|s| s.root.clone().filter(|r| !r.is_empty()))
        .map(|r| (basename(&r).to_ascii_lowercase(), named.get(&r).map(|n| plain(n)), r))
        .map(|(name, app, root)| (root, name, app))
        .collect();
    let only = |mut found: Vec<&String>| {
        found.dedup();
        match found.as_slice() {
            [one] => Some(one.to_string()),
            _ => None,
        }
    };
    let images: Vec<(usize, String)> = list
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s.source, "compose" | "kubernetes") && s.root.is_none() && datastore(s).is_none())
        .filter_map(|(i, s)| s.image.as_deref().map(|image| (i, repository(image))))
        .collect();
    let publisher = |repo: &str| repo.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
    // `image: web` of one project's manifests is not built in another project.
    let apart = |i: usize, repo: &str, root: &str| {
        list[i].source == "kubernetes" && publisher(repo).is_empty() && !kubernetes::near(dir(&list[i].at.file), root)
    };
    let called = |name: &str| {
        let name = plain(name);
        only(folders.iter().filter(|f| !name.is_empty() && plain(&f.1) == name).map(|f| &f.0).collect())
    };
    let application = |name: &str| {
        let name = plain(name);
        only(folders.iter().filter(|f| !name.is_empty() && f.2.as_ref() == Some(&name)).map(|f| &f.0).collect())
    };
    // The folder a name ends in after a separator, the longest that fits.
    let ending = |name: &str| {
        let fits = |f: &str| name.strip_suffix(f).is_some_and(|p| p.ends_with(['-', '_', '.']));
        let longest = folders.iter().map(|f| f.1.as_str()).filter(|f| fits(f)).max_by_key(|f| f.len())?;
        only(folders.iter().filter(|f| f.1 == longest).map(|f| &f.0).collect())
    };
    // Publisher → the folders its images are called like, and whether one is so twice over.
    let mut evidence: BTreeMap<String, (BTreeSet<String>, bool)> = BTreeMap::new();
    for (i, repo) in &images {
        let image = basename(repo);
        let service = list[*i].name.to_ascii_lowercase();
        let Some(root) = called(image).or_else(|| ending(image)).filter(|root| !apart(*i, repo, root)) else { continue };
        let twice = called(image).is_some() && (called(&service).as_ref() == Some(&root) || application(&service).as_ref() == Some(&root));
        let known = evidence.entry(publisher(repo)).or_default();
        known.0.insert(root);
        known.1 |= twice;
    }
    // An application named after its compose service backs an image of the same publisher up.
    for (i, repo) in &images {
        if let (Some(known), Some(root)) = (evidence.get_mut(&publisher(repo)), application(&list[*i].name)) {
            known.0.insert(root);
        }
    }
    let mut joined: BTreeMap<usize, String> = BTreeMap::new();
    for (i, repo) in &images {
        let publisher = publisher(repo);
        if !evidence.get(&publisher).is_some_and(|(roots, twice)| *twice || roots.len() > 1) {
            continue;
        }
        let image = basename(repo);
        let service = list[*i].name.to_ascii_lowercase();
        // An image without a publisher may be anyone's (`nginx`): only its own name counts.
        let root = if publisher.is_empty() {
            called(image)
        } else {
            called(image).or_else(|| called(&service)).or_else(|| application(&service)).or_else(|| ending(&service)).or_else(|| ending(image))
        };
        joined.extend(root.filter(|root| !apart(*i, repo, root)).map(|root| (*i, root)));
    }

    let of_folder = |s: &Service, root: &str| matches!(s.source, "dockerfile" | "package") && s.root.as_deref() == Some(root);
    for (i, root) in &joined {
        let Some(folder) = list.iter().position(|s| of_folder(s, root)) else { continue };
        let (hosts, env) = (list[folder].hosts.clone(), list[folder].env.clone());
        let dockerfiles = list[folder].dockerfiles.clone();
        let (started_with, clusters) = (list[folder].started_with, list[folder].clusters.clone());
        let s = &mut list[*i];
        s.root = Some(root.clone());
        s.hosts.extend(hosts);
        s.clusters.extend(clusters);
        s.dockerfiles.extend(dockerfiles);
        s.started_with |= started_with;
        for (key, settings) in env {
            for setting in settings {
                s.set(&key, setting.value, setting.at);
            }
        }
    }
    list.retain(|s| !joined.values().any(|root| of_folder(s, root)));
}

/// The image a Dockerfile builds on.
fn base_image(text: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let l = l.trim();
        let rest = l.strip_prefix("FROM ").or_else(|| l.strip_prefix("from "))?;
        rest.split_whitespace().find(|w| !w.starts_with("--")).map(str::to_string)
    })
}

/// Discover the services of a workspace from its configuration files.
pub(crate) fn discover(files: &[ConfigFile]) -> Services {
    let by_rel: BTreeMap<&str, &ConfigFile> = files.iter().map(|f| (f.rel.as_str(), f)).collect();
    let of_kind = |k: Kind| files.iter().filter(move |f| config::kind(&f.rel) == Some(k));
    let mut list: Vec<Service> = Vec::new();

    // docker-compose: override files after the files they override, so a
    // service keeps its base file's location.
    // Dockerfiles a compose `build` names, so they are not services a second time.
    let mut built: BTreeSet<String> = BTreeSet::new();
    let mut packages: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for f in of_kind(Kind::Manifest) {
        packages.entry(dir(&f.rel)).or_default().insert(basename(&f.rel));
    }
    let mut composes: Vec<&ConfigFile> = of_kind(Kind::Compose).collect();
    composes.sort_by_key(|f| (f.rel.contains("override"), f.rel.clone()));
    for file in composes {
        let base = dir(&file.rel);
        // Compose reads `.env` beside the compose file for `${VAR}` interpolation.
        let dotenv: Vec<config::Line> =
            by_rel.get(join(base, ".env").unwrap_or_default().as_str()).map(|f| config::dotenv(&f.text)).unwrap_or_default();
        let lookup = |k: &str| dotenv.iter().find(|l| l.key == k).map(|l| l.value.clone());
        for doc in config::yaml(&file.text) {
            let Some(services) = doc.get("services") else { continue };
            for (key, svc) in services.entries() {
                let build = svc.get("build");
                let context = build.and_then(|b| b.str().or_else(|| b.get("context").and_then(Yaml::str)));
                let context = context.and_then(|c| join(base, &config::interpolate(c, &lookup)));
                // An image built from a build's output (`./orders/target`) runs that module's code.
                // Not one with the compose file in it, which is written by hand.
                let written = |c: &str| c == base || base.strip_prefix(c).is_some_and(|r| r.starts_with('/'));
                let root = context.as_deref().map(|c| output_of(c, &packages).filter(|_| !written(c)).unwrap_or(c).to_string());
                let mut own = None;
                if let Some(r) = &context {
                    let dockerfile = build.and_then(|b| b.get("dockerfile")).and_then(Yaml::str).unwrap_or("Dockerfile");
                    own = join(r, dockerfile);
                    built.extend(own.clone());
                }
                let at = location(&file.rel, svc.line, svc.column);
                let existing = list.iter().position(|s| s.source == "compose" && s.hosts.contains(&key.to_ascii_lowercase()));
                let i = match existing {
                    Some(i) if root.is_none() || list[i].root.is_none() || list[i].root == root => i,
                    other => {
                        // The same name in another compose project: qualify it with that project's folder.
                        let name = if other.is_some() { format!("{}/{key}", basename(base)) } else { key.clone() };
                        list.push(Service::new(name, "compose", at));
                        list.len() - 1
                    }
                };
                let s = &mut list[i];
                *s.projects.entry(base.to_string()).or_default() |= build.is_some();
                let started = ["command", "entrypoint"].iter().filter_map(|k| svc.get(k));
                let mut words = started.flat_map(|y| y.str().into_iter().chain(y.items().iter().filter_map(Yaml::str)));
                s.started_with |= words.any(zuul::passes);
                s.dockerfiles.extend(own);
                s.host_network |= svc.get("network_mode").and_then(Yaml::str) == Some("host");
                if s.root.is_none() {
                    s.root = root;
                }
                if let Some(image) = svc.get("image").and_then(Yaml::str) {
                    s.image.get_or_insert_with(|| image.to_string());
                }
                s.hosts.insert(key.to_ascii_lowercase());
                for k in ["container_name", "hostname"] {
                    if let Some(h) = svc.get(k).and_then(Yaml::str) {
                        s.hosts.insert(config::interpolate(h, &lookup).to_ascii_lowercase());
                    }
                }
                if let Some(networks) = svc.get("networks") {
                    for (_, n) in networks.entries() {
                        for alias in n.get("aliases").map(Yaml::items).unwrap_or_default() {
                            if let Some(a) = alias.str() {
                                s.hosts.insert(a.to_ascii_lowercase());
                            }
                        }
                    }
                }
                if let Some(d) = svc.get("depends_on") {
                    let names: Vec<(String, &Yaml)> = match d.items() {
                        [] => d.entries().iter().map(|(k, v)| (k.clone(), v)).collect(),
                        items => items.iter().filter_map(|y| y.str().map(|n| (n.to_string(), y))).collect(),
                    };
                    for (n, y) in names {
                        s.depends.push((n.to_ascii_lowercase(), yaml_at(&file.rel, y)));
                    }
                }
                // The older `links: ["db:database"]` says the same as `depends_on`,
                // and that the service reaches the other by name.
                for link in svc.get("links").map(Yaml::items).unwrap_or_default() {
                    let Some(link_text) = link.str().map(|l| config::interpolate(l, &lookup)) else { continue };
                    let name = link_text.split(':').next().unwrap_or_default().to_ascii_lowercase();
                    let entry = (name, yaml_at(&file.rel, link));
                    s.depends.push(entry.clone());
                    s.links.push(entry);
                }
                // Compose runs in the project's folder.
                let folder = |k: &str| if k == "PWD" { Some(".".to_string()) } else { lookup(k) };
                for v in svc.get("volumes").map(Yaml::items).unwrap_or_default() {
                    let (from, to) = match v.str() {
                        Some(short) => {
                            let short = config::interpolate(short, &folder);
                            let mut parts = short.split(':');
                            (parts.next().map(String::from), parts.next().map(String::from))
                        }
                        None => {
                            let path = |k: &str| v.get(k).and_then(Yaml::str).map(|p| config::interpolate(p, &folder));
                            (path("source"), path("target"))
                        }
                    };
                    // A bare name (`data:/var/lib`) is a volume, not a path.
                    if let (Some(from), Some(to)) = (from.filter(|f| f.starts_with('.')), to) {
                        s.mounts.extend(join(base, &from).map(|from| (from, to)));
                    }
                }
                for p in svc.get("ports").map(Yaml::items).unwrap_or_default() {
                    if let Some(port) = published(p) {
                        s.ports.insert(port);
                    }
                }
                if let Some(env) = svc.get("environment") {
                    for (k, v, y) in environment(env) {
                        s.set(&k, config::interpolate(&v, &lookup), yaml_at(&file.rel, y));
                    }
                }
                for path in config::env_files(svc) {
                    let Some(rel) = join(base, path) else { continue };
                    if let Some(env) = by_rel.get(rel.as_str()) {
                        for l in config::dotenv(&env.text) {
                            s.set(&l.key, l.value, location(&rel, l.line, 1));
                        }
                    }
                }
            }
        }
    }

    // A folder with a Dockerfile that no compose service builds.
    let modules: BTreeSet<&str> = of_kind(Kind::Manifest).map(|f| dir(&f.rel)).collect();
    let builds: BTreeSet<&str> = of_kind(Kind::Manifest).filter(|f| config::jvm_build(&f.rel)).map(|f| dir(&f.rel)).collect();
    for file in of_kind(Kind::Dockerfile) {
        let Some(root) = packaged(dir(&file.rel), &modules, &builds) else { continue };
        if built.contains(&file.rel) {
            continue;
        }
        let beside: Vec<usize> = (0..list.len()).filter(|&i| list[i].root.as_deref().is_some_and(|r| r == root || r == dir(&file.rel))).collect();
        if !beside.is_empty() {
            // `Dockerfile.prod` beside the one compose builds, when the folder is one service's.
            if let [one] = beside.as_slice() {
                list[*one].dockerfiles.push(file.rel.clone());
            }
            continue;
        }
        let name = if root.is_empty() { "app".to_string() } else { basename(&root).to_string() };
        list.push(Service {
            hosts: BTreeSet::from([name.to_ascii_lowercase()]),
            root: Some(root),
            dockerfiles: vec![file.rel.clone()],
            ..Service::new(name, "dockerfile", location(&file.rel, 1, 1))
        });
    }

    // Helm charts: joined to the service they deploy by name or image, else
    // services of their own that other services can still call by host.
    for chart in of_kind(Kind::Chart) {
        let base = dir(&chart.rel);
        let Some(doc) = config::yaml(&chart.text).into_iter().next() else { continue };
        let Some(name) = doc.get("name").and_then(Yaml::str).map(String::from) else { continue };
        let mut hosts = BTreeSet::from([name.to_ascii_lowercase()]);
        let mut images = BTreeSet::new();
        let mut settings = Vec::new();
        let values: Vec<&ConfigFile> = of_kind(Kind::Values).filter(|v| dir(&v.rel) == base).collect();
        for v in values {
            for doc in config::yaml(&v.text) {
                for k in ["fullnameOverride", "nameOverride"] {
                    if let Some(h) = doc.get(k).and_then(Yaml::str).filter(|h| !h.is_empty()) {
                        hosts.insert(h.to_ascii_lowercase());
                    }
                }
                if let Some(repo) = doc.get("image").and_then(|i| i.get("repository")).and_then(Yaml::str) {
                    images.insert(basename(repo).to_ascii_lowercase());
                }
                let mut env = Vec::new();
                helm_env(&doc, &mut env, 0);
                settings.extend(env.into_iter().map(|(k, val, y)| (k, val, yaml_at(&v.rel, y))));
            }
        }
        let matches = |s: &Service| {
            let names: BTreeSet<String> = s
                .hosts
                .iter()
                .cloned()
                .chain([s.name.to_ascii_lowercase()])
                .chain(s.root.as_deref().map(|r| basename(r).to_ascii_lowercase()))
                .collect();
            hosts.iter().chain(&images).any(|h| names.contains(h))
        };
        let i = match list.iter().position(|s| s.root.is_some() && matches(s)) {
            Some(i) => i,
            None => {
                list.push(Service::new(name.clone(), "helm", location(&chart.rel, doc.line, doc.column)));
                list.len() - 1
            }
        };
        let s = &mut list[i];
        s.hosts.extend(hosts);
        for (k, v, at) in settings {
            s.set(&k, v, at);
        }
    }

    // Package manifests not inside a deployable service: frontends deployed as
    // static files, libraries. The workspace root counts only when nothing else does.
    let mut manifests: Vec<String> = of_kind(Kind::Manifest).map(|f| dir(&f.rel).to_string()).collect::<BTreeSet<_>>().into_iter().collect();
    // A service built from the workspace root (a monorepo image) does not hide the packages in it.
    manifests.retain(|m| {
        !list.iter().any(|s| {
            s.root.as_deref() == Some(m.as_str()) || (s.root.as_deref().is_some_and(|r| !r.is_empty()) && s.owns(&format!("{m}/x")).is_some())
        })
    });
    // Outermost first: a manifest inside another uncovered manifest folder belongs to it.
    let mut kept: Vec<String> = Vec::new();
    for m in manifests.iter().filter(|m| !m.is_empty()) {
        if !kept.iter().any(|k| m.starts_with(&format!("{k}/"))) {
            kept.push(m.clone());
        }
    }
    let code_services = list.iter().filter(|s| s.root.is_some()).count();
    if kept.is_empty() && code_services == 0 && manifests.iter().any(|m| m.is_empty()) {
        kept.push(String::new());
    }
    // One package alone is the whole application, not a system of services.
    if code_services + kept.len() > 1 || code_services > 0 {
        for root in kept {
            let name = if root.is_empty() { "app".to_string() } else { basename(&root).to_string() };
            let manifest = files.iter().find(|f| config::kind(&f.rel) == Some(Kind::Manifest) && dir(&f.rel) == root).map(|f| f.rel.clone());
            list.push(Service {
                hosts: BTreeSet::from([name.to_ascii_lowercase()]),
                root: Some(root),
                ..Service::new(name, "package", location(&manifest.unwrap_or_default(), 1, 1))
            });
        }
    }

    let mut named: BTreeMap<String, String> = BTreeMap::new();
    for f in of_kind(Kind::Spring) {
        let Some((root, _)) = f.rel.split_once("/src/main/") else { continue };
        let name = config::spring_properties(&f.rel, &f.text).into_iter().find(|p| p.key == "spring.application.name" && !p.value.contains("${"));
        if let Some(p) = name {
            named.entry(root.to_string()).or_insert(p.value);
        }
    }
    join_images(&mut list, &named);
    // `compose-post-service.yaml`, `values-api.yaml` and `application.yaml` may be manifests too.
    let may_hold = |rel: &str| matches!(config::kind(rel), Some(Kind::Yaml | Kind::Compose | Kind::Values | Kind::Spring));
    let manifests: Vec<&ConfigFile> = files.iter().filter(|f| may_hold(&f.rel) && config::kubernetes(&f.text)).collect();
    if !manifests.is_empty() {
        let bases = of_kind(Kind::Dockerfile).filter_map(|f| Some((f.rel.as_str(), base_image(&f.text)?))).collect();
        kubernetes::deploy(&mut list, &manifests, &bases);
        join_images(&mut list, &named);
    }

    // Names are ids: the same name twice is told apart by folder, then by number.
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for s in &mut list {
        if !taken.contains(&s.name) {
            taken.insert(s.name.clone());
            continue;
        }
        let by_folder = s.root.as_deref().filter(|r| !r.is_empty()).map(|r| r.replace('/', "-"));
        let name = by_folder
            .filter(|n| !taken.contains(n))
            .unwrap_or_else(|| (2..).map(|i| format!("{}-{i}", s.name)).find(|n| !taken.contains(n)).unwrap_or_default());
        taken.insert(name.clone());
        s.name = name;
    }

    let manifests = manifests.iter().map(|f| f.rel.clone()).collect();
    let mut services = Services { list, manifests, ..Services::default() };

    // `.env` files in a service's folder, the real file before templates.
    let mut envs: Vec<&ConfigFile> = of_kind(Kind::Env).collect();
    envs.sort_by_key(|f| (env_rank(&f.rel), f.rel.clone()));
    for f in envs {
        let Some(i) = services.owner(&f.rel) else { continue };
        for l in config::dotenv(&f.text) {
            services.list[i].set(&l.key, l.value, location(&f.rel, l.line, 1));
        }
    }
    for f in of_kind(Kind::Dockerfile) {
        let Some(i) = services.owner(&f.rel) else { continue };
        if services.list[i].from.is_none() {
            services.list[i].from = base_image(&f.text);
        }
        let whole = f.text.replace("\\\r\n", " ").replace("\\\n", " ");
        services.list[i].started_with |= whole.lines().any(|l| {
            let word = l.split_whitespace().next().unwrap_or_default().to_ascii_uppercase();
            (word == "CMD" || word == "ENTRYPOINT") && zuul::passes(l)
        });
        for l in config::dockerfile_env(&f.text) {
            services.list[i].set(&l.key, l.value, location(&f.rel, l.line, 1));
        }
    }
    // Spring Boot properties: `spring.application.name` is the name service
    // discovery (Eureka, Consul, Kubernetes) calls it by, and `server.port`
    // the port it listens on when it runs on the host.
    let mut springs: Vec<&ConfigFile> = of_kind(Kind::Spring).collect();
    springs.sort_by_key(|f| (config::spring_profile(&f.rel) != Some(""), f.rel.clone()));
    for f in springs {
        let Some(i) = services.owner(&f.rel) else { continue };
        let s = &mut services.list[i];
        for p in config::spring_properties(&f.rel, &f.text) {
            let at = location(&f.rel, p.line, 1);
            match p.key.as_str() {
                "spring.application.name" if !p.value.contains("${") && !p.value.is_empty() => {
                    s.hosts.insert(p.value.to_ascii_lowercase());
                }
                "server.port" if s.source != "compose" => s.ports.extend(p.value.parse::<u16>().ok()),
                _ => {}
            }
            if p.profile.is_empty() && config::spring_profile(&f.rel).unwrap_or("").is_empty() {
                s.config_switch |= zuul::switches_config(&p.key);
            }
            let values = s.props.entry(p.key).or_default();
            if !values.iter().any(|v| v.value == p.value) {
                values.push(Setting { value: p.value, at });
            }
        }
    }
    services.serve(files);
    for f in of_kind(Kind::Manifest) {
        // Modules inherit the libraries of a parent build file.
        let folder = dir(&f.rel);
        let within = |root: &str| folder.is_empty() || root == folder || root.strip_prefix(folder).is_some_and(|r| r.starts_with('/'));
        for (library, _) in config::libraries(&f.rel, &f.text).into_iter().filter(|(l, _)| zuul::keeps_settings(l)) {
            for i in (0..services.list.len()).filter(|&i| services.list[i].root.as_deref().is_some_and(within)) {
                services.outside.entry(i).or_default().push(library.clone());
            }
        }
        let Some(i) = services.owner(&f.rel).filter(|&i| services.list[i].root.as_deref() == Some(dir(&f.rel))) else { continue };
        for (library, line) in config::libraries(&f.rel, &f.text) {
            if let Some((_, infra)) = SERVER_LIBRARIES.iter().find(|(l, _)| *l == library) {
                services.infra.entry(i).or_insert(*infra);
            }
            if let Some((_, product)) = CLIENT_LIBRARIES.iter().find(|(l, _)| *l == library) {
                services.clients.entry(i).or_default().push((product, library, location(&f.rel, line, 1)));
            }
        }
    }
    for (i, s) in services.list.iter().enumerate() {
        if let Some(infra) = infrastructure(s) {
            services.infra.entry(i).or_insert(infra);
        }
    }
    services.proxies(files);
    services.ingresses(files);
    services
}

/// `{env:NAME}` or `{env:NAME=default}` markers in a URL, as (start, end, name, default).
fn markers(url: &str) -> Vec<(usize, usize, &str, Option<&str>)> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = url[from..].find("{env:").map(|i| i + from) {
        let Some(end) = url[i..].find('}').map(|e| e + i) else { break };
        let body = &url[i + 5..end];
        let (name, default) = match body.split_once('=') {
            Some((n, d)) => (n, Some(d)),
            None => (body, None),
        };
        out.push((i, end + 1, name, default));
        from = end + 1;
    }
    out
}

/// Where an unknown value follows a URL's port with no slash between
/// (`http://localhost:8080{path}`): the path starts there.
pub(crate) fn unknown_after_port(url: &str) -> Option<usize> {
    let from = url.find("://")? + 3;
    let authority = &url[from..from + url[from..].find('/').unwrap_or(url.len() - from)];
    let open = authority.find('{')?;
    let (host, port) = authority[..open].rsplit_once(':')?;
    // Fewer digits may be only the start of a port: `localhost:80{n}`.
    (!host.is_empty() && port.len() >= 4 && port.chars().all(|c| c.is_ascii_digit())).then_some(from + open)
}

/// The host and port of a URL, lowercased.
fn host_port(url: &str) -> Option<(String, Option<u16>)> {
    let url = unknown_after_port(url).map_or(url, |i| &url[..i]);
    let rest = url.split_once("://").map(|(_, r)| r).or_else(|| url.strip_prefix("//"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse().ok()),
        _ => (authority, None),
    };
    (!host.is_empty() && !host.contains('{')).then(|| (host.to_ascii_lowercase(), port))
}

/// Domains that `stripe.com` is on: a site outside, not the service `stripe` in the
/// Kubernetes namespace `com`.
const PUBLIC: [&str; 8] = [".com", ".org", ".net", ".io", ".ai", ".co", ".edu", ".gov"];

/// Is an address on the machine itself, as in settings for development?
pub(crate) fn local(url: &str) -> bool {
    host_port(url).is_some_and(|(host, _)| ["localhost", "127.0.0.1", "0.0.0.0", "host.docker.internal"].contains(&host.as_str()))
}

impl Services {
    /// Give each service the properties a Spring Cloud Config server in the
    /// workspace hands it: with `search-locations: classpath:/shared`,
    /// `shared/orders.yml` is for the application called `orders`, and
    /// `shared/application.yml` for all of them. They win over a service's own.
    fn serve(&mut self, files: &[ConfigFile]) {
        let served = config::served_folders(files.iter().map(|f| (f.rel.as_str(), f.text.as_str())));
        self.hands_out = !served.is_empty();
        let hosts: BTreeSet<String> = self.list.iter().filter(|s| s.root.is_some()).flat_map(|s| s.hosts.iter().cloned()).collect();
        let profiles = config::profiles(files.iter().map(|f| f.rel.as_str()));
        // (application, profile, server, file)
        let mut found: Vec<(&str, &str, usize, &ConfigFile)> = Vec::new();
        for (folder, by) in &served {
            let Some(server) = self.owner(by) else { continue };
            for f in files.iter().filter(|f| dir(&f.rel) == folder && matches!(config::kind(&f.rel), Some(Kind::Shared | Kind::Spring))) {
                let (name, profile) = config::application(config::stem(&f.rel), |n| hosts.contains(&n.to_ascii_lowercase()), &profiles);
                found.push((name, profile, server, f));
            }
        }
        // What a server hands out does not configure the server itself.
        for (_, _, server, f) in &found {
            let props = &mut self.list[*server].props;
            props.values_mut().for_each(|v| v.retain(|s| s.at.file != f.rel));
            props.retain(|_, v| !v.is_empty());
        }
        // Each file goes before the ones read so far: a service's own file wins
        // over the one for every service, and no profile over any profile.
        found.sort_by_key(|(name, profile, _, f)| (*name != "application", profile.is_empty(), std::cmp::Reverse(f.rel.clone())));
        for (name, profile, server, f) in found {
            let own = self.list.iter().position(|s| s.root.is_some() && s.hosts.contains(&name.to_ascii_lowercase()));
            let to: Vec<usize> = match own {
                Some(i) => vec![i],
                None if name == "application" => (0..self.list.len()).filter(|&i| i != server && !self.list[i].props.is_empty()).collect(),
                None => continue,
            };
            match own {
                Some(i) => drop(self.served.insert(f.rel.clone(), i)),
                None => drop(self.shared.insert(f.rel.clone())),
            }
            for p in config::spring_properties(&f.rel, &f.text).into_iter().rev() {
                for &i in &to {
                    if profile.is_empty() && p.profile.is_empty() {
                        self.list[i].config_switch |= zuul::switches_config(&p.key);
                    }
                    let values = self.list[i].props.entry(p.key.clone()).or_default();
                    values.retain(|v| v.value != p.value);
                    values.insert(0, Setting { value: p.value.clone(), at: location(&f.rel, p.line, 1) });
                }
            }
        }
    }

    /// The service a file is for: the one a config server hands it to, else
    /// the one whose folder holds it, the most specific.
    pub fn owner(&self, rel: &str) -> Option<usize> {
        if let Some(i) = self.served.get(rel) {
            return Some(*i);
        }
        // Two services of one folder (`orders`, `orders-migrate`): the one called
        // like the folder, else one that publishes a port.
        let rank = |s: &Service| (s.root.as_deref().is_some_and(|r| plain(basename(r)) == plain(&s.name)), !s.ports.is_empty());
        self.list.iter().enumerate().filter_map(|(i, s)| s.owns(rel).map(|depth| (depth, rank(s), i))).max().map(|(_, _, i)| i)
    }

    pub fn of_file(&self, rel: &str) -> Option<&Service> {
        self.owner(rel).map(|i| &self.list[i])
    }

    /// The services whose folders hold `rel`, the most specific first: a
    /// package, then the monorepo image built around it.
    fn enclosing(&self, rel: &str) -> Vec<&Service> {
        if let Some(i) = self.served.get(rel) {
            return vec![&self.list[*i]];
        }
        let mut found: Vec<(usize, &Service)> = self.list.iter().filter_map(|s| s.owns(rel).map(|d| (d, s))).collect();
        found.sort_by_key(|f| std::cmp::Reverse(f.0));
        found.into_iter().map(|(_, s)| s).collect()
    }

    /// The URLs a client URL may be in code at `rel`, each `{env:...}` marker
    /// replaced by a value the service's environment gives it, or by its
    /// default in code. A marker with neither is left as `{NAME}`.
    pub fn expand(&self, rel: &str, url: &str) -> Vec<Expanded> {
        self.expand_in(&self.enclosing(rel), url)
    }

    /// The value code outside every service (a shared library) reads: the one
    /// all the services that set it agree on.
    pub fn agreed(&self, rel: &str, url: &str) -> Option<Expanded> {
        if self.enclosing(rel).iter().any(|s| s.root.as_deref() != Some("")) {
            return None;
        }
        let mut set = self.list.iter().filter_map(|s| self.expand_in(&[s], url).into_iter().next()).filter(|x| !x.via.is_empty());
        let one = set.next()?;
        set.all(|x| x.url == one.url).then_some(one)
    }

    fn expand_in(&self, services: &[&Service], url: &str) -> Vec<Expanded> {
        let found = markers(url);
        if found.is_empty() {
            return vec![Expanded { url: url.into(), shown: crate::secrets::hide_in(url).into_owned(), via: Vec::new() }];
        }
        let mut out = vec![Expanded { url: String::new(), shown: String::new(), via: Vec::new() }];
        let mut last = 0;
        for (start, end, name, default) in found {
            let literal = &url[last..start];
            let values = self.values(services, name, 0);
            let choices: Vec<(String, Vec<(String, Setting)>)> =
                if !values.is_empty() { values } else { vec![(default.map(String::from).unwrap_or_else(|| format!("{{{name}}}")), Vec::new())] };
            let mut next = Vec::new();
            for e in &out {
                for (value, used) in &choices {
                    let mut via = e.via.clone();
                    via.extend(used.iter().cloned());
                    let shown = crate::secrets::filled(name, value, used);
                    next.push(Expanded { url: format!("{}{literal}{value}", e.url), shown: format!("{}{literal}{shown}", e.shown), via });
                }
            }
            // A variable set many ways multiplies the choices; a few are enough.
            next.truncate(8);
            out = next;
            last = end;
        }
        for e in &mut out {
            e.url.push_str(&url[last..]);
            e.shown = crate::secrets::hide_in(&format!("{}{}", e.shown, &url[last..])).into_owned();
        }
        out
    }

    /// The values a variable or Spring property has for code in `services`
    /// (the most specific first), each with the settings that gave it.
    /// Environment variables come first, as in Spring, where `ORDERS_URL`
    /// overrides the `orders.url` property; a property's own `${...}`
    /// placeholders are filled the same way, else from their defaults.
    fn values(&self, services: &[&Service], name: &str, depth: usize) -> Vec<(String, Vec<(String, Setting)>)> {
        if depth > 6 {
            return Vec::new();
        }
        // Exact first; settings libraries such as pydantic match names in any case.
        let relaxed = name.contains(['.', '-', '[']).then(|| config::spring_env_name(name));
        let env = services.iter().find_map(|s| {
            s.env
                .get_key_value(name)
                .or_else(|| s.env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)))
                .or_else(|| relaxed.as_deref().and_then(|r| s.env.get_key_value(r)))
        });
        if let Some((key, settings)) = env {
            let found: Vec<_> = settings.iter().filter(|s| !s.value.is_empty()).map(|s| (s.value.clone(), vec![(key.clone(), s.clone())])).collect();
            if !found.is_empty() {
                return found;
            }
        }
        // Spring binds `baseUrl`, `base-url` and `base_url` to the same property.
        let canonical = |k: &str| k.replace(['-', '_'], "").to_ascii_lowercase();
        let want = canonical(name);
        let Some((key, settings)) =
            services.iter().find_map(|s| s.props.get_key_value(name).or_else(|| s.props.iter().find(|(k, _)| canonical(k) == want)))
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for s in settings.iter().filter(|s| !s.value.is_empty()) {
            let mut via = vec![(key.clone(), s.clone())];
            let mut lookup = |inner: &str| {
                let (v, used) = self.values(services, inner, depth + 1).into_iter().next()?;
                via.extend(used);
                Some(v)
            };
            let value = config::spring_interpolate(&s.value, &mut lookup, 0);
            // `${NAME}` left unfilled reads like any other unknown.
            let value = value.replace("${", "{");
            out.push((value, via));
        }
        out
    }

    /// The service a URL calls, from its host: a host name a service answers
    /// to, or a port a service publishes on localhost.
    pub fn target(&self, url: &str) -> Option<Target<'_>> {
        self.target_in(url, &kubernetes::Scope::default())
    }

    /// What a name means for the service `from`, when `file` (its code, or a setting
    /// of it) says it. A compose file's names are not the cluster's.
    pub fn scope<'s>(&'s self, from: Option<usize>, file: &'s str) -> kubernetes::Scope<'s> {
        let manifest = self.manifests.contains(file);
        let projects = match from {
            _ if manifest => BTreeSet::from([kubernetes::project_of(file)]),
            Some(i) if config::kind(file) != Some(Kind::Compose) => self.list[i].clusters.iter().map(String::as_str).collect(),
            _ => BTreeSet::new(),
        };
        kubernetes::Scope { projects, manifest }
    }

    /// The same, where `scope` says which of several services with one name is meant.
    pub fn target_in(&self, url: &str, scope: &kubernetes::Scope) -> Option<Target<'_>> {
        let (host, port) = host_port(url)?;
        if local(url) {
            let port = port?;
            let mut found = self.list.iter().filter(|s| s.ports.contains(&port));
            let one = found.next()?;
            return found.next().is_none().then_some(Target { service: one, by_name: false });
        }
        // Kubernetes names: `orders`, `orders.shop`, `orders.shop.svc.cluster.local`.
        let first = host.split('.').next().unwrap_or(&host);
        let dotted = host.contains('.');
        let k8s = host.ends_with(".svc")
            || host.ends_with(".svc.cluster.local")
            || (host.split('.').count() == 2 && !PUBLIC.iter().any(|d| host.ends_with(d)));
        let found: Vec<&Service> = self.list.iter().filter(|s| s.hosts.contains(&host) || ((!dotted || k8s) && s.hosts.contains(first))).collect();
        let found = if found.len() > 1 && !scope.projects.is_empty() { scope.narrow(found, first) } else { found };
        // Two services answering to one name (a copied `spring.application.name`):
        // the one the name is the service's own wins.
        let one = match found.as_slice() {
            [one] => *one,
            _ => {
                match found.iter().filter(|s| s.name.eq_ignore_ascii_case(&host) || s.name.eq_ignore_ascii_case(first)).collect::<Vec<_>>().as_slice()
                {
                    [one] => **one,
                    _ => return None,
                }
            }
        };
        Some(Target { service: one, by_name: true })
    }

    /// Service nodes, and `contains` edges to the endpoints each one serves.
    pub fn append(&self, graph: &mut Graph, gateways: &zuul::Gateways) {
        if self.list.is_empty() {
            return;
        }
        let provenance = |reason: &str| Provenance {
            source: Source::Config,
            rule: Some("services".into()),
            confidence: Confidence::High,
            reason: Some(reason.into()),
        };
        let mut edges = Vec::new();
        for n in graph.nodes.iter().filter(|n| n.kind == NodeKind::Endpoint && (n.attrs.contains_key("path") || graph_serves(graph, &n.id))) {
            let Some(at) = n.locations.first() else { continue };
            if let Some(s) = self.of_file(&at.file) {
                edges.push(Edge {
                    id: format!("contains:{}->{}", s.id(), n.id),
                    kind: EdgeKind::Contains,
                    from: s.id(),
                    to: n.id.clone(),
                    locations: vec![at.clone()],
                    attrs: BTreeMap::new(),
                    provenance: provenance("the endpoint's code is in the service's folder"),
                });
            }
        }
        for (i, s) in self.list.iter().enumerate() {
            let mut attrs = BTreeMap::from([("source".into(), json!(s.source)), ("hosts".into(), json!(s.hosts))]);
            if let Some(root) = &s.root {
                attrs.insert("root".into(), json!(root));
            }
            if let Some(image) = &s.image {
                attrs.insert("image".into(), json!(image));
            }
            if !s.ports.is_empty() {
                attrs.insert("ports".into(), json!(s.ports));
            }
            if let Some(engine) = datastore(s) {
                attrs.insert("datastore".into(), json!(engine));
            }
            if let Some(infra) = self.infra.get(&i) {
                attrs.insert("infrastructure".into(), json!(infra.role));
                attrs.insert("product".into(), json!(infra.product));
            }
            graph.nodes.push(GraphNode {
                id: s.id(),
                kind: NodeKind::Service,
                name: s.name.clone(),
                locations: vec![s.at.clone()],
                attrs,
                provenance: provenance(&format!("declared by {}", s.source)),
            });
        }
        edges.extend(self.persists());
        edges.extend(self.uses());
        edges.extend(self.forwarded());
        let routed = self.by_registry(gateways, &edges);
        // A proxy's own rules say more.
        edges.extend(routed.into_iter().filter(|r| !edges.iter().any(|e| e.id == r.id)).collect::<Vec<_>>());
        let linked = self.linked(graph, &edges);
        edges.extend(linked);
        graph.edges.extend(edges);
        graph.nodes.sort_by(|a, b| a.id.cmp(&b.id));
        graph.edges.sort_by(|a, b| a.id.cmp(&b.id));
    }
}

/// The hosts a setting names, each with its port if it gives one.
type Hosts = Vec<(String, Option<u16>)>;

/// The settings that link one service to another, and how sure they are.
type Links = BTreeMap<(usize, usize), (Confidence, Vec<(String, Setting)>)>;

impl Services {
    /// `persistsTo` edges: a service whose settings name a database's host
    /// (`jdbc:mysql://mysql/orders`, `REDIS_HOST=redis`) keeps data in it.
    /// One edge per pair, carrying every setting that names it.
    fn persists(&self) -> Vec<Edge> {
        let mut found = Links::new();
        self.named(&mut found, hosts_in, |i| datastore(&self.list[i]).is_some());
        self.depended(&mut found, |i| datastore(&self.list[i]).is_some());
        self.edges(found, EdgeKind::PersistsTo, "persistsTo", "services/datastores", "database")
    }

    /// `uses` edges, to the config server, registry, broker or monitoring a
    /// service runs on: its settings name the host, or its build file has the
    /// client library and the workspace has one such server, or it
    /// `depends_on` it.
    fn uses(&self) -> Vec<Edge> {
        let infra = |i: usize| self.infra.contains_key(&i);
        let mut found = Links::new();
        self.named(&mut found, infra_hosts_in, infra);
        // A setting every service is handed (`spring.rabbitmq.host`) says nothing
        // about one whose build file has client libraries, but none that reads it.
        // With none marco knows, of the service or the product, the setting stands:
        // the library may come from a parent build file.
        found.retain(|(from, to), (_, settings)| {
            let handed = settings.iter().all(|(_, s)| self.shared.contains(&s.at.file));
            let server = self.infra[to].product;
            let known = CLIENT_LIBRARIES.iter().any(|(_, client)| speaks(client, server));
            !handed || !known || self.clients.get(from).is_none_or(|c| c.iter().any(|(client, ..)| speaks(client, server)))
        });
        let mut inferred = Links::new();
        for (&i, clients) in &self.clients {
            for (product, library, at) in clients {
                let mut servers = self.infra.iter().filter(|(_, n)| speaks(product, n.product)).map(|(j, _)| *j);
                let (Some(server), None) = (servers.next(), servers.next()) else { continue };
                if server == i || found.contains_key(&(i, server)) || self.disabled(i, product) {
                    continue;
                }
                let setting = Setting { value: library.clone(), at: at.clone() };
                inferred.entry((i, server)).or_insert((Confidence::Medium, Vec::new())).1.push(("library".into(), setting));
            }
        }
        found.extend(inferred);
        self.depended(&mut found, infra);
        self.edges(found, EdgeKind::Uses, "uses", "services/infrastructure", "infrastructure")
    }

    /// Does the service turn a product's client off, in every profile that says?
    fn disabled(&self, i: usize, product: &str) -> bool {
        let key = match product {
            "spring-cloud-config" => "spring.cloud.config.enabled",
            "eureka" => "eureka.client.enabled",
            "consul" => "spring.cloud.consul.enabled",
            "zipkin" => "spring.zipkin.enabled",
            _ => return false,
        };
        self.list[i].props.get(key).is_some_and(|v| !v.is_empty() && v.iter().all(|s| s.value == "false"))
    }

    /// Links to the services `wanted` whose host a setting names, as `hosts` reads it.
    fn named(&self, found: &mut Links, hosts: impl Fn(&str, &str) -> Hosts, wanted: impl Fn(usize) -> bool) {
        for (from, s) in self.list.iter().enumerate() {
            let lookup = |k: &str| s.env.get(k).or_else(|| s.props.get(k)).and_then(|v| v.first()).map(|v| v.value.clone());
            // Environment values use compose's `${X:-default}`; Spring properties `${X:default}`.
            let env = s.env.iter().flat_map(|(k, vs)| vs.iter().map(move |v| (k, v, config::interpolate(&v.value, &lookup))));
            let props =
                s.props.iter().flat_map(|(k, vs)| vs.iter().map(move |v| (k, v, config::spring_interpolate(&v.value, &mut |k: &str| lookup(k), 0))));
            for (key, setting, value) in env.chain(props) {
                for (host, port) in hosts(key, &value) {
                    let url = format!("tcp://{host}{}", port.map(|p| format!(":{p}")).unwrap_or_default());
                    let Some(to) = self
                        .target_in(&url, &self.scope(Some(from), &setting.at.file))
                        .and_then(|t| self.list.iter().position(|s| s.name == t.service.name))
                    else {
                        continue;
                    };
                    if to == from || !wanted(to) {
                        continue;
                    }
                    let shown = Setting { value: redact(&value), at: setting.at.clone() };
                    let list = &mut found.entry((from, to)).or_insert((Confidence::High, Vec::new())).1;
                    if !list.iter().any(|(k, v)| k == key && v.at == shown.at) {
                        list.push((key.clone(), shown));
                    }
                }
            }
        }
    }

    /// The services whose hosts the settings of the code at `rel` name
    /// (`CART_SERVICE_ADDR=cartservice:7070`), each with the setting.
    pub fn named_by(&self, rel: &str) -> Vec<Reached> {
        let Some(from) = self.owner(rel) else { return Vec::new() };
        let s = &self.list[from];
        let lookup = |k: &str| s.env.get(k).or_else(|| s.props.get(k)).and_then(|v| v.first()).map(|v| v.value.clone());
        let env = s.env.iter().flat_map(|(k, vs)| vs.iter().map(move |v| (k, v, config::interpolate(&v.value, &lookup))));
        let props =
            s.props.iter().flat_map(|(k, vs)| vs.iter().map(move |v| (k, v, config::spring_interpolate(&v.value, &mut |k: &str| lookup(k), 0))));
        let mut out: Vec<Reached> = Vec::new();
        for (key, setting, value) in env.chain(props) {
            // gRPC's own form of an address: `dns:///cartservice:7070`.
            for (host, port) in infra_hosts_in(key, value.trim_start_matches("dns:///")) {
                let url = format!("tcp://{host}{}", port.map(|p| format!(":{p}")).unwrap_or_default());
                let Some(t) = self.target_in(&url, &self.scope(Some(from), &setting.at.file)) else { continue };
                let Some(to) = self.list.iter().position(|s| std::ptr::eq(s, t.service)).filter(|to| *to != from) else { continue };
                if !out.iter().any(|r| r.service == to && r.variable == *key) {
                    out.push(Reached { service: to, variable: key.clone(), setting: setting.clone() });
                }
            }
        }
        out
    }

    /// Links to the services `wanted` that a service `depends_on`, when nothing
    /// else links them: it most likely uses it, though the files do not say how.
    fn depended(&self, found: &mut Links, wanted: impl Fn(usize) -> bool) {
        let mut guessed = Links::new();
        for (from, s) in self.list.iter().enumerate() {
            for (name, at) in &s.depends {
                let Some(to) = self.list.iter().position(|d| d.source == "compose" && d.hosts.contains(name)) else { continue };
                // Once is enough, though `links` or another file may say it again.
                if to == from || !wanted(to) || found.contains_key(&(from, to)) || guessed.contains_key(&(from, to)) {
                    continue;
                }
                let setting = Setting { value: name.clone(), at: at.clone() };
                guessed.entry((from, to)).or_insert((Confidence::Medium, Vec::new())).1.push(("depends_on".into(), setting));
            }
        }
        found.extend(guessed);
    }

    /// `requests` edges between application services that compose `links`, when
    /// marco finds no call from one to the other. Unlike `depends_on`, which may
    /// only order their start, a link is there for one container to reach the other.
    fn linked(&self, graph: &Graph, found: &[Edge]) -> Vec<Edge> {
        let app = |i: usize| datastore(&self.list[i]).is_none() && !self.infra.contains_key(&i);
        let files: BTreeMap<&str, &str> = graph.nodes.iter().filter_map(|n| Some((n.id.as_str(), n.locations.first()?.file.as_str()))).collect();
        let owner = |id: &str| files.get(id).and_then(|f| self.of_file(f)).map(Service::id);
        // The services that declare an endpoint or handle it: an event may have several.
        let mut serving: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for e in found.iter().filter(|e| e.kind == EdgeKind::Contains) {
            serving.entry(&e.to).or_default().insert(e.from.clone());
        }
        for e in graph.edges.iter().filter(|e| e.kind == EdgeKind::Serves) {
            serving.entry(&e.from).or_default().extend(owner(&e.to));
        }
        // Calls in the code, and a proxy's rules.
        let mut known: BTreeSet<(String, String)> = found.iter().map(|e| (e.from.clone(), e.to.clone())).collect();
        for e in graph.edges.iter().filter(|e| e.kind == EdgeKind::Requests) {
            let Some(from) = owner(&e.from) else { continue };
            match serving.get(e.to.as_str()) {
                Some(to) => known.extend(to.iter().map(|to| (from.clone(), to.clone()))),
                // No endpoint fits, but its URL names the service.
                None => known.extend(e.attrs.get("service").and_then(|s| s.as_str()).map(|to| (from, to.to_string()))),
            }
        }
        let mut out = Links::new();
        for (from, s) in self.list.iter().enumerate().filter(|(i, _)| app(*i)) {
            for (name, at) in &s.links {
                // Compose links services of one project. Another may use the same name for
                // an image that need not be the service built here.
                let here = |d: &Service| d.projects.get(dir(&at.file)).is_some_and(|built| *built || !d.projects.values().any(|b| *b));
                let Some(to) = self.list.iter().position(|d| here(d) && d.hosts.contains(name)) else { continue };
                if !here(s) || to == from || !app(to) || out.contains_key(&(from, to)) || known.contains(&(s.id(), self.list[to].id())) {
                    continue;
                }
                out.insert((from, to), (Confidence::Medium, vec![("links".into(), Setting { value: name.clone(), at: at.clone() })]));
            }
        }
        let mut edges = self.edges(out, EdgeKind::Requests, "requests", "services/links", "service");
        for e in &mut edges {
            e.attrs.insert("via".into(), json!("compose"));
            e.attrs.insert("service".into(), json!(e.to));
        }
        edges
    }

    fn edges(&self, found: Links, kind: EdgeKind, prefix: &str, rule: &str, what: &str) -> Vec<Edge> {
        let mut out: Vec<Edge> = found
            .into_iter()
            .map(|((from, to), (confidence, settings))| {
                let (from, to) = (self.list[from].id(), self.list[to].id());
                let reason = match (confidence, settings[0].0.as_str()) {
                    (Confidence::High, _) => format!("a setting names the {what}'s host"),
                    (_, "library") => "the service has its client library, and it is the only one in the workspace".into(),
                    (_, "links") => "compose links the service to it, but no call from one to the other was found".into(),
                    _ => format!("the service depends_on the {what}, but no setting names it"),
                };
                let config = |(k, s): &(String, Setting)| json!({"variable": k, "value": s.value, "file": s.at.file, "line": s.at.line});
                Edge {
                    id: format!("{prefix}:{from}->{to}"),
                    kind,
                    locations: settings.iter().map(|(_, s)| s.at.clone()).collect(),
                    attrs: BTreeMap::from([("config".into(), json!(settings.iter().map(config).collect::<Vec<_>>()))]),
                    provenance: Provenance { source: Source::Config, rule: Some(rule.into()), confidence, reason: Some(reason) },
                    from,
                    to,
                }
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }
}

const CONFIG: Infra = Infra { role: "config", product: "spring-cloud-config" };
const EUREKA: Infra = Infra { role: "registry", product: "eureka" };
const ZIPKIN: Infra = Infra { role: "monitoring", product: "zipkin" };
const BOOT_ADMIN: Infra = Infra { role: "monitoring", product: "spring-boot-admin" };

/// Libraries that make the application built with them a server.
const SERVER_LIBRARIES: &[(&str, Infra)] = &[
    ("spring-cloud-config-server", CONFIG),
    ("spring-cloud-starter-eureka-server", EUREKA),
    ("spring-cloud-starter-netflix-eureka-server", EUREKA),
    ("spring-cloud-netflix-eureka-server", EUREKA),
    ("spring-boot-admin-starter-server", BOOT_ADMIN),
    ("spring-boot-admin-server", BOOT_ADMIN),
    ("zipkin-server", ZIPKIN),
    ("spring-cloud-sleuth-zipkin-stream", ZIPKIN),
];

/// Libraries that connect to a server as soon as they are there, and its product.
const CLIENT_LIBRARIES: &[(&str, &str)] = &[
    ("spring-cloud-starter-config", "spring-cloud-config"),
    ("spring-cloud-config-client", "spring-cloud-config"),
    ("spring-cloud-starter-eureka", "eureka"),
    ("spring-cloud-starter-netflix-eureka-client", "eureka"),
    ("spring-cloud-netflix-eureka-client", "eureka"),
    ("spring-cloud-starter-consul-discovery", "consul"),
    ("spring-cloud-starter-consul-config", "consul"),
    ("spring-cloud-starter-consul-all", "consul"),
    ("spring-cloud-starter-zookeeper-discovery", "zookeeper"),
    ("spring-cloud-starter-alibaba-nacos-discovery", "nacos"),
    ("spring-cloud-starter-alibaba-nacos-config", "nacos"),
    ("spring-boot-admin-starter-client", "spring-boot-admin"),
    ("spring-cloud-starter-zipkin", "zipkin"),
    ("spring-cloud-sleuth-zipkin", "zipkin"),
    ("zipkin-reporter-brave", "zipkin"),
    ("opentelemetry-exporter-zipkin", "zipkin"),
    ("spring-boot-starter-amqp", "rabbitmq"),
    ("spring-cloud-starter-bus-amqp", "rabbitmq"),
    ("spring-cloud-starter-stream-rabbit", "rabbitmq"),
    ("spring-cloud-stream-binder-rabbit", "rabbitmq"),
    ("spring-rabbit", "rabbitmq"),
    ("spring-boot-starter-activemq", "activemq"),
    ("spring-boot-starter-artemis", "activemq"),
    ("spring-kafka", "kafka"),
    ("spring-cloud-starter-bus-kafka", "kafka"),
    ("spring-cloud-starter-stream-kafka", "kafka"),
    ("spring-cloud-stream-binder-kafka", "kafka"),
];

/// Does a client library for one product talk to a server of the other?
fn speaks(client: &str, server: &str) -> bool {
    client == server || (client == "kafka" && server == "redpanda")
}

/// Infrastructure products, by the words their images are called by, and the
/// role and name of each.
const PRODUCTS: &[(&str, &str, &str)] = &[
    ("rabbitmq", "broker", "rabbitmq"),
    ("kafka", "broker", "kafka"),
    ("redpanda", "broker", "redpanda"),
    ("activemq", "broker", "activemq"),
    ("artemis", "broker", "activemq"),
    ("nats", "broker", "nats"),
    ("pulsar", "broker", "pulsar"),
    ("mosquitto", "broker", "mosquitto"),
    ("emqx", "broker", "emqx"),
    ("hivemq", "broker", "hivemq"),
    ("elasticmq", "broker", "elasticmq"),
    ("lavinmq", "broker", "lavinmq"),
    ("eureka", "registry", "eureka"),
    ("consul", "registry", "consul"),
    ("nacos", "registry", "nacos"),
    ("zookeeper", "registry", "zookeeper"),
    ("etcd", "registry", "etcd"),
    ("zipkin", "monitoring", "zipkin"),
    ("jaeger", "monitoring", "jaeger"),
    ("jaegertracing", "monitoring", "jaeger"),
    ("prometheus", "monitoring", "prometheus"),
    ("alertmanager", "monitoring", "alertmanager"),
    ("pushgateway", "monitoring", "prometheus"),
    ("grafana", "monitoring", "grafana"),
    ("loki", "monitoring", "loki"),
    ("promtail", "monitoring", "promtail"),
    ("opentelemetry", "monitoring", "opentelemetry"),
    ("otel", "monitoring", "opentelemetry"),
    ("logstash", "monitoring", "logstash"),
    ("kibana", "monitoring", "kibana"),
    ("fluentd", "monitoring", "fluentd"),
    ("filebeat", "monitoring", "filebeat"),
    ("graylog", "monitoring", "graylog"),
];

/// The infrastructure a service runs, from its image or the image its
/// Dockerfile builds on, else (for a compose or Helm service) its name. Every
/// word of the name has to be the product's or say nothing (`cp-kafka`,
/// `eureka-server`): `kafka-ui` and `kafka-consumer` are not the broker.
fn infrastructure(s: &Service) -> Option<Infra> {
    if datastore(s).is_some() {
        return None;
    }
    const PLAIN: [&str; 18] = [
        "server",
        "service",
        "broker",
        "cp",
        "slim",
        "ce",
        "native",
        "classic",
        "all",
        "in",
        "one",
        "collector",
        "contrib",
        "oss",
        "enterprise",
        "eclipse",
        "alpine",
        "cluster",
    ];
    let read = |name: &str| {
        let mut words = name.split(['-', '_', '.']).filter(|w| !w.is_empty() && !PLAIN.contains(w));
        let word = words.next()?;
        let (_, role, product) = PRODUCTS.iter().find(|(w, ..)| *w == word)?;
        // `kafka-service` is more likely an application that uses Kafka.
        if *role == "broker" && name.split(['-', '_', '.']).any(|w| w == "service") {
            return None;
        }
        words.all(|w| PRODUCTS.iter().any(|(o, _, p)| *o == w && p == product)).then_some(Infra { role, product })
    };
    let config = |name: &str| matches!(name, "config-server" | "configserver" | "spring-cloud-config-server").then_some(CONFIG);
    if let Some(image) = s.image.as_deref().or(s.from.as_deref()) {
        let repository = repository(image);
        let mut parts = repository.rsplit('/');
        let name = parts.next()?;
        // `eventuate-kafka` is Kafka when the service running it is called `kafka`.
        let called = || read(&s.name.to_ascii_lowercase()).filter(|i| name.split(['-', '_', '.']).any(|w| w == i.product));
        // `jaegertracing/all-in-one` is named by its publisher.
        return read(name).or_else(|| config(name)).or_else(called).or_else(|| read(parts.next().filter(|_| name == "all-in-one")?));
    }
    matches!(s.source, "compose" | "helm").then(|| read(&s.name.to_ascii_lowercase())).flatten()
}

/// Hosts a setting names, read more freely than for databases: each of a
/// comma-separated list of `host:port`, whatever the variable is called, and the
/// config server's name in the registry. A gateway's route to a service is not
/// a use of it.
fn infra_hosts_in(key: &str, value: &str) -> Hosts {
    // `ZUUL_ROUTES_…` sets the same property as `zuul.routes.…`.
    let name = key.replace(['-', '_', '.'], "").to_ascii_lowercase();
    if name.starts_with("zuulroutes") || name.starts_with("springcloudgateway") {
        return Vec::new();
    }
    if name == "springcloudconfigdiscoveryserviceid" {
        return vec![(value.to_ascii_lowercase(), None)];
    }
    let mut out = hosts_in(key, value);
    for part in value.split(',').map(str::trim) {
        if let Some((host, port)) = part.rsplit_once(':')
            && let Ok(port) = port.parse::<u16>()
            && !host.is_empty()
            && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            let found = (host.to_ascii_lowercase(), Some(port));
            if !out.contains(&found) {
                out.push(found);
            }
        }
    }
    out
}

/// Database engines, by a word their image (or service name) carries.
const ENGINES: &[(&str, &str)] = &[
    ("postgis", "postgres"),
    ("postgres", "postgres"),
    ("timescale", "postgres"),
    ("citus", "postgres"),
    ("yugabyte", "yugabyte"),
    ("cockroach", "cockroachdb"),
    ("mariadb", "mariadb"),
    ("mysql", "mysql"),
    ("mssql", "sqlserver"),
    ("sqlserver", "sqlserver"),
    ("oracle", "oracle"),
    ("mongo", "mongodb"),
    ("redis", "redis"),
    ("valkey", "valkey"),
    ("keydb", "keydb"),
    ("dragonfly", "dragonfly"),
    ("memcached", "memcached"),
    ("cassandra", "cassandra"),
    ("scylla", "scylla"),
    ("elasticsearch", "elasticsearch"),
    ("opensearch", "opensearch"),
    ("dynamodb", "dynamodb"),
    ("clickhouse", "clickhouse"),
    ("couchdb", "couchdb"),
    ("couchbase", "couchbase"),
    ("neo4j", "neo4j"),
    ("influxdb", "influxdb"),
    ("minio", "minio"),
];

/// The database a service runs, from its image or the image its Dockerfile
/// builds on, else (for a compose or Helm service) its name. Helpers that only
/// set one up or look at it (`-init`, `-setup`, `-migrator`, `-ui`) are not
/// the database.
fn datastore(s: &Service) -> Option<&'static str> {
    let name = s.name.to_ascii_lowercase();
    let helper = ["init", "setup", "migrate", "migrator", "migrations", "ui", "gui", "admin", "exporter", "client", "cli"]
        .iter()
        .any(|w| name.split(['-', '_', '.']).skip(1).any(|p| p == *w));
    if helper {
        return None;
    }
    let word = |text: &str| ENGINES.iter().find(|(w, _)| text.contains(w)).map(|(_, e)| *e);
    if let Some(image) = s.image.as_deref().or(s.from.as_deref()) {
        let repository = repository(image);
        // `fluentd-elasticsearch` sends logs to one.
        let ships = basename(&repository).split(['-', '_', '.']).any(|w| matches!(w, "fluentd" | "fluent" | "logstash" | "kibana"));
        return if ships { None } else { word(&repository) };
    }
    matches!(s.source, "compose" | "helm").then(|| word(&name)).flatten()
}

/// Hosts a setting names: every `scheme://[user@]host[:port]`, a libpq
/// `host=…`, or the whole value when it is a bare host in a variable whose
/// name says it holds one (`DB_HOST`, `REDIS_ADDR`, `spring.redis.host`).
fn hosts_in(key: &str, value: &str) -> Hosts {
    let mut out = Vec::new();
    let host_port = |text: &str| {
        let end = text.find(['/', '?', ',', ';', ' ', '"', '\'']).unwrap_or(text.len());
        let authority = &text[..end];
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = match authority.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p.parse().ok()),
            _ => (authority, None),
        };
        let ok = !host.is_empty() && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        ok.then(|| (host.to_ascii_lowercase(), port))
    };
    for (i, _) in value.match_indices("://") {
        out.extend(host_port(&value[i + 3..]));
    }
    for (i, _) in value.match_indices("host=") {
        if i == 0 || value.as_bytes()[i - 1] == b' ' {
            out.extend(host_port(&value[i + 5..]));
        }
    }
    let upper = key.to_ascii_uppercase();
    let holds_host = ["HOST", "ADDR", "SERVER", "ENDPOINT"].iter().any(|w| upper.contains(w));
    if out.is_empty() && holds_host && !value.contains(char::is_whitespace) {
        out.extend(host_port(value));
    }
    out
}

/// A setting with its secrets hidden: `user:secret@host` -> `user:***@host`,
/// `token@host` after a scheme -> `***@host`, wherever they are in the value, and
/// the values of `password=`, `token=` and the like. In doubt it hides too much.
/// Only secrets a URL may not hold unescaped can show in part: `/`, `?`, `;` or a
/// space right after digits (`user:1/x@host`), or any of these or a `,` after an `@`.
pub(crate) fn redact(value: &str) -> String {
    // No address is this long, and reading one takes time that grows with its square.
    if value.len() > 8192 {
        return "***".into();
    }
    let mut out = String::new();
    for (i, part) in value.split("://").enumerate() {
        if i > 0 {
            out.push_str("://");
        }
        hide_userinfo(part, i > 0, &mut out);
    }
    hide_parameters(&out)
}

/// Hide the credentials of each address in `rest`, a list like
/// `user:secret@host:1/path,host:2`. After a scheme (`url`) a lone name before
/// the `@` is a token.
fn hide_userinfo(mut rest: &str, mut url: bool, out: &mut String) {
    let quote = |c: char| c.is_whitespace() || matches!(c, '"' | '\'');
    let ends = |c: char| quote(c) || matches!(c, ',' | ';');
    let host_ends = |c: char| ends(c) || matches!(c, '/' | '?');
    // Up to the end of an address, its separator included.
    let upto = |text: &str, from: usize| text[from..].char_indices().find(|(_, c)| ends(*c)).map_or(text.len(), |(i, c)| from + i + c.len_utf8());
    while !rest.is_empty() {
        let host = &rest[..rest.find(host_ends).unwrap_or(rest.len())];
        let end = upto(rest, host.len());
        // `host` or `host:port`. A secret may hold a comma, though: then an `@` with no user follows.
        let next = &rest[end..upto(rest, end)];
        let split = (url || host.contains(':')) && rest[..end].ends_with(',') && next.split_once('@').is_some_and(|(user, _)| !user.contains(':'));
        let port = host.split_once(':').is_none_or(|(_, p)| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()));
        if split || !port || host.contains('@') {
            let within = if url { rest } else { &rest[..rest.find(quote).unwrap_or(rest.len())] };
            // The last `@` before the host, as a secret may hold one too.
            let at = within.match_indices('@').map(|(i, _)| i).find(|i| {
                let after = &within[i + 1..];
                !after[..after.find(host_ends).unwrap_or(after.len())].contains('@')
            });
            if let Some(at) = at {
                match rest[..at].find(':') {
                    Some(colon) => {
                        out.push_str(&rest[..colon + 1]);
                        out.push_str("***");
                    }
                    None if url => out.push_str("***"),
                    None => out.push_str(&rest[..at]),
                }
                let done = upto(rest, at);
                out.push_str(&rest[at..done]);
                url &= rest[..done].ends_with(',');
                rest = &rest[done..];
                continue;
            }
        }
        out.push_str(&rest[..end]);
        url &= rest[..end].ends_with(',');
        rest = &rest[end..];
    }
}

/// Hide the values of secret parameters: `password=x`, `sasl.token = "x"`, and
/// in JSON `"password": "x"`.
fn hide_parameters(text: &str) -> String {
    // ASCII only, so the indices are the same in both.
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut last = 0;
    for (i, sign) in lower.match_indices(['=', ':']) {
        if i < last {
            continue;
        }
        let before = lower[..i].trim_end();
        let quoted = before.ends_with(['"', '\'']);
        let name = before.trim_end_matches(['"', '\'']);
        if (sign == ":" && !quoted) || !crate::secrets::names_secret(name) {
            continue;
        }
        let rest = &text[i + 1..];
        let value = rest.trim_start();
        let start = i + 1 + rest.len() - value.len();
        let (start, end) = match value.chars().next() {
            Some(q @ ('"' | '\'')) => {
                let mut escaped = false;
                let close = value[1..].char_indices().find(|(_, c)| {
                    let found = *c == q && !escaped;
                    escaped = *c == '\\' && !escaped;
                    found
                });
                (start + 1, close.map_or(text.len(), |(e, _)| start + 1 + e))
            }
            _ if sign == ":" => (start, value.find([',', '}']).map_or(text.len(), |e| start + e)),
            // Anything else may be part of the secret.
            _ => (start, value.find([' ', ';', '&']).map_or(text.len(), |e| start + e)),
        };
        if end > start {
            out.push_str(&text[last..start]);
            out.push_str("***");
            last = end;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// Does the endpoint have a handler (a route a server declares, not a URL a client calls)?
fn graph_serves(graph: &Graph, endpoint: &str) -> bool {
    graph.edges.iter().any(|e| e.kind == EdgeKind::Serves && e.from == endpoint)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(list: &[(&str, &str)]) -> Vec<ConfigFile> {
        list.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect()
    }

    const COMPOSE: &str = r#"
services:
  order_app:
    build:
      context: ./services/order
    container_name: order_service
    ports: ["8001:8001"]
    environment:
      PRODUCT_URL: http://product_service:${PRODUCT_PORT:-8008}
    env_file: ./services/order/.env
  product_app:
    build: ./services/product
    container_name: product_service
    ports:
      - "127.0.0.1:8008:8008"
  db:
    image: postgres:15
"#;

    #[test]
    fn compose_services_hosts_ports_and_env() {
        let s = discover(&files(&[
            ("docker-compose.yml", COMPOSE),
            ("services/order/.env.example", "PRODUCT_URL=http://localhost:8008\nTIMEOUT=5\n"),
            ("services/order/Dockerfile", "FROM python\nENV TIMEOUT=10\n"),
            ("services/product/package.json", "{}"),
            ("web/package.json", "{}"),
        ]));
        let names: Vec<(&str, &str)> = s.list.iter().map(|s| (s.name.as_str(), s.source)).collect();
        assert_eq!(names, [("order_app", "compose"), ("product_app", "compose"), ("db", "compose"), ("web", "package")]);
        let order = &s.list[0];
        assert_eq!(order.root.as_deref(), Some("services/order"));
        assert!(order.hosts.contains("order_service"));
        assert_eq!(order.ports, BTreeSet::from([8001]));
        let urls: Vec<&str> = order.env["PRODUCT_URL"].iter().map(|s| s.value.as_str()).collect();
        assert_eq!(urls, ["http://product_service:8008", "http://localhost:8008"]);
        assert_eq!(order.env["PRODUCT_URL"][0].at, location("docker-compose.yml", 9, 20));
        let timeouts: Vec<&str> = order.env["TIMEOUT"].iter().map(|s| s.value.as_str()).collect();
        assert_eq!(timeouts, ["5", "10"]);
        assert_eq!(s.list[1].ports, BTreeSet::from([8008]));
        assert_eq!(s.list[2].image.as_deref(), Some("postgres:15"));
        assert_eq!(s.of_file("services/order/app/main.py").map(|s| s.name.as_str()), Some("order_app"));
        assert!(s.of_file("scripts/x.py").is_none());
    }

    #[test]
    fn services_that_name_a_database_host_persist_to_it() {
        let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      SPRING_DATASOURCE_URL: jdbc:mysql://mysql/orders
      REDIS_HOST: redis
      CACHE_URL: redis://${CACHE_USER:-app}:pw@redis:6379
      CACHE_TTL: "60"
  billing:
    build: ./billing
    environment:
      DATABASE_URL: postgres://billing:hunter2@localhost:5433/billing?sslmode=disable
  mysql:
    build: ./mysql
  mysql-init:
    image: mysql:8
    environment:
      MYSQL_HOST: mysql
  redis:
    image: docker.io/library/redis:7@sha256:abc
  pg:
    image: bitnami/postgresql:16
    ports: ["5433:5432"]
  web:
    image: nginx:1.27
  worker:
    build: ./worker
    depends_on:
      redis:
        condition: service_healthy
      web: {}
"#;
        let s = discover(&files(&[
            ("docker-compose.yml", compose),
            ("orders/Dockerfile", "FROM eclipse-temurin:21\n"),
            ("orders/src/main/resources/application.yml", "spring:\n  data:\n    mongodb:\n      uri: ${MONGO_URI:mongodb://mongo:27017/orders}\n"),
            ("billing/Dockerfile", "FROM node:22\n"),
            ("mysql/Dockerfile", "FROM --platform=linux/amd64 mysql:8.0 AS db\n"),
        ]));
        let engines: Vec<(&str, Option<&str>)> = s.list.iter().map(|s| (s.name.as_str(), datastore(s))).collect();
        assert_eq!(
            engines,
            [
                ("orders", None),
                ("billing", None),
                ("mysql", Some("mysql")),
                ("mysql-init", None),
                ("redis", Some("redis")),
                ("pg", Some("postgres")),
                ("web", None),
                ("worker", None)
            ]
        );
        let mut graph = Graph {
            schema_version: String::new(),
            workspace: marco_graph::Workspace { root: String::new(), files: 0, recognizers: Vec::new() },
            nodes: Vec::new(),
            edges: Vec::new(),
            state_machines: Vec::new(),
        };
        s.append(&mut graph, &zuul::Gateways::default());
        let edges: Vec<(&str, &str, Vec<String>)> = graph
            .edges
            .iter()
            .filter(|e| e.kind == EdgeKind::PersistsTo)
            .map(|e| {
                let config = e.attrs["config"].as_array().unwrap();
                (
                    e.from.as_str(),
                    e.to.as_str(),
                    config.iter().map(|c| format!("{}={}", c["variable"].as_str().unwrap(), c["value"].as_str().unwrap())).collect(),
                )
            })
            .collect();
        assert_eq!(
            edges,
            [
                ("service:billing", "service:pg", vec!["DATABASE_URL=postgres://billing:***@localhost:5433/billing?sslmode=disable".to_string()]),
                // A helper that sets the database up uses it too.
                ("service:mysql-init", "service:mysql", vec!["MYSQL_HOST=mysql".to_string()]),
                ("service:orders", "service:mysql", vec!["SPRING_DATASOURCE_URL=jdbc:mysql://mysql/orders".to_string()]),
                ("service:orders", "service:redis", vec!["CACHE_URL=redis://app:***@redis:6379".to_string(), "REDIS_HOST=redis".to_string()]),
                ("service:worker", "service:redis", vec!["depends_on=redis".to_string()]),
            ]
        );
        let worker = graph.edges.iter().find(|e| e.from == "service:worker").unwrap();
        assert_eq!(worker.provenance.confidence, Confidence::Medium);
        let mysql = graph.nodes.iter().find(|n| n.id == "service:mysql").unwrap();
        assert_eq!(mysql.attrs["datastore"], "mysql");
        // No service is named `mongo`, so the default URI names nothing.
        assert!(!graph.edges.iter().any(|e| e.to == "service:mongo"));
    }

    #[test]
    fn hosts_in_settings_and_redaction() {
        assert_eq!(hosts_in("X", "redis://:pw@cache:6379/0"), [("cache".to_string(), Some(6379))]);
        assert_eq!(hosts_in("DSN", "host=db port=5432 dbname=x"), [("db".to_string(), None)]);
        assert_eq!(hosts_in("DB_HOST", "db:5432"), [("db".to_string(), Some(5432))]);
        assert!(hosts_in("DB_NAME", "db").is_empty());
        assert!(hosts_in("GREETING", "hello world").is_empty());
        assert_eq!(redact("mongodb://u:p@a,b/x"), "mongodb://u:***@a,b/x");
        assert_eq!(redact("Server=db;User=sa;Password=Secret1;"), "Server=db;User=sa;Password=***;");
        for (value, want) in [
            ("http://svc/x", "http://svc/x"),
            ("kafka:9092,other:9092", "kafka:9092,other:9092"),
            ("http://a:8080/x?y=me@home", "http://a:8080/x?y=me@home"),
            ("app:hunter2@rabbit:5672,app:hunter2@rabbit2:5672", "app:***@rabbit:5672,app:***@rabbit2:5672"),
            ("nats://s3cr3t@nats:4222,nats://s3cr3t@nats2:4222", "nats://***@nats:4222,nats://***@nats2:4222"),
            ("amqp://app:pa/ss@rabbit/shop", "amqp://app:***@rabbit/shop"),
            ("rabbit:5672?pwd=x&ssl=true&token=y", "rabbit:5672?pwd=***&ssl=true&token=***"),
            ("Login required username=\"u\" password=\"a b\";", "Login required username=\"u\" password=\"***\";"),
            ("Password=é;Host=db;password = z", "Password=***;Host=db;password = ***"),
            ("{\"host\": \"mq\", \"password\": \"x,\\\"y\", \"pin\": 1}", "{\"host\": \"mq\", \"password\": \"***\", \"pin\": 1}"),
            // Several addresses in one value, however they are separated.
            ("-Da=amqp://app:one@mq:1 -Db=nats://app:two@mq2:2", "-Da=amqp://app:***@mq:1 -Db=nats://app:***@mq2:2"),
            ("amqp://app:one@mq:1;amqp://app:two@mq:2", "amqp://app:***@mq:1;amqp://app:***@mq:2"),
            ("amqp://mq:1/v,app:two@mq:2/v,app:three@mq", "amqp://mq:1/v,app:***@mq:2/v,app:***@mq"),
            // Secrets with separators in them.
            ("amqp://app:x,tail@mq:1,amqp://mq:2", "amqp://app:***@mq:1,amqp://mq:2"),
            ("amqp://app:12,tail@mq:1", "amqp://app:***@mq:1"),
            ("nats://to,ken@mq:1", "nats://***@mq:1"),
            ("amqp://app:p@ss@mq:1", "amqp://app:***@mq:1"),
            ("amqp://app:a b;c@mq:1", "amqp://app:***@mq:1"),
            ("app:x,tail@mq:1", "app:***@mq:1"),
            ("jdbc:oracle:thin:scott/tiger@db:1521", "jdbc:***@db:1521"),
            ("mq:1?password=abc,tail", "mq:1?password=***"),
            ("host=mq password=abc'tail x=1", "host=mq password=*** x=1"),
            // Nothing to hide.
            ("ops@example.com", "ops@example.com"),
            ("jdbc:postgresql://db:5432/orders?ssl=true", "jdbc:postgresql://db:5432/orders?ssl=true"),
            ("PLAINTEXT://kafka:9092,HOST://localhost:29092", "PLAINTEXT://kafka:9092,HOST://localhost:29092"),
            ("-Xmx1g -Dzone=http://eureka:8761/eureka/", "-Xmx1g -Dzone=http://eureka:8761/eureka/"),
        ] {
            assert_eq!(redact(value), want);
        }
    }

    #[test]
    fn no_part_of_a_secret_is_shown() {
        let plain = [
            "LEAK", "a,LEAK", "a;LEAK", "a@LEAK", "a:LEAK", "a/LEAK", "a?LEAK", "a#LEAK", "1#LEAK", "a@b#LEAK", "é%LEAK", "1,LEAK", "a}LEAK",
            "a=LEAK", "//LEAK",
        ];
        let spaced = ["a LEAK", "a'LEAK", "a\"LEAK", "a, LEAK"];
        let urls = [
            "amqp://app:{}@mq:5672",
            "amqp://app:{}@mq/shop?x=1",
            "amqp://mq:1,app:{}@mq2:2",
            "amqp://app:{}@mq:1,app:{}@mq2:2",
            "amqp://app:{}@mq:1;amqp://app:{}@mq2:2",
            "-Da=http://a:1/x -Db=amqp://app:{}@mq -Dc=amqp://:{}@mq",
        ];
        let bare = ["app:{}@mq:5672", "app:{}@mq:5672,app:{}@mq2"];
        let check = |template: &str, secret: &str| {
            let shown = redact(&template.replace("{}", secret));
            assert!(!shown.contains("LEAK") && shown.contains("mq"), "{template} with {secret}: {shown}");
        };
        for secret in plain {
            urls.iter().chain(&bare).for_each(|t| check(t, secret));
        }
        for secret in spaced {
            urls.iter().for_each(|t| check(t, secret));
        }
        for secret in ["LEAK", "a,LEAK", "a'LEAK", "a\"LEAK", "a}LEAK", "a@LEAK", "a:LEAK", "a=LEAK"] {
            ["mq:1?password={}", "host=mq;Password={};x=1", "amqp://mq?token={}&x=1", "host=mq api_key = {}"].iter().for_each(|t| check(t, secret));
        }
    }

    #[test]
    fn urls_expand_through_the_callers_environment() {
        let s = discover(&files(&[("docker-compose.yml", COMPOSE)]));
        let e = s.expand("services/order/a.py", "{env:PRODUCT_URL}/api/products/{id}");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "http://product_service:8008/api/products/{id}");
        assert_eq!(e[0].via[0].0, "PRODUCT_URL");
        let t = s.target(&e[0].url).unwrap();
        assert_eq!((t.service.name.as_str(), t.by_name), ("product_app", true));
        // Not set for this service: the default in code, else the name.
        assert_eq!(s.expand("services/product/a.js", "{env:PRODUCT_URL=http://localhost:8008}/x")[0].url, "http://localhost:8008/x");
        assert_eq!(s.expand("services/product/a.js", "{env:PRODUCT_URL}/x")[0].url, "{PRODUCT_URL}/x");
        let t = s.target("http://localhost:8008/x").unwrap();
        assert_eq!((t.service.name.as_str(), t.by_name), ("product_app", false));
        assert!(s.target("https://api.example.com/x").is_none());
        assert!(s.target("http://localhost:9999/x").is_none());
    }

    #[test]
    fn an_unknown_value_after_a_port_starts_the_path() {
        let host = |url| host_port(url).map(|(h, p)| format!("{h} {p:?}"));
        assert_eq!(host("http://localhost:8081{path}").as_deref(), Some("localhost Some(8081)"));
        assert_eq!(host("http://orders:8081{path}/x").as_deref(), Some("orders Some(8081)"));
        // The rest of a port, or of a host.
        assert_eq!(host("http://localhost:80{n}"), None);
        assert_eq!(host("http://orders{path}"), None);
        assert_eq!(host("http://{host}:8081/x"), None);
    }

    #[test]
    fn helm_charts_join_the_service_they_deploy() {
        let s = discover(&files(&[
            ("orders/Dockerfile", "FROM x\n"),
            ("deploy/charts/orders/Chart.yaml", "apiVersion: v2\nname: orders\n"),
            (
                "deploy/charts/orders/values.yaml",
                "image:\n  repository: registry/orders\nenv:\n  - name: PAYMENTS_URL\n    value: http://payments.shop.svc.cluster.local:8080\nextraEnv:\n  LOG_LEVEL: info\n",
            ),
            ("deploy/charts/payments/Chart.yaml", "name: payments\n"),
        ]));
        let names: Vec<(&str, &str)> = s.list.iter().map(|s| (s.name.as_str(), s.source)).collect();
        assert_eq!(names, [("orders", "dockerfile"), ("payments", "helm")]);
        let e = s.expand("orders/src/client.ts", "{env:PAYMENTS_URL}/charge");
        assert_eq!(e[0].url, "http://payments.shop.svc.cluster.local:8080/charge");
        assert_eq!(e[0].via[0].1.at, location("deploy/charts/orders/values.yaml", 5, 12));
        assert_eq!(s.target(&e[0].url).unwrap().service.name, "payments");
        assert_eq!(s.list[0].env["LOG_LEVEL"][0].value, "info");
    }

    #[test]
    fn a_monorepo_image_keeps_its_packages_and_names_stay_unique() {
        let compose = "services:\n  web:\n    build:\n      context: ../..\n      dockerfile: deploy/web/Dockerfile\n    environment:\n      API_URL: http://api:8000\n";
        let s = discover(&files(&[
            ("deploy/web/compose.yaml", compose),
            ("deploy/web/Dockerfile", "FROM node\n"),
            ("apps/web/package.json", "{}"),
            ("apps/server/package.json", "{}"),
            ("docs/package.json", "{}"),
            ("apps/docs/package.json", "{}"),
        ]));
        let names: Vec<(&str, Option<&str>)> = s.list.iter().map(|s| (s.name.as_str(), s.root.as_deref())).collect();
        assert_eq!(
            names,
            [
                ("web", Some("")),
                ("docs", Some("apps/docs")),
                ("server", Some("apps/server")),
                ("apps-web", Some("apps/web")),
                ("docs-2", Some("docs"))
            ]
        );
        // A package's code reads the environment of the image built around it.
        assert_eq!(s.expand("apps/server/src/client.ts", "{env:API_URL}/x")[0].url, "http://api:8000/x");
        assert_eq!(s.of_file("apps/server/src/client.ts").map(|s| s.name.as_str()), Some("server"));
    }

    fn roots(s: &Services) -> Vec<(&str, Option<&str>)> {
        s.list.iter().map(|s| (s.name.as_str(), s.root.as_deref())).collect()
    }

    #[test]
    fn an_image_built_from_a_builds_output_runs_that_module() {
        let roots = |list: &[(&str, &str)]| discover(&files(list)).list.into_iter().map(|s| (s.name, s.root)).collect::<Vec<_>>();
        let of = |name: &str, root: &str| (name.to_string(), Some(root.to_string()));
        let compose = "services:\n  one:\n    build: ../../orders/target\n  two:\n    build:\n      context: ../../stock/build/libs\n  three:\n    build: ../../web/build\n";
        let got = roots(&[
            ("build/docker/docker-compose.yml", compose),
            ("orders/pom.xml", ""),
            ("orders/src/main/docker/Dockerfile", "FROM openjdk\n"),
            ("pom.xml", ""),
            ("stock/build.gradle.kts", ""),
            ("web/pom.xml", ""),
        ]);
        // Maven does not write to `build`: that one is the project's own folder.
        assert_eq!(got[..3], [of("one", "orders"), of("two", "stock"), of("three", "web/build")]);
        assert!(!got[3..].iter().any(|(_, root)| matches!(root.as_deref(), Some("orders" | "stock"))), "{got:?}");

        let compose = "services:\n  app:\n    build: ./target\n";
        assert_eq!(roots(&[("docker-compose.yml", compose), ("pom.xml", "")])[0], of("app", ""));
        assert_eq!(roots(&[("docker-compose.yml", compose), ("pom.xml", ""), ("a/pom.xml", "")])[0], of("app", "target"));
        // A module that is only called `target`.
        assert_eq!(roots(&[("docker-compose.yml", compose), ("pom.xml", ""), ("target/package.json", "")])[0], of("app", "target"));

        // Folders of the project's own in `build`, beside Gradle's.
        let compose = "services:\n  db:\n    build: ./postgres\n  proxy:\n    build: .\n  api:\n    build: ../libs\n";
        let got = roots(&[("build/docker/docker-compose.yml", compose), ("build.gradle", "")]);
        assert_eq!(got[..3], [of("db", "build/docker/postgres"), of("proxy", "build/docker"), of("api", "")]);
        let got = roots(&[("build/docker-compose.yml", "services:\n  proxy:\n    build: .\n"), ("build.gradle", "")]);
        assert_eq!(got[0], of("proxy", "build"));
    }

    #[test]
    fn a_compose_image_joins_the_folder_it_is_built_from() {
        let compose = "services:\n  orders:\n    image: shop/order-service:1.0\n    environment:\n      STOCK_URL: http://shop-stock:80\n  shop-stock:\n    image: shop/inventory\n  reminder:\n    image: shop/reminders\n  proxy:\n    image: nginx:1.27\n  agent:\n    image: vendor/collector\n  db:\n    image: postgres\n";
        let s = discover(&files(&[
            ("docker-compose.yml", compose),
            ("order-service/pom.xml", ""),
            ("stock/Dockerfile", "FROM x\n"),
            ("remainder/pom.xml", ""),
            ("remainder/src/main/resources/application.yml", "spring.application.name: reminder\n"),
            // Named like services that run someone else's image: not joined by that alone.
            ("agent/package.json", "{}"),
            ("db/package.json", "{}"),
        ]));
        assert_eq!(
            roots(&s),
            [
                ("orders", Some("order-service")),
                ("shop-stock", Some("stock")),
                ("reminder", Some("remainder")),
                ("proxy", None),
                ("agent", None),
                ("db", None),
                ("agent-2", Some("agent")),
                ("db-2", Some("db")),
            ]
        );
        // The folder's code reads the compose service's environment, and answers to both names.
        assert_eq!(s.expand("order-service/src/A.java", "{env:STOCK_URL}/x")[0].url, "http://shop-stock:80/x");
        assert_eq!(s.target("http://order-service/x").map(|t| t.service.name.as_str()), Some("orders"));

        // Someone else's image is not built from a folder of the same name.
        let ui = ("ui/package.json", "{}");
        let s = discover(&files(&[("docker-compose.yml", "services:\n  temporal-ui:\n    image: temporalio/ui\n"), ui, ("api/go.mod", "")]));
        assert_eq!(roots(&s), [("temporal-ui", None), ("api", Some("api")), ("ui", Some("ui"))]);

        // Two services of one image: the code is the one's called like its folder, or that has a port.
        let compose = "services:\n  orders:\n    image: shop/orders\n  orders-migrate:\n    image: shop/orders\n    command: migrate\n";
        let s = discover(&files(&[("docker-compose.yml", compose), ("orders/Dockerfile", "")]));
        assert_eq!(roots(&s), [("orders", Some("orders")), ("orders-migrate", Some("orders"))]);
        assert_eq!(s.of_file("orders/a.py").map(|s| s.name.as_str()), Some("orders"));

        // One prefix before the names of several folders.
        let compose = "services:\n  a:\n    image: shop/basic-orders\n  b:\n    image: shop/basic-carts\n  c:\n    image: other/my-users\n";
        let s = discover(&files(&[("docker-compose.yml", compose), ("orders/pom.xml", ""), ("carts/pom.xml", ""), ("users/pom.xml", "")]));
        assert_eq!(roots(&s), [("a", Some("orders")), ("b", Some("carts")), ("c", None), ("users", Some("users"))]);
    }

    #[test]
    fn a_docker_folder_belongs_to_the_module_around_it() {
        let s = discover(&files(&[
            ("pom.xml", ""),
            ("docker/Dockerfile", "FROM x\n"),
            ("orders/pom.xml", ""),
            ("orders/src/main/docker/Dockerfile", "FROM x\nENV PORT=1\n"),
            ("web/package.json", "{}"),
            ("web/docker/Dockerfile", "FROM node\n"),
            ("web/nginx/Dockerfile", "FROM nginx\n"),
        ]));
        // The one shared by every module is not a service.
        assert_eq!(roots(&s), [("orders", Some("orders")), ("web", Some("web")), ("nginx", Some("web/nginx"))]);
        assert_eq!(s.list[0].env["PORT"][0].value, "1");
        // A root with code of its own beside other packages is a service.
        let s = discover(&files(&[("package.json", "{}"), ("docs/package.json", "{}"), ("docker/Dockerfile", "FROM node\n")]));
        assert_eq!(roots(&s), [("app", Some("")), ("docs", Some("docs"))]);
        assert_eq!(s.of_file("src/a.ts").map(|s| s.name.as_str()), Some("app"));
        // One module: its Dockerfile deploys it. No manifest at all: the folder is all there is.
        assert_eq!(roots(&discover(&files(&[("go.mod", ""), ("docker/Dockerfile", "")]))), [("app", Some(""))]);
        assert_eq!(roots(&discover(&files(&[("docker/Dockerfile", "")]))), [("docker", Some("docker"))]);
    }

    #[test]
    fn a_config_server_hands_files_to_the_services_they_name() {
        let s = discover(&files(&[
            ("docker-compose.yml", "services:\n  config:\n    build: ./config\n  orders:\n    build: ./orders\n  mongo:\n    image: mongo\n"),
            ("config/src/main/resources/application.yml", "spring.cloud.config.server.native.search-locations: classpath:/shared\n"),
            ("config/src/main/resources/shared/application.yml", "stock.url: http://everyone\nusers.url: http://users\n"),
            (
                "config/src/main/resources/shared/orders.yml",
                "stock.url: http://stock\nspring.data.mongodb.host: mongo\n---\nspring.profiles: dev\nstock.url: http://stock-dev\n",
            ),
            ("config/src/main/resources/shared/orders-docker.yml", "stock.url: http://stock-docker\n"),
            ("config/src/main/resources/other/orders.yml", "users.url: http://not-served\n"),
            ("orders/src/main/resources/application.yml", "stock.url: http://localhost\n"),
        ]));
        let first = |name: &str| s.expand("orders/src/A.java", &format!("{{env:{name}}}"))[0].url.clone();
        assert_eq!(first("stock.url"), "http://stock");
        assert_eq!(first("users.url"), "http://users");
        // No profile first, then the file's other documents, then a profile's file.
        let all: Vec<String> = s.expand("orders/src/A.java", "{env:stock.url}").into_iter().map(|e| e.url).collect();
        assert_eq!(all, ["http://stock", "http://stock-dev", "http://stock-docker", "http://everyone", "http://localhost"]);
        assert_eq!(s.of_file("config/src/main/resources/shared/orders.yml").map(|s| s.name.as_str()), Some("orders"));
        assert_eq!(s.of_file("config/src/main/resources/other/orders.yml").map(|s| s.name.as_str()), Some("config"));
        assert!(s.list[0].props.keys().all(|k| k.starts_with("spring.cloud")), "the server does not read what it serves");
        let links: Vec<(String, String)> = s.persists().into_iter().map(|e| (e.from, e.to)).collect();
        assert_eq!(links, [("service:orders".to_string(), "service:mongo".to_string())]);
    }

    /// `from -> to (confidence): variables` of every `uses` edge.
    fn uses(s: &Services) -> Vec<String> {
        let short = |id: &str| id.trim_start_matches("service:").to_string();
        s.uses()
            .iter()
            .map(|e| {
                let vars: Vec<&str> = e.attrs["config"].as_array().unwrap().iter().map(|c| c["variable"].as_str().unwrap()).collect();
                format!("{} -> {} ({:?}): {}", short(&e.from), short(&e.to), e.provenance.confidence, vars.join(", "))
            })
            .collect()
    }

    #[test]
    fn images_say_what_infrastructure_a_service_is() {
        let of = |image: &str| {
            let s = discover(&files(&[("docker-compose.yml", &format!("services:\n  x:\n    image: {image}\n"))]));
            s.infra.get(&0).map(|i| format!("{} {}", i.role, i.product))
        };
        for (image, want) in [
            ("rabbitmq:3-management", "broker rabbitmq"),
            ("confluentinc/cp-kafka:7.5.0", "broker kafka"),
            ("apache/activemq-artemis", "broker activemq"),
            ("hashicorp/consul:1.18", "registry consul"),
            ("shop/eureka-server", "registry eureka"),
            ("shop/config-server", "config spring-cloud-config"),
            ("jaegertracing/all-in-one:1.57", "monitoring jaeger"),
            ("otel/opentelemetry-collector-contrib", "monitoring opentelemetry"),
            ("prom/prometheus", "monitoring prometheus"),
        ] {
            assert_eq!(of(image).as_deref(), Some(want), "{image}");
        }
        let s = discover(&files(&[("docker-compose.yml", "services:\n  kafka:\n    image: vendor/eventuate-kafka\n")]));
        assert_eq!(s.infra[&0].product, "kafka");
        // Tools for it and applications named after it are not it; a database stays one.
        for image in [
            "provectuslabs/kafka-ui",
            "confluentinc/cp-kafka-connect",
            "shop/kafka-consumer",
            "shop/kafka-service",
            "prom/node-exporter",
            "elasticsearch:8",
            "nginx",
        ] {
            assert_eq!(of(image), None, "{image}");
        }
    }

    #[test]
    fn services_use_the_infrastructure_their_settings_name() {
        let compose = r#"
services:
  orders:
    build: ./orders
    environment:
      KAFKA_BROKERS: kafka:9092,other:9092
      OTEL_EXPORTER_OTLP_ENDPOINT: http://jaeger:4317
      AMQP_URL: amqp://app:hunter2@rabbit:5672/shop
  worker:
    build: ./worker
    depends_on: [kafka]
    links: ["rabbit:queue", kafka]
  edge:
    build: ./edge
    environment:
      SPRING_CLOUD_GATEWAY_ROUTES_0_URI: http://jaeger:16686
  kafka:
    image: apache/kafka
    environment:
      KAFKA_ADVERTISED_LISTENERS: PLAINTEXT://kafka:9092
      KAFKA_ZOOKEEPER_CONNECT: zookeeper:2181
  zookeeper:
    image: zookeeper
  rabbit:
    image: rabbitmq
  jaeger:
    image: jaegertracing/all-in-one
"#;
        let s = discover(&files(&[
            ("docker-compose.yml", compose),
            // A route to it, not a use of it.
            ("edge/src/main/resources/application.yml", "zuul.routes.traces.url: http://jaeger:16686\n"),
        ]));
        assert_eq!(
            uses(&s),
            [
                "kafka -> zookeeper (High): KAFKA_ZOOKEEPER_CONNECT",
                "orders -> jaeger (High): OTEL_EXPORTER_OTLP_ENDPOINT",
                "orders -> kafka (High): KAFKA_BROKERS",
                "orders -> rabbit (High): AMQP_URL",
                "worker -> kafka (Medium): depends_on",
                "worker -> rabbit (Medium): depends_on",
            ]
        );
        let amqp = s.uses().into_iter().find(|e| e.to == "service:rabbit").unwrap();
        assert_eq!(amqp.attrs["config"][0]["value"], "amqp://app:***@rabbit:5672/shop");
        assert!(s.persists().is_empty());
    }

    #[test]
    fn a_build_file_says_which_server_and_which_client_a_service_is() {
        let pom = |artifacts: &[&str]| {
            let of = |a: &&str| format!("<dependency>\n<artifactId>{a}</artifactId>\n</dependency>\n");
            format!("<project><dependencies>\n{}</dependencies></project>", artifacts.iter().map(of).collect::<String>())
        };
        let config = pom(&["spring-cloud-config-server"]);
        let eureka = pom(&["spring-cloud-starter-netflix-eureka-server", "spring-cloud-starter-config"]);
        let orders = pom(&["spring-cloud-starter-config", "spring-cloud-starter-netflix-eureka-client", "spring-cloud-starter-bus-amqp"]);
        let users = "dependencies {\n  // implementation 'x:spring-cloud-starter-config'\n  implementation(\"x:spring-cloud-starter-netflix-eureka-client:1\")\n}\n";
        let mut list = vec![
            ("docker-compose.yml", "services:\n  rabbit:\n    image: rabbitmq\n"),
            ("config/pom.xml", config.as_str()),
            ("config/src/main/resources/application.yml", "spring.cloud.config.server.native.search-locations: classpath:/shared\n"),
            ("config/src/main/resources/shared/application.yml", "spring.rabbitmq.host: rabbit\n"),
            ("registry/pom.xml", eureka.as_str()),
            ("registry/src/main/resources/application.yml", "server.port: 8761\n"),
            ("orders/pom.xml", orders.as_str()),
            ("orders/src/main/resources/application.yml", "eureka.client.serviceUrl.defaultZone: http://localhost:8761/eureka/\n"),
            ("users/build.gradle", users),
            // Handed the broker's host like all of them, with no library that reads it.
            ("users/src/main/resources/application.yml", "a: b\n"),
        ];
        let s = discover(&files(&list));
        assert_eq!(
            uses(&s),
            [
                "orders -> config (Medium): library",
                "orders -> rabbit (High): spring.rabbitmq.host",
                "orders -> registry (High): eureka.client.serviceUrl.defaultZone",
                "registry -> config (Medium): library",
                "users -> registry (Medium): library",
            ]
        );
        let library = s.uses().into_iter().find(|e| e.from == "service:users").unwrap();
        assert_eq!(library.locations, [location("users/build.gradle", 3, 1)]);

        // Handed settings stand for a product without a known library, and for one
        // whose library speaks its protocol.
        let handed =
            "spring.kafka.bootstrap-servers: panda:9092\nopentracing.jaeger.udp-sender.host: jaeger\nspring.activemq.broker-url: tcp://mq:61616\n";
        let kafka = pom(&["spring-cloud-starter-config", "spring-kafka"]);
        let found = uses(&discover(&files(&[
            (
                "docker-compose.yml",
                "services:\n  panda:\n    image: redpandadata/redpanda\n  jaeger:\n    image: jaegertracing/all-in-one\n  mq:\n    image: apache/activemq-classic\n",
            ),
            list[1],
            list[2],
            ("config/src/main/resources/shared/application.yml", handed),
            ("orders/pom.xml", kafka.as_str()),
            ("orders/src/main/resources/application.yml", "a: b\n"),
        ])));
        assert_eq!(
            found,
            [
                "orders -> config (Medium): library",
                "orders -> jaeger (High): opentracing.jaeger.udp-sender.host",
                "orders -> panda (High): spring.kafka.bootstrap-servers"
            ]
        );

        // Turned off, or two servers it could be: no link from the library alone.
        list[9] = ("users/src/main/resources/application.yml", "eureka.client.enabled: false\n");
        list.push(("config2/pom.xml", config.as_str()));
        let found = uses(&discover(&files(&list)));
        assert!(!found.iter().any(|u| u.starts_with("users") || u.contains("-> config")), "{found:?}");
    }

    #[test]
    fn a_single_package_is_not_a_system() {
        assert!(discover(&files(&[("package.json", "{}")])).list.is_empty());
        let s = discover(&files(&[
            ("package.json", "{}"),
            ("apps/web/package.json", "{}"),
            ("apps/api/package.json", "{}"),
            ("apps/api/sub/package.json", "{}"),
        ]));
        let roots: Vec<&str> = s.list.iter().filter_map(|s| s.root.as_deref()).collect();
        assert_eq!(roots, ["apps/api", "apps/web"]);
    }

    #[test]
    fn spring_properties_name_services_and_fill_urls() {
        let s = discover(&files(&[
            (
                "docker-compose.yml",
                "services:\n  orders:\n    build: ./orders\n    environment:\n      PAYMENTS_URL: http://payments:8082\n  payments:\n    build: ./payments\n",
            ),
            ("orders/pom.xml", ""),
            ("payments/pom.xml", ""),
            (
                "orders/src/main/resources/application.yml",
                "clients:\n  payments:\n    url: ${PAYMENTS_URL:http://localhost:8082}\n  stock:\n    base-url: http://${STOCK_HOST:stock-service}:${stock.port}\nstock.port: 9000\n",
            ),
            ("payments/src/main/resources/application.properties", "spring.application.name=payments-service\nserver.port=8082\n"),
        ]));
        let payments = s.list.iter().find(|s| s.name == "payments").unwrap();
        assert!(payments.hosts.contains("payments-service"));
        assert!(payments.ports.is_empty(), "a compose service's port is the container's, not the host's");
        // The environment variable fills the property's placeholder.
        let e = s.expand("orders/src/main/java/A.java", "{env:clients.payments.url}/pay");
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].url, "http://payments:8082/pay");
        let vars: Vec<&str> = e[0].via.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(vars, ["clients.payments.url", "PAYMENTS_URL"]);
        // Defaults and other properties fill the rest.
        assert_eq!(s.expand("orders/src/main/java/A.java", "{env:clients.stock.base-url}/x")[0].url, "http://stock-service:9000/x");
        // Relaxed binding: the variable overrides the property outright.
        let e = s.expand("orders/src/main/java/A.java", "{env:payments.url=http://x}/y");
        assert_eq!(e[0].url, "http://payments:8082/y");
        assert_eq!(s.target("lb://payments-service/pay").map(|t| t.service.name.as_str()), Some("payments"));
        // A copied application name does not hide the service that is really called so.
        let s = discover(&files(&[
            ("docker-compose.yml", "services:\n  orders:\n    build: ./orders\n  delivery:\n    build: ./delivery\n"),
            ("delivery/src/main/resources/application.properties", "spring.application.name=orders\n"),
        ]));
        assert_eq!(s.target("http://orders:8080/x").map(|t| t.service.name.as_str()), Some("orders"));
    }
}
