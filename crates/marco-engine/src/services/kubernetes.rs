//! Plain Kubernetes manifests: what runs in the cluster, with which settings, and
//! the names it is called by. A Deployment, StatefulSet, DaemonSet, ReplicaSet or
//! Pod usually deploys a service the workspace already shows (a compose service, a
//! folder with a Dockerfile), so it is joined to that one by name or image, and
//! gives it its environment and the names of the `Service` objects that select it.
//! One that is none of those, such as a database only the cluster has, is a
//! service of its own. A repository may hold several projects with an `api` and a
//! `redis` each, so a name alone only counts within the project of the manifest.
//! Helm templates are not read, and neither are secrets.

use super::*;

/// A pod template with the main container's settings.
struct Workload {
    name: String,
    /// Names of the `Service` objects that select its pods.
    hosts: Vec<String>,
    image: Option<String>,
    env: Vec<(String, String, Location)>,
    started_with: bool,
    folder: String,
    namespace: Option<String>,
    at: Location,
}

impl Workload {
    /// It as a service of its own.
    fn service(&self) -> Service {
        Service { image: self.image.clone(), ..Service::new(self.name.clone(), "kubernetes", self.at.clone()) }
    }
}

/// The objects of a file, those in a `List` included.
fn objects(text: &str) -> Vec<Yaml> {
    let list = |y: &Yaml| kind_of(y) == Some("List");
    config::yaml(text)
        .into_iter()
        .flat_map(|y| if list(&y) { y.get("items").map(Yaml::items).unwrap_or_default().to_vec() } else { vec![y] })
        .collect()
}

fn path<'y>(y: &'y Yaml, keys: &[&str]) -> Option<&'y Yaml> {
    keys.iter().try_fold(y, |y, k| y.get(k))
}

fn kind_of(y: &Yaml) -> Option<&str> {
    y.get("kind").and_then(Yaml::str)
}

fn name_of(y: &Yaml) -> Option<&str> {
    path(y, &["metadata", "name"]).and_then(Yaml::str)
}

fn namespace_of(y: &Yaml) -> Option<&str> {
    path(y, &["metadata", "namespace"]).and_then(Yaml::str)
}

/// `$(HOST)` in a value stands for a variable set before it.
fn expand(value: &str, env: &[(String, String, Location)]) -> String {
    env.iter().fold(value.to_string(), |v, (k, known, _)| v.replace(&format!("$({k})"), known))
}

/// The project a folder with manifests belongs to: what is above the first folder
/// that is only about deploying (`blog/k8s/base` -> `blog`, `deploy/api` -> the
/// workspace root), else the folder itself.
fn project(folder: &str) -> &str {
    const DEPLOYS: [&str; 10] = ["k8s", "kube", "deploy", "manifest", "infra", "orchestrat", "gitops", "kustom", "cluster", "helm"];
    let mut end = 0;
    for part in folder.split('/') {
        if DEPLOYS.iter().any(|w| part.to_ascii_lowercase().contains(w)) {
            return folder[..end].trim_end_matches('/');
        }
        end = (end + part.len() + 1).min(folder.len());
    }
    folder
}

fn within(inner: &str, outer: &str) -> bool {
    outer.is_empty() || inner == outer || inner.strip_prefix(outer).is_some_and(|r| r.starts_with('/'))
}

/// Do two folders hold files of one deployment: the same folder, or two beside
/// each other that are named after what they hold (`k8s/deployments`, `k8s/services`)?
fn together(a: &str, b: &str) -> bool {
    const HOLDS: [&str; 9] = ["deployment", "service", "svc", "config", "configmap", "workload", "pod", "statefulset", "daemonset"];
    let holds = |f: &str| {
        let name = basename(f).to_ascii_lowercase();
        HOLDS.contains(&name.as_str()) || name.strip_suffix('s').is_some_and(|n| HOLDS.contains(&n))
    };
    a == b || (dir(a) == dir(b) && holds(a) && holds(b))
}

/// Can objects of these namespaces see each other? One that names none goes wherever it is applied.
fn same_space(a: Option<&str>, b: Option<&str>) -> bool {
    a.is_none() || b.is_none() || a == b
}

