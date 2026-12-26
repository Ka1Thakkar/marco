//! Zuul gateways that route by the service registry. `@EnableZuulProxy` gives
//! every service in the registry a route by its name (`/orders/**` for
//! `orders`), with nothing written about it, unless `zuul.ignored-services`
//! says not to. One that has routes written under `zuul.routes` still has the
//! others, but the written ones say what it is for. So a gateway is only read when it writes none and all
//! its configuration is in the workspace: a setting marco cannot see might turn
//! those routes off.

use std::collections::BTreeSet;

use super::*;

/// The line that makes the application a Zuul gateway with routes by name.
pub(crate) fn enabled(text: &str) -> Option<usize> {
    let mut comment = false;
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        comment |= line.starts_with("/*");
        let at = line.find("@EnableZuulProxy").filter(|&at| !comment && !line[..at].contains("//"));
        if at.is_some_and(|at| !line[at + "@EnableZuulProxy".len()..].starts_with(char::is_alphanumeric)) {
            return Some(i + 1);
        }
        comment &= !line.contains("*/");
    }
    None
}

/// A key as relaxed binding reads it: `zuul.ignored-services[0]`,
/// `zuul.ignoredServices` and `ZUUL_IGNORED_SERVICES` are one.
fn canonical(key: &str) -> String {
    key.split('[').next().unwrap_or(key).replace(['-', '_', '.'], "").to_ascii_lowercase()
}

/// Does a pattern of `zuul.ignored-services` (`*`, `internal-*`) cover a name?
fn covers(pattern: &str, name: &str) -> bool {
    match pattern.split_once('*') {
        Some((before, after)) => {
            name.len() >= before.len() + after.len() && name.starts_with(before) && (after.contains('*') || name.ends_with(after))
        }
        None => pattern == name,
    }
}

impl Services {
    /// Every value a service sets for a property, in its files or environment.
    fn set_for(&self, i: usize, key: &str) -> Vec<&str> {
        let s = &self.list[i];
        s.env.iter().chain(&s.props).filter(|(k, _)| canonical(k) == key).flat_map(|(_, v)| v).map(|v| v.value.trim()).collect()
    }

    /// Is all of a service's Spring configuration in the workspace? Not when a
    /// config server hands it settings from somewhere else.
    fn configured_here(&self, i: usize) -> bool {
        let asks = self.clients.get(&i).is_some_and(|c| c.iter().any(|(p, ..)| *p == CONFIG.product))
            || ["springcloudconfiguri", "springcloudconfigdiscoveryenabled", "springconfigimport"].iter().any(|k| !self.set_for(i, k).is_empty());
        let servers = self.infra.values().filter(|n| n.product == CONFIG.product).count();
        !asks || self.disabled(i, CONFIG.product) || (self.hands_out && servers == 1)
    }

