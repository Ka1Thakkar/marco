//! Plain Kubernetes manifests: what runs in the cluster, with which settings, and
//! the names it is called by. A Deployment, StatefulSet, DaemonSet, ReplicaSet or
//! Pod usually deploys a service the workspace already shows (a compose service, a
//! folder with a Dockerfile), so it is joined to that one by name or image, and
//! gives it its environment and the names of the `Service` objects that select it.
//! One that is none of those, such as a database only the cluster has, is a
//! service of its own. Helm templates are not read, and neither are secrets.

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
    let list = |y: &Yaml| y.get("kind").and_then(Yaml::str) == Some("List");
    config::yaml(text)
        .into_iter()
        .flat_map(|y| if list(&y) { y.get("items").map(Yaml::items).unwrap_or_default().to_vec() } else { vec![y] })
        .collect()
}

fn path<'y>(y: &'y Yaml, keys: &[&str]) -> Option<&'y Yaml> {
    keys.iter().try_fold(y, |y, k| y.get(k))
}

fn name_of(y: &Yaml) -> Option<&str> {
    path(y, &["metadata", "name"]).and_then(Yaml::str)
}

/// `$(HOST)` in a value stands for a variable set before it.
fn expand(value: &str, env: &[(String, String, Location)]) -> String {
    env.iter().fold(value.to_string(), |v, (k, known, _)| v.replace(&format!("$({k})"), known))
}

/// Do two folders hold files of one deployment: the same folder, or two beside
/// each other (`k8s/deployments`, `k8s/services`)?
fn together(a: &str, b: &str) -> bool {
    a == b || (!dir(a).is_empty() && dir(a) == dir(b))
}

fn workloads(files: &[&ConfigFile]) -> Vec<Workload> {
    let all: Vec<(&str, Yaml)> = files.iter().flat_map(|f| objects(&f.text).into_iter().map(|y| (f.rel.as_str(), y))).collect();
    let of = |kind: &'static str| all.iter().filter(move |(_, y)| y.get("kind").and_then(Yaml::str) == Some(kind));
    // ConfigMaps by name, the one in the workload's own folder first.
    let settings = |folder: &str, name: &str| {
        let mut found: Vec<&(&str, Yaml)> = of("ConfigMap").filter(|(rel, y)| name_of(y) == Some(name) && together(dir(rel), folder)).collect();
        found.sort_by_key(|(rel, _)| dir(rel) != folder);
        found.first().and_then(|(rel, y)| Some((*rel, y.get("data")?)))
    };
    let mut out = Vec::new();
    for (rel, y) in &all {
        let pod = match y.get("kind").and_then(Yaml::str) {
            Some("Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet") => path(y, &["spec", "template"]),
            Some("Pod") => Some(y),
            _ => None,
        };
        let (Some(pod), Some(name)) = (pod, name_of(y)) else { continue };
        let containers = path(pod, &["spec", "containers"]).map(Yaml::items).unwrap_or_default();
        // The one called like the workload, else the first: the rest are sidecars.
        let called = |c: &&Yaml| c.get("name").and_then(Yaml::str) == Some(name);
        let Some(main) = containers.iter().find(called).or(containers.first()) else { continue };
        let folder = dir(rel);

        let mut env: Vec<(String, String, Location)> = Vec::new();
        for from in main.get("envFrom").map(Yaml::items).unwrap_or_default() {
            let Some((file, data)) = path(from, &["configMapRef", "name"]).and_then(Yaml::str).and_then(|n| settings(folder, n)) else { continue };
            let prefix = from.get("prefix").and_then(Yaml::str).unwrap_or_default();
            for (k, v) in data.entries().iter().filter(|(k, _)| config::env_name(k)) {
                env.extend(v.str().map(|s| (format!("{prefix}{k}"), s.to_string(), yaml_at(file, v))));
            }
        }
        for item in main.get("env").map(Yaml::items).unwrap_or_default() {
            let Some(key) = item.get("name").and_then(Yaml::str) else { continue };
            let found = match (item.get("value"), path(item, &["valueFrom", "configMapKeyRef"])) {
                (Some(v), _) => v.str().map(|s| (s, yaml_at(rel, v))),
                (None, Some(at)) => at
                    .get("name")
                    .and_then(Yaml::str)
                    .and_then(|n| settings(folder, n))
                    .and_then(|(file, data)| data.get(at.get("key")?.str()?).map(|v| (file, v)))
                    .and_then(|(file, v)| Some((v.str()?, yaml_at(file, v)))),
                _ => None,
            };
            if let Some((value, at)) = found {
                let value = expand(value, &env);
                // `env` wins over `envFrom`.
                env.retain(|(k, ..)| k != key);
                env.push((key.to_string(), value, at));
            }
        }

        let labels = path(pod, &["metadata", "labels"]);
        let label = |k: &str| labels.and_then(|l| l.get(k)).and_then(Yaml::str);
        let selects = |s: &Yaml| {
            let wanted = path(s, &["spec", "selector"]).map(Yaml::entries).unwrap_or_default();
            !wanted.is_empty() && wanted.iter().all(|(k, v)| v.str().is_some() && label(k) == v.str())
        };
        let hosts: BTreeSet<String> = of("Service")
            .filter(|(at, s)| together(dir(at), folder) && selects(s))
            .filter_map(|(_, s)| name_of(s))
            .map(str::to_ascii_lowercase)
            .collect();
        let mut words = ["command", "args"].iter().filter_map(|k| main.get(k)).flat_map(Yaml::items).filter_map(Yaml::str);
        out.push(Workload {
            name: name.to_ascii_lowercase(),
            hosts: hosts.into_iter().collect(),
            image: main.get("image").and_then(Yaml::str).map(str::to_string),
            started_with: words.any(zuul::passes),
            env,
            folder: folder.to_string(),
            at: yaml_at(rel, y),
        });
    }
    out
}

