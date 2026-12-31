//! What a Kubernetes cluster lets in from outside: the rules of `Ingress` objects,
//! and of Istio's `VirtualService` objects that are bound to a gateway. The
//! controller that follows them is set up elsewhere, so the rules of a project get
//! a service of their own, called `ingress`, that forwards to the services they name.

use super::kubernetes::{around, kind_of, name_of, namespace_of, objects, path, project_of};
use super::proxy::Forward;
use super::*;

/// More than any real project has; a longer list is not worth its time.
const MAX_RULES: usize = 2000;

/// One rule: requests for `path` go to the `Service` object `host`.
struct Rule {
    path: String,
    host: String,
    port: Option<String>,
    file: String,
    at: Location,
    /// Istio: the gateway that lets the requests in is in the workspace.
    sure: bool,
}

/// `shop.example.com/orders`; a host of `*` stands for all.
fn shown(host: Option<&str>, path: Option<&str>) -> String {
    let host = host.filter(|h| *h != "*").unwrap_or_default();
    format!("{host}{}", path.filter(|p| !p.is_empty()).unwrap_or("/"))
}

/// The rules of an `Ingress`, in its form of today and the one before Kubernetes 1.19.
fn ingress(rel: &str, y: &Yaml, out: &mut Vec<Rule>) {
    let mut add = |host: Option<&str>, at: Option<&str>, backend: Option<&Yaml>| {
        let Some(backend) = backend else { return };
        let name = path(backend, &["service", "name"]).or_else(|| backend.get("serviceName"));
        let port = path(backend, &["service", "port", "number"])
            .or_else(|| path(backend, &["service", "port", "name"]))
            .or_else(|| backend.get("servicePort"))
            .and_then(Yaml::str)
            .map(str::to_string);
        if let Some((name, to)) = name.and_then(|n| Some((n, n.str()?))) {
            out.push(Rule { path: shown(host, at), host: to.to_string(), port, file: rel.to_string(), at: yaml_at(rel, name), sure: true });
        }
    };
    let Some(spec) = y.get("spec") else { return };
    add(None, None, spec.get("defaultBackend").or_else(|| spec.get("backend")));
    for rule in spec.get("rules").map(Yaml::items).unwrap_or_default() {
        let host = rule.get("host").and_then(Yaml::str);
        for p in path(rule, &["http", "paths"]).map(Yaml::items).unwrap_or_default() {
            add(host, p.get("path").and_then(Yaml::str), p.get("backend"));
        }
    }
}

/// What a gateway is known to be: one for requests that come in, or for those that leave.
struct Gateway<'y> {
    file: &'y str,
    namespace: Option<&'y str>,
    name: &'y str,
    leaves: bool,
}