/// The container a workload is about, among its sidecars: the one called like it,
/// one whose image is, else the first that is no usual sidecar.
fn main_container<'y>(name: &str, containers: &'y [Yaml]) -> Option<&'y Yaml> {
    const SIDECARS: [&str; 14] = [
        "proxyv2",
        "envoy",
        "istio",
        "linkerd",
        "fluent-bit",
        "fluentd",
        "filebeat",
        "cloudsql",
        "cloud-sql",
        "vault",
        "oauth2-proxy",
        "daprd",
        "otel",
        "opentelemetry",
    ];
    let image = |c: &Yaml| c.get("image").and_then(Yaml::str).map(|i| basename(&repository(i)).to_string()).unwrap_or_default();
    let called = |c: &&Yaml| c.get("name").and_then(Yaml::str) == Some(name);
    let pictured = |c: &&Yaml| [plain(name), plain(bare(name))].contains(&plain(&image(c)));
    let own = |c: &&Yaml| !SIDECARS.iter().any(|w| image(c).contains(w));
    containers.iter().find(called).or_else(|| containers.iter().find(pictured)).or_else(|| containers.iter().find(own)).or(containers.first())
}

fn workloads(files: &[&ConfigFile]) -> Vec<Workload> {
    let all: Vec<(&str, Yaml)> = files.iter().flat_map(|f| objects(&f.text).into_iter().map(|y| (f.rel.as_str(), y))).collect();
    let of = |kind: &str| all.iter().filter(|(_, y)| kind_of(y) == Some(kind)).collect::<Vec<_>>();
    let (maps, services) = (of("ConfigMap"), of("Service"));
    let mut pods: Vec<(&str, &Yaml, &str, &Yaml)> = Vec::new();
    for (rel, y) in &all {
        let pod = match kind_of(y) {
            Some("Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet") => path(y, &["spec", "template"]),
            Some("Pod") => Some(y),
            _ => None,
        };
        if let (Some(pod), Some(name)) = (pod, name_of(y)) {
            pods.push((rel, y, name, pod));
        }
    }
    // Pod → the names of the `Service` objects that select it.
    let mut hosts: Vec<BTreeSet<String>> = vec![BTreeSet::new(); pods.len()];
    for (at, s) in &services {
        let wanted = path(s, &["spec", "selector"]).map(Yaml::entries).unwrap_or_default();
        let Some(host) = name_of(s).filter(|_| !wanted.is_empty()).map(str::to_ascii_lowercase) else { continue };
        let selected = |(rel, y, _, pod): &(&str, &Yaml, &str, &Yaml)| {
            let labels = path(pod, &["metadata", "labels"]);
            let label = |k: &str| labels.and_then(|l| l.get(k)).and_then(Yaml::str);
            together(dir(at), dir(rel))
                && same_space(namespace_of(s), namespace_of(y))
                && wanted.iter().all(|(k, v)| v.str().is_some() && label(k) == v.str())
        };
        let found: Vec<usize> = (0..pods.len()).filter(|&i| selected(&pods[i])).collect();
        let names: BTreeSet<String> = found.iter().map(|&i| pods[i].2.to_ascii_lowercase()).collect();
        // One that selects several is for one application only when they are versions
        // of it (`reviews-v1`, `reviews-v2`), not for all with a label in common.
        if names.len() < 2 || names.iter().all(|n| n.starts_with(&host)) {
            for i in found {
                hosts[i].insert(host.clone());
            }
        }
    }
    let mut out = Vec::new();
    for ((rel, y, name, pod), hosts) in pods.into_iter().zip(hosts) {
        let containers = path(pod, &["spec", "containers"]).map(Yaml::items).unwrap_or_default();
        let Some(main) = main_container(name, containers) else { continue };
        let folder = dir(rel);
        // A ConfigMap by name, the one in the workload's own folder first.
        let settings = |wanted: &str| {
            let fits =
                |(at, m): &&&(&str, Yaml)| name_of(m) == Some(wanted) && together(dir(at), folder) && same_space(namespace_of(m), namespace_of(y));
            let (at, m) = maps.iter().filter(fits).min_by_key(|(at, _)| dir(at) != folder)?;
            Some((*at, m.get("data")?))
        };
        let mut env: Vec<(String, String, Location)> = Vec::new();
        // The last one that sets a variable wins, and `env` over `envFrom`.
        let set = |env: &mut Vec<(String, String, Location)>, key: String, value: Option<(String, Location)>| {
            env.retain(|(k, ..)| *k != key);
            env.extend(value.map(|(v, at)| (key, v, at)));
        };
        for from in main.get("envFrom").map(Yaml::items).unwrap_or_default() {
            let Some((file, data)) = path(from, &["configMapRef", "name"]).and_then(Yaml::str).and_then(settings) else { continue };
            let prefix = from.get("prefix").and_then(Yaml::str).unwrap_or_default();
            for (k, v) in data.entries().iter().filter(|(k, _)| config::env_name(k)) {
                set(&mut env, format!("{prefix}{k}"), v.str().map(|s| (s.to_string(), yaml_at(file, v))));
            }
        }
        for item in main.get("env").map(Yaml::items).unwrap_or_default() {
            let Some(key) = item.get("name").and_then(Yaml::str) else { continue };
            let found = match (item.get("value"), path(item, &["valueFrom", "configMapKeyRef"])) {
                (Some(v), _) => v.str().map(|s| (expand(s, &env), yaml_at(rel, v))),
                (None, Some(at)) => at
                    .get("name")
                    .and_then(Yaml::str)
                    .and_then(settings)
                    .and_then(|(file, data)| data.get(at.get("key")?.str()?).map(|v| (file, v)))
                    .and_then(|(file, v)| Some((v.str()?.to_string(), yaml_at(file, v)))),
                // From a secret, say: not the value a ConfigMap gives.
                _ => None,
            };
            set(&mut env, key.to_string(), found);
        }
        let mut words = ["command", "args"].iter().filter_map(|k| main.get(k)).flat_map(Yaml::items).filter_map(Yaml::str);
        out.push(Workload {
            name: name.to_ascii_lowercase(),
            hosts: hosts.into_iter().collect(),
            image: main.get("image").and_then(Yaml::str).map(str::to_string),
            started_with: words.any(zuul::passes),
            env,
            folder: folder.to_string(),
            namespace: namespace_of(y).map(str::to_string),
            at: yaml_at(rel, y),
        });
    }
    // A patch in an overlay names no image, and changes a workload declared elsewhere.
    // `web` gives the service its name, not the `web-canary` beside it.
    out.sort_by_key(|w| (w.image.is_none(), !w.hosts.contains(&w.name)));
    out
}