/// A name without what only says that it is a Kubernetes object: `orders-svc`,
/// `orders-deployment`.
fn bare(name: &str) -> &str {
    ["-svc", "-deployment", "-deploy", "-app", "-pod"].iter().find_map(|s| name.strip_suffix(s)).unwrap_or(name)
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

/// The service with code that an image is called like (`shop/orders`), or whose
/// name it ends in (`shop/basic-orders`), the longest that fits.
fn pictured(list: &[Service], known: &[BTreeSet<String>], image: &str) -> Option<usize> {
    let image = basename(image);
    let whole = |i: usize| known[i].contains(&plain(image)).then_some(usize::MAX);
    let ends = |s: &Service| {
        let own = s.hosts.iter().map(String::as_str).chain([s.name.as_str()]).chain(s.root.as_deref().map(basename)).map(str::to_ascii_lowercase);
        own.filter(|n| image.strip_suffix(n.as_str()).is_some_and(|p| p.ends_with(['-', '_', '.']))).map(|n| n.len()).max()
    };
    let fits: Vec<(usize, usize)> =
        (0..list.len()).filter(|&i| list[i].root.is_some()).filter_map(|i| Some((whole(i).or_else(|| ends(&list[i]))?, i))).collect();
    let best = fits.iter().map(|(n, _)| *n).max()?;
    match fits.iter().filter(|(n, _)| *n == best).collect::<Vec<_>>()[..] {
        [(_, one)] => Some(*one),
        _ => None,
    }
}

fn publisher(image: &str) -> &str {
    image.rsplit_once('/').map_or("", |(p, _)| p)
}

/// The service a workload deploys, if the list has it. `own` are the publishers
/// whose images are built from this workspace.
fn deployed(list: &[Service], w: &Workload, own: &BTreeSet<String>) -> Option<usize> {
    let known: Vec<BTreeSet<String>> = list.iter().map(names).collect();
    let at = |s: &Service| s.root.clone().unwrap_or_else(|| dir(&s.at.file).to_string());
    // Of several with one name, the one whose files are nearest.
    let nearest = |found: Vec<usize>| {
        let near = |i: &usize| shared(&at(&list[*i]), &w.folder);
        let best = found.iter().map(near).max()?;
        match found.iter().filter(|i| near(i) == best).collect::<Vec<_>>()[..] {
            [one] => Some(*one),
            _ => None,
        }
    };
    let called = |name: &str| {
        let name = plain(name);
        nearest((0..list.len()).filter(|&i| known[i].contains(&name)).collect())
    };
    let names = || [&w.name].into_iter().chain(&w.hosts);
    if let Some(i) = names().find_map(|n| called(n)).or_else(|| names().find_map(|n| called(bare(n)))) {
        return Some(i);
    }
    let image = w.image.as_deref().map(repository)?;
    let runs = engine(&w.service());
    if runs != (None, None) {
        // `shop-mysql` is the `mysql` of compose, when that is the only one of its kind.
        let alike: Vec<usize> = (0..list.len()).filter(|&i| engine(&list[i]) == runs).collect();
        return match alike[..] {
            [one] if w.name.ends_with(&format!("-{}", list[one].name.to_ascii_lowercase())) => Some(one),
            _ => None,
        };
    }
    if own.contains(publisher(&image))
        && let Some(i) = pictured(list, &known, &image)
    {
        return Some(i);
    }
    // `orders` and `orders-service`, when both are applications.
    let core = |name: &str| {
        let name = name.to_ascii_lowercase();
        plain(["-service", "-server"].iter().find_map(|s| bare(&name).strip_suffix(s)).unwrap_or(bare(&name)))
    };
    let like = |s: &Service| s.root.is_some() && engine(s) == (None, None) && core(&s.name) == core(&w.name);
    nearest((0..list.len()).filter(|&i| like(&list[i])).collect())
}

/// Join what the manifests deploy to the services of the workspace, and add
/// what is not there yet.
pub(super) fn deploy(list: &mut Vec<Service>, files: &[&ConfigFile]) {
    let all = workloads(files);
    // A publisher's images are this workspace's when they are called like two or
    // more of its services: `temporalio/ui` alone is not built from `ui/`.
    let known: Vec<BTreeSet<String>> = list.iter().map(names).collect();
    let mut called: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for image in all.iter().filter(|w| engine(&w.service()) == (None, None)).filter_map(|w| w.image.as_deref()).map(repository) {
        called.entry(publisher(&image).to_string()).or_default().extend(pictured(list, &known, &image));
    }
    let own: BTreeSet<String> = called.into_iter().filter(|(_, services)| services.len() > 1).map(|(p, _)| p).collect();
    for w in all {
        let i = match deployed(list, &w, &own) {
            Some(i) => i,
            // A patch in an overlay names no image: it changes a workload declared elsewhere.
            None if w.image.is_none() => continue,
            None => {
                list.push(w.service());
                list.len() - 1
            }
        };
        let s = &mut list[i];
        s.hosts.extend(w.hosts);
        s.started_with |= w.started_with;
        for (k, v, at) in w.env {
            s.set(&k, v, at);
        }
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
}