/// The rules of a `VirtualService` that a gateway applies to what comes in. One
/// without gateways, or for `mesh`, is about calls between the cluster's own services.
fn virtual_service(rel: &str, y: &Yaml, gateways: &[Gateway], out: &mut Vec<Rule>) {
    let space = namespace_of(y);
    // Whether a gateway lets requests in, and whether that is certain.
    let lets_in = |g: &str| {
        let (of, name) = g.split_once('/').map_or((space, g), |(n, g)| (Some(n), g));
        if name == "mesh" {
            return None;
        }
        let called: Vec<&Gateway> = gateways
            .iter()
            .filter(|k| k.name == name && around(project_of(k.file), project_of(rel)) && (k.namespace.is_none() || of.is_none() || k.namespace == of))
            .collect();
        if called.is_empty() { Some(false) } else { called.iter().any(|k| !k.leaves).then_some(true) }
    };
    let through = |list: Option<&Yaml>| list.map(Yaml::items).unwrap_or_default().iter().filter_map(Yaml::str).filter_map(lets_in).max();
    let Some(spec) = y.get("spec") else { return };
    let Some(sure) = through(spec.get("gateways")) else { return };
    let hosts: Vec<Option<&str>> = spec.get("hosts").map(Yaml::items).unwrap_or_default().iter().map(Yaml::str).collect();
    let hosts = if hosts.is_empty() { vec![None] } else { hosts };
    for kind in ["http", "tls", "tcp"] {
        for rule in spec.get(kind).map(Yaml::items).unwrap_or_default() {
            let matches = rule.get("match").map(Yaml::items).unwrap_or_default();
            let mut paths: Vec<Option<&str>> = Vec::new();
            for m in matches {
                // A match may be for some of the gateways only.
                if m.get("gateways").is_some_and(|g| through(Some(g)).is_none()) {
                    continue;
                }
                let uri = m.get("uri");
                paths.push(["exact", "prefix", "regex"].iter().find_map(|k| uri?.get(k)?.str()));
            }
            if matches.is_empty() {
                paths.push(None);
            }
            for to in rule.get("route").map(Yaml::items).unwrap_or_default() {
                // A version that gets none of the requests.
                if to.get("weight").and_then(Yaml::str) == Some("0") {
                    continue;
                }
                let Some((at, name)) = path(to, &["destination", "host"]).and_then(|h| Some((h, h.str()?))) else { continue };
                let port = path(to, &["destination", "port", "number"]).and_then(Yaml::str);
                for host in &hosts {
                    for p in &paths {
                        out.push(Rule {
                            path: shown(*host, *p),
                            host: name.to_string(),
                            port: port.map(str::to_string),
                            file: rel.to_string(),
                            at: yaml_at(rel, at),
                            sure,
                        });
                    }
                }
            }
        }
    }
}

fn rules(files: &[&ConfigFile]) -> Vec<Rule> {
    let wanted = |f: &&&ConfigFile| f.text.contains("Ingress") || f.text.contains("VirtualService") || f.text.contains("Gateway");
    let all: Vec<(&str, Yaml)> = files.iter().filter(wanted).flat_map(|f| objects(&f.text).into_iter().map(|y| (f.rel.as_str(), y))).collect();
    // Other products have objects of these kinds too.
    let of = |y: &Yaml, kind: &str, group: &str| {
        kind_of(y) == Some(kind) && y.get("apiVersion").and_then(Yaml::str).and_then(|v| v.split_once('/')).is_some_and(|(g, _)| g == group)
    };
    let gateways: Vec<Gateway> = all
        .iter()
        .filter(|(_, y)| of(y, "Gateway", "networking.istio.io"))
        .filter_map(|(file, y)| {
            let selector = path(y, &["spec", "selector"]).map(Yaml::entries).unwrap_or_default();
            let leaves = selector.iter().any(|(_, v)| v.str().is_some_and(|v| v.contains("egress")));
            Some(Gateway { file, namespace: namespace_of(y), name: name_of(y)?, leaves })
        })
        .collect();
    let mut out = Vec::new();
    for (rel, y) in &all {
        // Examples of what one could write are not what runs.
        if rel.to_ascii_lowercase().split('/').any(|p| p.starts_with("example") || p.starts_with("sample") || p == "docs") {
            continue;
        }
        if of(y, "Ingress", "networking.k8s.io") || of(y, "Ingress", "extensions") {
            ingress(rel, y, &mut out);
        } else if of(y, "VirtualService", "networking.istio.io") {
            virtual_service(rel, y, &gateways, &mut out);
        }
    }
    out.truncate(MAX_RULES);
    out
}