/// A name without what only says that it is a Kubernetes object: `orders-svc`,
/// `orders-deployment`.
fn bare(name: &str) -> &str {
    ["-svc", "-deployment", "-deploy", "-app", "-pod"].iter().find_map(|s| name.strip_suffix(s)).unwrap_or(name)
}

/// A name without what only says that it is a service: `orders-service`.
fn core(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    let bare = bare(&name);
    plain(["-service", "-server"].iter().find_map(|s| bare.strip_suffix(s)).unwrap_or(bare))
}

/// The names a service goes by: its hosts, its own and its folder's. `src` is
/// called like the folder around it.
fn names(s: &Service) -> BTreeSet<String> {
    let folder = s.root.as_deref().map(|r| if basename(r) == "src" { basename(dir(r)) } else { basename(r) });
    s.hosts.iter().map(String::as_str).chain([s.name.as_str()]).chain(folder).map(plain).filter(|n| !n.is_empty()).collect()
}

/// How many folders two paths share from the workspace root.
fn shared(a: &str, b: &str) -> usize {
    a.split('/').zip(b.split('/')).take_while(|(a, b)| a == b).count()
}

/// What a service or workload is besides an application.
fn engine(s: &Service) -> (Option<&'static str>, Option<Infra>) {
    (datastore(s), infrastructure(s))
}

fn publisher(image: &str) -> &str {
    image.rsplit_once('/').map_or("", |(p, _)| p)
}

/// The services of the workspace, with the names each goes by.
struct Known<'s> {
    list: &'s mut Vec<Service>,
    names: Vec<BTreeSet<String>>,
    /// The namespaces the workloads joined to a service so far are in.
    spaces: Vec<BTreeSet<String>>,
    /// Publishers whose images are built from this workspace.
    own: BTreeSet<String>,
}