    /// `requests` edges from each Zuul gateway (its file and line) to the
    /// services it finds in the registry and that serve something. `found` has
    /// the edges that say who uses which registry and who serves what.
    pub(super) fn by_registry(&self, gateways: &[(String, usize)], found: &[Edge]) -> Vec<Edge> {
        // A service that only `depends_on` the registry may not be in it.
        let sure = |e: &Edge| e.attrs["config"].as_array().is_some_and(|c| c.iter().any(|c| c["variable"] != "depends_on"));
        let registries = |i: usize| -> BTreeSet<&str> {
            let id = self.list[i].id();
            let used = found.iter().filter(|e| e.kind == EdgeKind::Uses && e.from == id && sure(e)).map(|e| e.to.as_str());
            used.filter(|to| self.infra.iter().any(|(j, n)| n.role == "registry" && self.list[*j].id() == **to)).collect()
        };
        let mut out: BTreeMap<String, Edge> = BTreeMap::new();
        for (file, line) in gateways {
            let Some(from) = self.owner(file) else { continue };
            let own = registries(from);
            let s = &self.list[from];
            let written = s.env.keys().chain(s.props.keys()).any(|k| canonical(k).starts_with("zuulroutes"));
            if written || own.is_empty() || !self.configured_here(from) || self.set_for(from, "eurekaclientfetchregistry").contains(&"false") {
                continue;
            }
            let split = |key: &str| -> Vec<&str> { self.set_for(from, key).iter().flat_map(|v| v.split(',')).map(str::trim).collect() };
            let ignored = split("zuulignoredservices");
            let closed = split("zuulignoredpatterns");
            let prefix = self.set_for(from, "zuulprefix").first().map(|p| p.trim_matches('/').to_string()).filter(|p| !p.is_empty());
            for (to, s) in self.list.iter().enumerate() {
                let serves = found.iter().any(|e| e.kind == EdgeKind::Contains && e.from == s.id());
                if to == from || !serves || self.infra.contains_key(&to) || registries(to).is_disjoint(&own) {
                    continue;
                }
                // The registry knows it by its application name, and Zuul in lower case.
                let Some(named) = s.props.get("spring.application.name").and_then(|v| v.first()) else { continue };
                let name = named.value.to_ascii_lowercase();
                let path = format!("{}/{name}", prefix.as_ref().map(|p| format!("/{p}")).unwrap_or_default());
                let hidden = ignored.iter().any(|p| covers(&p.to_ascii_lowercase(), &name))
                    || closed.iter().any(|p| matches!(*p, "/**" | "/*/**") || p.strip_suffix("/**") == Some(path.as_str()));
                if hidden || name.contains("${") || self.set_for(to, "eurekaclientregisterwitheureka").contains(&"false") {
                    continue;
                }
                let (from, to) = (self.list[from].id(), s.id());
                let config = json!([{"variable": format!("{path}/**"), "value": named.value, "file": named.at.file, "line": named.at.line}]);
                out.entry(format!("requests:{from}->{to}")).or_insert_with_key(|id| Edge {
                    id: id.clone(),
                    kind: EdgeKind::Requests,
                    locations: vec![location(file, *line, 1)],
                    attrs: BTreeMap::from([("via".into(), json!("zuul")), ("service".into(), json!(to)), ("config".into(), config)]),
                    provenance: Provenance {
                        source: Source::Config,
                        rule: Some("services/zuul".into()),
                        confidence: Confidence::Medium,
                        reason: Some(
                            "a Zuul gateway routes to every service in its registry by name, and its configuration does not leave this one out"
                                .into(),
                        ),
                    },
                    from,
                    to,
                });
            }
        }
        out.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_sources;

    const GATEWAY: &str = "// @EnableZuulProxy comes from Netflix.\n@SpringBootApplication\n@EnableZuulProxy\npublic class Gateway {}\n";

    /// The gateway's links as `from -> to /path/**`, with these changes to its files.
    fn links(changes: &[(&str, &str)]) -> Vec<String> {
        let pom = |libraries: &[&str]| {
            let all: String = libraries.iter().map(|l| format!("<dependency>\n<artifactId>{l}</artifactId>\n</dependency>\n")).collect();
            format!("<project><dependencies>\n{all}</dependencies></project>")
        };
        let client = pom(&["spring-cloud-starter-netflix-eureka-client"]);
        let route = |path: &str| format!("@RestController\npublic class Api {{ @GetMapping(\"{path}\") public String get() {{ return null; }} }}\n");
        let mut files: BTreeMap<String, String> = BTreeMap::from([
            ("registry/pom.xml".into(), pom(&["spring-cloud-starter-netflix-eureka-server"])),
            ("gateway/pom.xml".into(), client.clone()),
            ("gateway/src/main/java/Gateway.java".into(), GATEWAY.into()),
            ("gateway/src/main/resources/application.yml".into(), "spring.application.name: gateway\n".into()),
            // Registered, but it serves nothing.
            ("worker/pom.xml".into(), client.clone()),
            ("worker/src/main/resources/application.yml".into(), "spring.application.name: worker\n".into()),
            // Serves something, but it is not in the registry.
            ("lone/pom.xml".into(), pom(&[])),
            ("lone/src/main/resources/application.yml".into(), "spring.application.name: lone\n".into()),
            ("lone/src/main/java/Api.java".into(), route("/lone")),
        ]);
        for name in ["orders", "users"] {
            files.insert(format!("{name}/pom.xml"), client.clone());
            files.insert(format!("{name}/src/main/resources/application.yml"), format!("spring.application.name: {}-API\n", name.to_uppercase()));
            files.insert(format!("{name}/src/main/java/Api.java"), route(&format!("/{name}")));
        }
        for (rel, text) in changes {
            files.entry(rel.to_string()).or_default().push_str(text);
        }
        let files: Vec<(&str, &str)> = files.iter().map(|(p, t)| (p.as_str(), t.as_str())).collect();
        let g = index_sources(&files, &[]).unwrap();
        let routed = g.edges.iter().filter(|e| e.attrs.get("via").is_some_and(|v| v == "zuul"));
        let name = |id: &str| id.trim_start_matches("service:").to_string();
        routed
            .map(|e| {
                assert_eq!((e.provenance.confidence, e.locations[0].line), (Confidence::Medium, 3));
                format!("{} -> {} {}", name(&e.from), name(&e.to), e.attrs["config"][0]["variable"].as_str().unwrap())
            })
            .collect()
    }

    #[test]
    fn a_gateway_routes_to_the_services_in_its_registry() {
        let both = ["gateway -> orders /orders-api/**", "gateway -> users /users-api/**"];
        assert_eq!(links(&[]), both);
        let own = "gateway/src/main/resources/application.yml";
        assert_eq!(links(&[(own, "zuul.prefix: /v1\n")]), ["gateway -> orders /v1/orders-api/**", "gateway -> users /v1/users-api/**"]);
        // Services left out by name, by pattern or by path, or that do not register.
        assert_eq!(links(&[(own, "zuul:\n  ignored-services:\n    - users-api\n    - other\n")]), both[..1]);
        assert_eq!(links(&[(own, "zuul.ignoredServices: 'other, orders-*'\n")]), both[1..]);
        assert_eq!(links(&[(own, "zuul.ignoredPatterns: /users-api/**\n")]), both[..1]);
        assert_eq!(links(&[("users/src/main/resources/application.yml", "eureka.client.register-with-eureka: false\n")]), both[..1]);
        // Every service, in any profile; or the gateway writes its own routes.
        assert!(links(&[(own, "zuul.ignoredServices: '*'\n")]).is_empty());
        assert!(links(&[("gateway/src/main/resources/application-prod.yml", "zuul.ignored-services: '*'\n")]).is_empty());
        assert!(links(&[("gateway/Dockerfile", "FROM x\nENV ZUUL_IGNORED_SERVICES=*\n")]).is_empty());
        assert!(links(&[(own, "zuul.routes.orders-api: /shop/**\n")]).is_empty());
        assert!(links(&[(own, "eureka.client.fetch-registry: false\n")]).is_empty());
    }

    #[test]
    fn a_gateway_with_settings_from_elsewhere_is_not_read() {
        let own = "gateway/src/main/resources/bootstrap.yml";
        let uri = "spring.cloud.config.uri: http://config:8888\n";
        assert!(links(&[(own, uri)]).is_empty());
        assert_eq!(links(&[(own, uri), (own, "spring.cloud.config.enabled: false\n")]).len(), 2);
        // A config server that hands out files of the workspace.
        let server =
            "<project><dependencies>\n<dependency>\n<artifactId>spring-cloud-config-server</artifactId>\n</dependency>\n</dependencies></project>";
        let native = "spring.cloud.config.server.native.search-locations: classpath:/shared\n";
        let here = [("config/pom.xml", server), ("config/src/main/resources/application.yml", native), (own, uri)];
        let handed = |text: &'static str| links(&[&here[..], &[("config/src/main/resources/shared/gateway.yml", text)]].concat());
        assert_eq!(handed("server.port: 80\n").len(), 2);
        assert!(handed("zuul.ignoredServices: '*'\n").is_empty());
        // One that reads a repository of its own.
        let git = [
            ("config/pom.xml", server),
            ("config/src/main/resources/application.yml", "spring.cloud.config.server.git.uri: https://x/y\n"),
            (own, uri),
        ];
        assert!(links(&git).is_empty());
    }

    #[test]
    fn only_an_annotation_turns_a_gateway_on() {
        assert_eq!(enabled(GATEWAY), Some(3));
        assert_eq!(enabled("@SpringBootApplication @EnableZuulProxy\nclass A {}"), Some(1));
        assert_eq!(enabled("/*\n@EnableZuulProxy\n*/\nclass A {}"), None);
        assert_eq!(enabled("import org.springframework.cloud.netflix.zuul.EnableZuulProxy;"), None);
        assert_eq!(enabled("@EnableZuulProxyThing class A {}"), None);
    }
}