impl Services {
    /// Read what the manifests let into the cluster. Each project's rules that name a
    /// service of the workspace get one `ingress` service, which forwards to them.
    pub(super) fn ingresses(&mut self, files: &[ConfigFile]) {
        let manifests: Vec<&ConfigFile> = files.iter().filter(|f| self.manifests.contains(&f.rel)).collect();
        let mut found: BTreeMap<String, Vec<Forward>> = BTreeMap::new();
        for rule in rules(&manifests) {
            let port = rule.port.filter(|p| p.parse::<u16>().is_ok()).map(|p| format!(":{p}")).unwrap_or_default();
            let url = format!("http://{}{port}", rule.host.to_ascii_lowercase());
            if local(&url) {
                continue;
            }
            let Some(target) = self.target_in(&url, &self.scope(None, &rule.file)) else { continue };
            let project = project_of(&rule.file);
            let deployed: Vec<&String> = target.service.clusters.iter().filter(|c| around(c, project)).collect();
            // One that only another project deploys is not meant.
            if deployed.is_empty() && !target.service.clusters.is_empty() {
                continue;
            }
            let Some(to) = self.list.iter().position(|s| std::ptr::eq(s, target.service)) else { continue };
            // Manifests of one project can be in several folders: the outermost stands for all.
            let whole = deployed.iter().map(|c| c.as_str()).chain([project]).min_by_key(|c| c.len()).unwrap_or(project);
            let sure = rule.sure && !deployed.is_empty();
            found.entry(whole.to_string()).or_default().push(Forward { from: 0, to, path: rule.path, url, at: rule.at, sure, via: "ingress" });
        }
        for (project, forwards) in found {
            let taken = |n: &str| self.list.iter().any(|s| s.name.eq_ignore_ascii_case(n));
            let mut names = ["ingress".to_string(), format!("{}-ingress", project.replace('/', "-"))].into_iter().filter(|n| !n.starts_with('-'));
            let name = names.find(|n| !taken(n)).or_else(|| (2..).map(|i| format!("ingress-{i}")).find(|n| !taken(n))).unwrap_or_default();
            let from = self.list.len();
            let file = &forwards[0].at.file;
            self.list.push(Service::new(name, "ingress", location(file, 1, 1)));
            self.forwards.extend(forwards.into_iter().map(|f| Forward { from, ..f }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::discover;
    use super::*;

    /// A workload and its `Service`, both called `name`.
    fn app(name: &str) -> String {
        format!(
            "apiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: {name}\nspec:\n  template:\n    metadata:\n      labels:\n        app: {name}\n    spec:\n      containers:\n        - name: {name}\n          image: x/{name}\n---\napiVersion: v1\nkind: Service\nmetadata:\n  name: {name}\nspec:\n  selector:\n    app: {name}\n---\n"
        )
    }

    /// Each link as `from -> to path url line confidence`.
    fn forwards(list: &[(&str, &str)]) -> Vec<String> {
        let files: Vec<ConfigFile> = list.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect();
        let mut out = Vec::new();
        for e in discover(&files).forwarded() {
            assert_eq!(e.attrs["via"], json!("ingress"));
            let sure = if e.provenance.confidence == Confidence::High { "high" } else { "medium" };
            for c in e.attrs["config"].as_array().unwrap() {
                let text = |k: &str| c[k].as_str().unwrap().to_string();
                let (from, to) = (e.from.trim_start_matches("service:"), e.to.trim_start_matches("service:"));
                out.push(format!("{from} -> {to} {} {} {} {sure}", text("variable"), text("value"), c["line"]));
            }
        }
        out
    }

    const TODAY: &str = "apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: shop
spec:
  defaultBackend:
    service:
      name: web
      port:
        number: 80
  rules:
    - host: shop.example.com
      http:
        paths:
          - path: /orders
            pathType: Prefix
            backend:
              service:
                name: orders
                port:
                  name: http
          - path: /files
            pathType: Prefix
            backend:
              resource:
                kind: Bucket
                name: web
          - path: /gone
            backend:
              service:
                name: nowhere
";

    #[test]
    fn an_ingress_forwards_to_the_services_it_names() {
        let apps = app("web") + &app("orders");
        let want = ["ingress -> web / http://web:80 8 high", "ingress -> orders shop.example.com/orders http://orders 19 high"];
        assert_eq!(forwards(&[("k8s/apps.yaml", &apps), ("k8s/ingress.yaml", TODAY)]), want);
        let before = "apiVersion: extensions/v1beta1
kind: Ingress
spec:
  backend:
    serviceName: default-http-backend
    servicePort: 80
  rules:
  - http:
      paths:
      - path: /web
        backend:
          serviceName: web
          servicePort: 8080
";
        assert_eq!(forwards(&[("k8s/apps.yaml", &apps), ("k8s/ingress.yaml", before)]), ["ingress -> web /web http://web:8080 12 high"]);
        // Templates, examples and other products' objects are not read.
        let template = TODAY.replace("shop.example.com", "{{ .Values.host }}");
        assert_eq!(forwards(&[("k8s/apps.yaml", &apps), ("chart/templates/ingress.yaml", &template)]), [] as [&str; 0]);
        assert_eq!(forwards(&[("k8s/apps.yaml", &apps), ("docs/ingress.yaml", TODAY)]), [] as [&str; 0]);
        let other = TODAY.replace("networking.k8s.io/v1", "config.openshift.io/v1");
        assert_eq!(forwards(&[("k8s/apps.yaml", &apps), ("k8s/ingress.yaml", &other)]), [] as [&str; 0]);
    }

    #[test]
    fn a_name_no_manifest_deploys_is_less_certain() {
        let compose = "services:\n  web:\n    build: ./web\n";
        assert_eq!(forwards(&[("docker-compose.yml", compose), ("k8s/ingress.yaml", TODAY)]), ["ingress -> web / http://web:80 8 medium"]);
    }

    #[test]
    fn each_project_has_an_ingress_of_its_own() {
        let web = app("web");
        let files = [("blog/k8s/web.yaml", web.as_str()), ("blog/k8s/in.yaml", TODAY), ("shop/k8s/web.yaml", &web), ("shop/k8s/in.yaml", TODAY)];
        assert_eq!(forwards(&files), ["ingress -> web / http://web:80 8 high", "shop-ingress -> web-2 / http://web:80 8 high"]);
        // Another project's service is not meant.
        assert_eq!(forwards(&[("blog/k8s/web.yaml", &web), ("shop/k8s/in.yaml", TODAY)]), [] as [&str; 0]);
        // Rules in folders beside the manifests are one project's.
        let files = [("k8s/web.yaml", web.as_str()), ("istio/in.yaml", TODAY), ("k8s/in.yaml", TODAY)];
        assert_eq!(forwards(&files), ["ingress -> web / http://web:80 8 high", "ingress -> web / http://web:80 8 high"]);
    }

    #[test]
    fn a_virtual_service_counts_when_a_gateway_lets_requests_in() {
        let gateway = |selector: &str| {
            format!("apiVersion: networking.istio.io/v1\nkind: Gateway\nmetadata:\n  name: door\nspec:\n  selector:\n    istio: {selector}\n---\n")
        };
        let service = |gateways: &str| {
            format!(
                "apiVersion: networking.istio.io/v1\nkind: VirtualService\nmetadata:\n  name: shop\nspec:\n  hosts:\n  - \"*\"\n{gateways}  http:\n  - match:\n    - uri:\n        prefix: /orders\n    - uri:\n        exact: /inside\n      gateways: [mesh]\n    route:\n    - destination:\n        host: orders.shop.svc.cluster.local\n        port:\n          number: 8080\n  - route:\n    - destination:\n        host: web\n      weight: 100\n    - destination:\n        host: orders\n      weight: 0\n"
            )
        };
        let apps = app("web") + &app("orders");
        let of = |gateway: &str, gateways: &str| {
            let text = gateway.to_string() + &service(gateways);
            forwards(&[("k8s/apps.yaml", &apps), ("k8s/istio.yaml", &text)])
                .into_iter()
                .map(|l| l.split(' ').enumerate().filter(|(i, _)| *i != 5).map(|(_, w)| w).collect::<Vec<_>>().join(" "))
                .collect::<Vec<_>>()
        };
        let want = |sure: &str| {
            [format!("ingress -> web / http://web {sure}"), format!("ingress -> orders /orders http://orders.shop.svc.cluster.local:8080 {sure}")]
        };
        assert_eq!(of(&gateway("ingressgateway"), "  gateways:\n  - door\n"), want("high"));
        assert_eq!(of("", "  gateways:\n  - infra/door\n"), want("medium"));
        let none: [&str; 0] = [];
        assert_eq!(of(&gateway("egressgateway"), "  gateways:\n  - door\n"), none);
        assert_eq!(of(&gateway("ingressgateway"), "  gateways:\n  - mesh\n"), none);
        assert_eq!(of(&gateway("ingressgateway"), ""), none);
    }
}