impl Known<'_> {
    /// The service with code that an image is called like (`shop/orders`), or whose
    /// name it ends in (`shop/basic-orders`), the longest that fits, or that differs
    /// in `-service` only.
    fn pictured(&self, image: &str) -> Option<usize> {
        let image = basename(image);
        let fit = |i: usize| {
            let s = &self.list[i];
            if self.names[i].contains(&plain(image)) {
                return Some(usize::MAX);
            }
            let own = s.hosts.iter().map(String::as_str).chain([s.name.as_str()]).chain(s.root.as_deref().map(basename)).map(str::to_ascii_lowercase);
            let ends = own.filter(|n| image.strip_suffix(n.as_str()).is_some_and(|p| p.ends_with(['-', '_', '.']))).map(|n| n.len()).max();
            ends.or((core(&s.name) == core(image)).then_some(0))
        };
        let fits: Vec<(usize, usize)> = (0..self.list.len()).filter(|&i| self.list[i].root.is_some()).filter_map(|i| Some((fit(i)?, i))).collect();
        let best = fits.iter().map(|(n, _)| *n).max()?;
        match fits.iter().filter(|(n, _)| *n == best).collect::<Vec<_>>()[..] {
            [(_, one)] => Some(*one),
            _ => None,
        }
    }

    /// The service a workload deploys.
    fn deployed(&self, w: &Workload) -> Option<usize> {
        let list = &self.list;
        let image = w.image.as_deref().map(repository);
        let own = image.as_deref().is_some_and(|i| self.own.contains(publisher(i)));
        let runs = engine(&w.service());
        let home = project(&w.folder);
        let places = |s: &Service| [s.root.clone(), Some(dir(&s.at.file).to_string())].into_iter().flatten().collect::<Vec<_>>();
        let fits = |i: usize| {
            let s = &list[i];
            let near = places(s).iter().any(|p| within(p, home) || within(home, p));
            // `nginx` run as `web` is not built from `web/`.
            let foreign = image.as_deref().is_some_and(|i| publisher(i).is_empty() && s.root.is_some() && runs == (None, None))
                && !image.as_deref().is_some_and(|image| {
                    let image = plain(image);
                    self.names[i].contains(&image) || image == plain(&w.name) || image == plain(bare(&w.name))
                });
            let same = image.is_none() || s.image.is_none() || engine(s) == runs;
            (near || (own && s.root.is_some())) && !foreign && same
        };
        // Of several with one name, the one whose files are nearest.
        let nearest = |found: Vec<usize>| {
            let near = |i: &usize| places(&list[*i]).iter().map(|p| shared(p, &w.folder)).max();
            let best = found.iter().map(near).max()?;
            match found.iter().filter(|i| near(i) == best).collect::<Vec<_>>()[..] {
                [one] => Some(*one),
                _ => None,
            }
        };
        let called = |name: &str, host: bool| {
            let name = plain(name);
            // One host name in two namespaces is two services.
            let apart = |i: usize| host && !self.spaces[i].is_empty() && w.namespace.as_ref().is_some_and(|n| !self.spaces[i].contains(n));
            nearest((0..list.len()).filter(|&i| self.names[i].contains(&name) && !apart(i) && fits(i)).collect())
        };
        let by = |strip: fn(&str) -> &str| called(strip(&w.name), false).or_else(|| w.hosts.iter().find_map(|h| called(strip(h), true)));
        if let Some(i) = by(|n| n).or_else(|| by(bare)) {
            return Some(i);
        }
        let image = image.as_deref()?;
        if runs != (None, None) {
            // `shop-mysql` is the `mysql` of compose, when that is the only one of its kind.
            let alike: Vec<usize> = (0..list.len()).filter(|&i| engine(&list[i]) == runs).collect();
            return match alike[..] {
                [one] if fits(one) && w.name.ends_with(&format!("-{}", list[one].name.to_ascii_lowercase())) => Some(one),
                _ => None,
            };
        }
        if !own {
            return None;
        }
        // `orders` and `orders-service`, when both are applications.
        let like = |i: usize| list[i].root.is_some() && engine(&list[i]) == (None, None) && core(&list[i].name) == core(&w.name);
        self.pictured(image).or_else(|| nearest((0..list.len()).filter(|&i| like(i)).collect()))
    }
}

/// Join what the manifests deploy to the services of the workspace, and add
/// what is not there yet.
pub(super) fn deploy(list: &mut Vec<Service>, files: &[&ConfigFile]) {
    let all = workloads(files);
    let mut known = Known { names: list.iter().map(names).collect(), spaces: vec![BTreeSet::new(); list.len()], own: BTreeSet::new(), list };
    // A publisher's images are this workspace's when they are called like two or
    // more of its services: `temporalio/ui` alone is not built from `ui/`.
    let mut called: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for image in all.iter().filter(|w| engine(&w.service()) == (None, None)).filter_map(|w| w.image.as_deref()).map(repository) {
        if !publisher(&image).is_empty() {
            called.entry(publisher(&image).to_string()).or_default().extend(known.pictured(&image));
        }
    }
    known.own = called.into_iter().filter(|(_, services)| services.len() > 1).map(|(p, _)| p).collect();
    for w in all {
        let i = match known.deployed(&w) {
            Some(i) => i,
            None if w.image.is_none() => continue,
            None => {
                known.list.push(w.service());
                known.names.push(BTreeSet::new());
                known.spaces.push(BTreeSet::new());
                known.list.len() - 1
            }
        };
        let s = &mut known.list[i];
        s.hosts.extend(w.hosts);
        s.started_with |= w.started_with;
        for (k, v, at) in w.env {
            s.set(&k, v, at);
        }
        known.names[i] = names(s);
        known.spaces[i].extend(w.namespace);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_sources;

    fn deployment(name: &str, image: &str, env: &str) -> String {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  template:\n    metadata:\n      labels:\n        app: {name}\n        tier: web\n    spec:\n      containers:\n        - name: proxy\n          image: envoyproxy/envoy\n          env:\n            - name: SIDE\n              value: car\n        - name: {name}\n          image: {image}\n          env:\n{env}---\n"
        )
    }
    fn service(name: &str, app: &str) -> String {
        format!("apiVersion: v1\nkind: Service\nmetadata:\n  name: {name}\nspec:\n  selector:\n    app: {app}\n  ports:\n    - port: 80\n---\n")
    }
    fn var(name: &str, value: &str) -> String {
        format!("            - name: {name}\n              value: \"{value}\"\n")
    }

    /// `name (what declared it): hosts` of each service.
    fn found(files: &[(&str, &str)]) -> Vec<String> {
        let g = index_sources(files, &[]).unwrap();
        let services = g.nodes.iter().filter(|n| n.kind == NodeKind::Service);
        let hosts =
            |n: &GraphNode| n.attrs["hosts"].as_array().unwrap().iter().map(|h| h.as_str().unwrap().to_string()).collect::<Vec<_>>().join(" ");
        services.map(|n| format!("{} ({}): {}", n.name, n.attrs["source"].as_str().unwrap(), hosts(n))).collect()
    }

    #[test]
    fn workloads_join_the_service_they_deploy_and_say_how_it_is_called() {
        let env = format!(
            "{}{}            - name: MODE\n              valueFrom:\n                configMapKeyRef: {{name: web, key: mode}}\n            - name: TOKEN\n              valueFrom:\n                secretKeyRef: {{name: web, key: token}}\n",
            var("BILLING_HOST", "billing-svc"),
            var("BILLING_URL", "http://$(BILLING_HOST):80")
        );
        let web = deployment("web", "shop/web:1", &env);
        let rest = [
            deployment("billing-app", "shop/pay:1", &var("REDIS_ADDR", "cart-db:6379")),
            service("billing-svc", "billing-app"),
            deployment("cart-db", "redis:7", ""),
            service("cart-db", "cart-db"),
            "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web\ndata:\n  mode: fast\n---\napiVersion: v1\nkind: Secret\nmetadata:\n  name: web\nstringData:\n  token: hunter2\n".to_string(),
        ]
        .concat();
        // Not rendered, so not read.
        let template = deployment("{{ .Release.Name }}-extra", "shop/extra", "");
        let files = [
            ("web/Dockerfile", "FROM node\n"),
            ("web/pay.ts", "export async function pay() { await fetch(`${process.env.BILLING_URL}/pay`, { method: \"POST\" }); }\n"),
            ("billing/Dockerfile", "FROM node\n"),
            ("billing/server.ts", "import express from \"express\";\nconst app = express();\napp.post(\"/pay\", (req, res) => { res.json({}); });\n"),
            ("k8s/web.yaml", web.as_str()),
            ("k8s/rest.yaml", rest.as_str()),
            ("chart/templates/extra.yaml", template.as_str()),
        ];
        assert_eq!(found(&files), ["billing (dockerfile): billing billing-svc", "cart-db (kubernetes): cart-db", "web (dockerfile): web"]);
        let g = index_sources(&files, &[]).unwrap();
        let call = g.edges.iter().find(|e| e.kind == EdgeKind::Requests).unwrap();
        assert_eq!((call.to.as_str(), call.attrs["service"].as_str()), ("endpoint:http:POST /pay", Some("service:billing")));
        assert_eq!(call.attrs["config"][0]["file"], "k8s/web.yaml");
        assert!(g.edges.iter().any(|e| e.id == "persistsTo:service:billing->service:cart-db"));
        assert!(!serde_json::to_string(&g).unwrap().contains("hunter2"));

        let read: Vec<ConfigFile> = files.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect();
        let services = discover(&read);
        let web = services.list.iter().find(|s| s.name == "web").unwrap();
        let env: Vec<(&str, &str)> = web.env.iter().map(|(k, v)| (k.as_str(), v[0].value.as_str())).collect();
        assert_eq!(env, [("BILLING_HOST", "billing-svc"), ("BILLING_URL", "http://billing-svc:80"), ("MODE", "fast")]);
    }

    #[test]
    fn a_workload_joins_only_what_it_is_called_like() {
        let docker = "FROM node\n";
        // Two images of one publisher called like folders make its others count too.
        let all = [
            deployment("shop-orders", "shop/basic-orders", ""),
            deployment("shop-users", "shop/users", ""),
            deployment("stock", "shop/stock", ""),
            deployment("orders-ui", "temporalio/ui", ""),
        ]
        .concat();
        let files = [
            ("orders/Dockerfile", docker),
            ("users/Dockerfile", docker),
            ("stock-service/Dockerfile", docker),
            ("ui/Dockerfile", docker),
            ("k8s/all.yaml", all.as_str()),
        ];
        let want = [
            "orders (dockerfile): orders",
            "orders-ui (kubernetes): ",
            "stock-service (dockerfile): stock-service",
            "ui (dockerfile): ui",
            "users (dockerfile): users",
        ];
        assert_eq!(found(&files), want);

        // The nearest of two projects; a patch in an overlay is no service.
        let web = [deployment("web", "a/web", ""), service("site", "web")].concat();
        let patch = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: gone\nspec:\n  template:\n    spec:\n      containers:\n        - name: gone\n";
        let files = [
            ("one/web/Dockerfile", docker),
            ("two/web/Dockerfile", docker),
            ("two/k8s/web.yaml", web.as_str()),
            ("two/overlay/patch.yaml", patch),
            // Of another deployment, whose `Service` selects the same label.
            ("other/k8s/web.yaml", "apiVersion: v1\nkind: Service\nmetadata:\n  name: elsewhere\nspec:\n  selector:\n    app: web\n"),
        ];
        assert_eq!(found(&files), ["two-web (dockerfile): site web", "web (dockerfile): web"]);
    }

    #[test]
    fn a_database_of_the_cluster_is_the_one_of_compose_when_it_is_named_after_it() {
        let compose = "services:\n  api:\n    build: ./api\n  mysql:\n    image: mysql:8\n";
        let one = [deployment("shop-mysql", "mysql:8", ""), service("shop-mysql", "shop-mysql")].concat();
        let files = |k8s: &str| found(&[("docker-compose.yml", compose), ("k8s/db.yaml", k8s)]);
        assert_eq!(files(&one), ["api (compose): api", "mysql (compose): mysql shop-mysql"]);
        // Another name, or a shipper of logs with a database's name in its own.
        let other = [deployment("audit-db", "mysql:8", ""), deployment("logs", "gcr.io/fluentd-elasticsearch", "")].concat();
        assert_eq!(files(&other), ["api (compose): api", "audit-db (kubernetes): ", "logs (kubernetes): ", "mysql (compose): mysql"]);
        let g = index_sources(&[("k8s/db.yaml", &other)], &[]).unwrap();
        let engines: Vec<_> = g.nodes.iter().filter(|n| n.kind == NodeKind::Service).map(|n| n.attrs.contains_key("datastore")).collect();
        assert_eq!(engines, [true, false]);
    }

    #[test]
    fn a_list_and_a_shared_config_map_are_read() {
        let list = "apiVersion: v1\nkind: List\nitems:\n  - apiVersion: v1\n    kind: Pod\n    metadata:\n      name: api\n    spec:\n      containers:\n        - image: shop/api\n          envFrom:\n            - configMapRef:\n                name: shared\n              prefix: APP_\n          env:\n            - name: APP_MODE\n              value: own\n";
        let map = "apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: shared\ndata:\n  MODE: theirs\n  URL: http://users\n  notes.txt: |\n    a\n";
        let files =
            [ConfigFile { rel: "k8s/pods/a.yaml".into(), text: list.into() }, ConfigFile { rel: "k8s/config/b.yaml".into(), text: map.into() }];
        let all = workloads(&files.iter().collect::<Vec<_>>());
        let env: Vec<(&str, &str)> = all[0].env.iter().map(|(k, v, _)| (k.as_str(), v.as_str())).collect();
        assert_eq!(env.iter().filter(|(k, _)| *k != "APP_notes.txt").collect::<Vec<_>>(), [&("APP_URL", "http://users"), &("APP_MODE", "own")]);
    }

    #[test]
    fn projects_namespaces_and_shared_labels_are_kept_apart() {
        // Two projects with an `api` and a `redis` each.
        let compose = "services:\n  api:\n    build: ./api\n  redis:\n    image: redis:7\n  db:\n    image: postgres:15\n";
        let blog =
            [deployment("api", "blog/api", &var("CACHE_ADDR", "cache:6379")), deployment("redis", "redis:6", ""), service("cache", "redis")].concat();
        let files = [("shop/docker-compose.yml", compose), ("blog/k8s/all.yaml", blog.as_str())];
        let want = ["api (compose): api", "api-2 (kubernetes): ", "db (compose): db", "redis (compose): redis", "redis-2 (kubernetes): cache"];
        assert_eq!(found(&files), want);
        let g = index_sources(&files, &[]).unwrap();
        let links: Vec<&str> = g.edges.iter().filter(|e| e.kind == EdgeKind::PersistsTo).map(|e| e.id.as_str()).collect();
        assert_eq!(links, ["persistsTo:service:api-2->service:redis-2"]);
        // Another engine under the same name.
        let db = deployment("db", "mysql:8", "");
        assert_eq!(found(&[("docker-compose.yml", compose), ("k8s/db.yaml", &db)])[1..3], ["db (compose): db", "db-2 (kubernetes): "]);
        // Not beside each other for a common purpose, only two projects.
        let (api, other) = (deployment("api", "x/api", ""), service("blog-api", "api"));
        assert_eq!(found(&[("apps/shop/api.yaml", &api), ("apps/blog/svc.yaml", &other)]), ["api (kubernetes): "]);

        // A `Service` for what several have in common names none of them, one for versions does.
        let all = [deployment("cart", "x/cart", ""), deployment("users", "x/users", ""), service("metrics", "web").replace("app: web", "tier: web")]
            .concat();
        assert_eq!(found(&[("k8s/a.yaml", &all)]), ["cart (kubernetes): ", "users (kubernetes): "]);
        let versions = all.replace("name: cart", "name: site-v1").replace("name: users", "name: site-v2").replace("name: metrics", "name: site");
        assert_eq!(found(&[("k8s/a.yaml", &versions)]), ["site-v1 (kubernetes): site"]);
        let canary = versions.replace("name: site-v2", "name: site");
        assert_eq!(found(&[("k8s/a.yaml", &canary)]), ["site (kubernetes): site"]);

        let space = |text: String, name: &str| text.replace("metadata:\n  name:", &format!("metadata:\n  namespace: {name}\n  name:"));
        let all = [
            space(deployment("api", "x/api", ""), "shop"),
            space(deployment("blogapi", "x/blog", ""), "blog"),
            space(service("api", "blogapi"), "blog"),
            space(service("posts", "api"), "blog"),
        ];
        assert_eq!(found(&[("k8s/a.yaml", &all.concat())]), ["api (kubernetes): ", "blogapi (kubernetes): api"]);
    }

    #[test]
    fn other_peoples_images_are_not_built_here() {
        let all = [
            deployment("web", "nginx:1", ""),
            deployment("auth-server", "quay.io/keycloak/keycloak", ""),
            deployment("cart", "cart", ""),
            deployment("mail", "acme/mailer", ""),
        ]
        .concat();
        let docker = "FROM node\n";
        let files = [
            ("web/Dockerfile", docker),
            ("auth/Dockerfile", docker),
            ("cart/Dockerfile", docker),
            ("mail/Dockerfile", docker),
            ("k8s/a.yaml", all.as_str()),
        ];
        let want = [
            "auth (dockerfile): auth",
            "auth-server (kubernetes): ",
            "cart (dockerfile): cart",
            "mail (dockerfile): mail",
            "web (dockerfile): web",
            "web-2 (kubernetes): ",
        ];
        assert_eq!(found(&files), want);
    }

    #[test]
    fn the_settings_a_pod_sees() {
        let map =
            |name: &str, url: &str| format!("apiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: {name}\ndata:\n  URL: {url}\n  KEY: open\n---\n");
        let pod = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: orders-api\nspec:\n  containers:\n    - name: istio-proxy\n      image: istio/proxyv2\n    - name: app\n      image: acme/orders\n      envFrom:\n        - configMapRef: {name: one}\n        - configMapRef: {name: two}\n      env:\n        - name: KEY\n          valueFrom:\n            secretKeyRef: {name: s, key: k}\n";
        let read = |files: &[(&str, String)]| {
            let files: Vec<ConfigFile> = files.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.clone() }).collect();
            let all = workloads(&files.iter().collect::<Vec<_>>());
            (all[0].image.clone(), all[0].env.iter().map(|(k, v, _)| format!("{k}={v}")).collect::<Vec<_>>())
        };
        let (image, env) = read(&[("k8s/a.yaml", [map("one", "http://old"), map("two", "http://new"), pod.to_string()].concat())]);
        assert_eq!((image.as_deref(), env), (Some("acme/orders"), vec!["URL=http://new".to_string()]));
        // Which overlay is deployed is not known.
        let (_, env) =
            read(&[("k8s/base/a.yaml", pod.into()), ("k8s/dev/c.yaml", map("one", "http://dev")), ("k8s/prod/c.yaml", map("one", "http://prod"))]);
        assert!(env.is_empty());

        // A patch counts whichever file comes first, and any name may be a manifest's.
        let patch = "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: gw\nspec:\n  template:\n    spec:\n      containers:\n        - name: gw\n          env:\n            - name: DATABASE_HOST\n              value: pg\n";
        let (gw, pg) = (deployment("gw", "x/gw", ""), [deployment("pg", "postgres:15", ""), service("pg", "pg")].concat());
        let g = index_sources(&[("k8s/aws/patch.yaml", patch), ("k8s/base/values-gw.yaml", &gw), ("k8s/base/compose-pg.yaml", &pg)], &[]).unwrap();
        assert!(g.edges.iter().any(|e| e.id == "persistsTo:service:gw->service:pg"));
    }

    #[test]
    fn the_project_of_a_folder_is_above_what_only_deploys_it() {
        for (folder, want) in [
            ("blog/k8s/base", "blog"),
            ("deploy/api", ""),
            ("k8s-specifications", ""),
            ("apps/shop", "apps/shop"),
            ("", ""),
            ("a/src/deployment/x", "a/src"),
        ] {
            assert_eq!(project(folder), want, "{folder}");
        }
    }
}
