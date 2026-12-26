//! Zuul gateways that route by the service registry. `@EnableZuulProxy` gives
//! every service in the registry a route by its name (`/orders/**` for
//! `orders`), with nothing written about it, unless `zuul.ignored-services`
//! says not to. One that has routes written under `zuul.routes` still has the
//! others, but the written ones say what it is for. So a gateway is only read
//! when it writes none and nothing marco cannot read might change its routes: a
//! config server elsewhere, a command-line argument, or code.

use super::*;
use crate::source::SourceFile;

/// What the code of a workspace says about Zuul.
#[derive(Default)]
pub(crate) struct Gateways {
    /// The file and line of each `@EnableZuulProxy`.
    on: Vec<(String, usize)>,
    /// Files that change routes in code.
    custom: Vec<String>,
}

impl Gateways {
    pub fn find<'f>(sources: impl Iterator<Item = &'f SourceFile>) -> Gateways {
        let mut found = Gateways::default();
        for f in sources.filter(|f| f.rel.ends_with(".java") || f.rel.ends_with(".kt")) {
            if routes_in_code(&f.text) {
                found.custom.push(f.rel.clone());
            }
            found.on.extend(enabled(&f.text).map(|line| (f.rel.clone(), line)));
        }
        found
    }
}

/// Does code name a class that gives Zuul other routes, beyond importing it?
/// Spring Cloud Gateway has a `RouteLocator` of its own.
fn routes_in_code(text: &str) -> bool {
    let custom = |line: &str| {
        let own = line.contains("RouteLocator") && !text.contains("springframework.cloud.gateway");
        own || line.contains("ServiceRouteMapper") || line.contains("ZuulProperties")
    };
    text.lines().any(custom) && config::uncommented(text).lines().any(|l| !l.trim_start().starts_with("import ") && custom(l))
}

/// The line that makes the application a Zuul gateway with routes by name.
fn enabled(text: &str) -> Option<usize> {
    const ON: &str = "EnableZuulProxy";
    if !text.contains(ON) {
        return None;
    }
    let on = |line: &str| {
        let Some(at) = line.find(ON) else { return false };
        // Also with its package: `@org.springframework...EnableZuulProxy`.
        let before = line[..at].trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '.');
        let whole = before.len() == at || line[..at].ends_with('.');
        let quoted = !before.matches('"').count().is_multiple_of(2);
        before.ends_with('@') && whole && !quoted && !line[at + ON.len()..].starts_with(char::is_alphanumeric)
    };
    config::uncommented(text).lines().position(on).map(|i| i + 1)
}

/// Does a command line set a property that decides what a gateway routes to, or
/// where the configuration is (`--zuul.prefix=/x`, `-Dspring.config.location=...`)?
/// A name in a path, as in `java -jar zuul-server.jar`, does not.
pub(super) fn passes(command: &str) -> bool {
    const DECIDE: [&str; 6] = ["zuul", "eurekaclient", "eurekainstanceappname", "springconfig", "springcloud", "springapplication"];
    let words = command.split(|c: char| c.is_whitespace() || "\"',[]".contains(c));
    words.filter_map(|w| w.split_once('=')).any(|(key, _)| {
        let key = canonical(key);
        let key = key.strip_prefix('d').unwrap_or(&key);
        DECIDE.iter().any(|p| key.starts_with(p))
    })
}

/// Is a property the one that turns the config client on or off?
pub(super) fn switches_config(key: &str) -> bool {
    canonical(key) == "springcloudconfigenabled"
}

/// Is a library a client for settings that are kept outside the application?
pub(super) fn keeps_settings(library: &str) -> bool {
    library.starts_with("spring-cloud") && !library.contains("server") && (library.contains("config") || library.ends_with("-all"))
}

/// A key as relaxed binding reads it: `zuul.ignored-services[0]`,
/// `zuul.ignoredServices` and `ZUUL_IGNOREDSERVICES_0` are one.
fn canonical(key: &str) -> String {
    let key = key.split('[').next().unwrap_or(key);
    let key = key.rsplit_once('_').filter(|(_, n)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())).map_or(key, |(k, _)| k);
    key.replace(['-', '_', '.'], "").to_ascii_lowercase()
}

/// Does a pattern (`*`, `internal-*`) cover a whole word?
fn covers(pattern: &str, word: &str) -> bool {
    match pattern.split_once('*') {
        Some((before, after)) => {
            let Some(rest) = word.strip_prefix(before) else { return false };
            let after = after.trim_start_matches('*');
            after.is_empty() || rest.char_indices().map(|(i, _)| i).chain([rest.len()]).any(|i| covers(after, &rest[i..]))
        }
        None => pattern == word,
    }
}

/// Does a path pattern (`/**/users/**`, `/user*/**`) cover everything under a path?
fn closes(pattern: &[&str], path: &[&str]) -> bool {
    match (pattern, path) {
        (["**"] | ["**", "*"], _) => true,
        (["**", rest @ ..], _) => (0..=path.len()).any(|i| closes(rest, &path[i..])),
        ([p, rest @ ..], [first, under @ ..]) => covers(p, first) && closes(rest, under),
        _ => false,
    }
}

/// Is an address on the machine itself, as in settings for development?
fn local(url: &str) -> bool {
    host_port(url).is_some_and(|(host, _)| ["localhost", "127.0.0.1", "0.0.0.0", "host.docker.internal"].contains(&host.as_str()))
}

/// Is a part of a value only known when it is built or started?
fn unknown(value: &str) -> bool {
    value.contains("${") || value.contains('@')
}

impl Services {
    /// The settings of a service in its environment and then its files, with
    /// canonical keys and placeholders filled in where marco knows them.
    fn settings(&self, i: usize) -> impl Iterator<Item = (String, String, &Setting)> {
        let s = &self.list[i];
        let known = |k: &str| s.env.get(k).or_else(|| s.props.get(k)).and_then(|v| v.first()).map(|v| v.value.clone());
        let all = s.env.iter().chain(&s.props).flat_map(|(k, v)| v.iter().map(move |v| (k, v)));
        all.map(move |(k, v)| (canonical(k), config::spring_interpolate(v.value.trim(), &mut { known }, 0), v))
    }

    /// Every value a service sets for a property.
    fn set_for(&self, i: usize, key: &str) -> Vec<(String, &Setting)> {
        self.settings(i).filter(|(k, _, _)| k == key).map(|(_, value, v)| (value, v)).collect()
    }

    /// Does any profile, or the environment, set a property to `false`?
    fn off(&self, i: usize, key: &str) -> bool {
        self.set_for(i, key).iter().any(|(v, _)| v == "false")
    }

    /// Is all of a service's Spring configuration in the workspace, as far as marco
    /// can tell? Not when a config server or the like hands it settings from
    /// somewhere else.
    fn configured_here(&self, i: usize) -> bool {
        let none = Vec::new();
        let libraries = self.outside.get(&i).unwrap_or(&none);
        let client = |l: &String| l == "spring-cloud-starter-config" || l == "spring-cloud-config-client";
        let keys: BTreeSet<String> = self.settings(i).map(|(k, _, _)| k).collect();
        // A file or a store marco does not read: `spring.config.location`,
        // `spring.cloud.consul.config.prefix`.
        let elsewhere = |k: &String| {
            let store = k.strip_prefix("springcloud").is_some_and(|k| !k.starts_with("config") && k.contains("config") && !k.ends_with("enabled"));
            store || ["springconfigimport", "springconfiglocation", "springconfigadditionallocation", "springapplicationjson"].contains(&k.as_str())
        };
        if !libraries.iter().all(client) || keys.iter().any(elsewhere) {
            return false;
        }
        // The library may come from another library, so its settings count too.
        let about = |k: &String| {
            k.strip_prefix("springcloudconfig").is_some_and(|k| !["server", "enabled", "discoveryenabled"].iter().any(|n| k.starts_with(n)))
        };
        let discovers = self.set_for(i, "springcloudconfigdiscoveryenabled").iter().any(|(v, _)| v != "false");
        let asks = !libraries.is_empty() || keys.iter().any(about) || discovers;
        let always = self.list[i].config_switch || self.list[i].env.keys().any(|k| switches_config(k));
        let disabled = always && self.set_for(i, "springcloudconfigenabled").iter().all(|(v, _)| v == "false");
        !asks || disabled || self.handed_out_here(i)
    }

    /// Does a service ask the only config server of the workspace, and is all that
    /// server hands out in the workspace?
    fn handed_out_here(&self, i: usize) -> bool {
        let servers: Vec<usize> = self.infra.iter().filter(|(_, n)| n.product == CONFIG.product).map(|(j, _)| *j).collect();
        let [server] = servers[..] else { return false };
        let asked = |v: &str| local(v) || self.target(v).is_some();
        let read = |k: &str, v: &str| match k.strip_prefix("springcloudconfigserver") {
            Some("nativesearchlocations") => v.split(',').all(|v| v.trim().starts_with("classpath:") && !v.contains('{')),
            Some(k) => ["bootstrap", "prefix", "health", "encrypt"].iter().any(|n| k.starts_with(n)),
            None => true,
        };
        self.hands_out
            && self.set_for(i, "springcloudconfiguri").iter().all(|(v, _)| v.split(',').all(|v| asked(v.trim())))
            && self.settings(server).all(|(k, v, _)| read(&k, &v))
    }

    /// Is a service started with settings on its command line, or in the options
    /// of its Java runtime (`JAVA_TOOL_OPTIONS`)?
    fn started_with(&self, i: usize) -> bool {
        self.list[i].started_with || self.list[i].env.values().flatten().any(|v| passes(&v.value))
    }

    /// The registries in the workspace that each service uses, by a setting or a
    /// client library: one that only `depends_on` a registry may not be in it.
    fn registered(&self, found: &[Edge]) -> BTreeMap<usize, BTreeSet<usize>> {
        let ids: BTreeMap<String, usize> = self.list.iter().enumerate().map(|(i, s)| (s.id(), i)).collect();
        let mut out: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for e in found.iter().filter(|e| e.kind == EdgeKind::Uses) {
            let (Some(&from), Some(&to)) = (ids.get(&e.from), ids.get(&e.to)) else { continue };
            // With only a library, a registry it names must not be one somewhere else.
            let mut named = self.settings(from).filter(|(k, _, _)| k.starts_with("eurekaclientserviceurl"));
            let library = e.attrs["config"].as_array().is_some_and(|c| c.iter().any(|c| c["variable"] == "library"));
            let sure = e.provenance.confidence == Confidence::High || (library && named.all(|(_, v, _)| v.split(',').all(|v| local(v.trim()))));
            if sure && self.infra.get(&to).is_some_and(|n| n.role == "registry") {
                out.entry(from).or_default().insert(to);
            }
        }
        out.retain(|&i, _| !["eurekaclientenabled", "springclouddiscoveryenabled"].iter().any(|k| self.off(i, k)));
        out.retain(|&i, _| !self.started_with(i));
        out
    }

    /// `requests` edges from each Zuul gateway to the services it finds in the
    /// registry and that serve something over HTTP. `found` has the edges that say
    /// who uses which registry and who serves what.
    pub(super) fn by_registry(&self, gateways: &Gateways, found: &[Edge]) -> Vec<Edge> {
        if gateways.on.is_empty() {
            return Vec::new();
        }
        let registered = self.registered(found);
        let http = |e: &&Edge| e.kind == EdgeKind::Contains && e.to.starts_with("endpoint:http:");
        let serving: BTreeSet<&str> = found.iter().filter(http).map(|e| e.from.as_str()).collect();
        // Code in a shared folder may be any gateway's.
        let owners: BTreeSet<usize> = gateways.on.iter().filter_map(|(f, _)| self.owner(f)).collect();
        let custom: Vec<Option<usize>> = gateways.custom.iter().map(|f| self.owner(f).filter(|i| owners.contains(i))).collect();
        let mut out: BTreeMap<String, Edge> = BTreeMap::new();
        for (file, line) in &gateways.on {
            let Some(from) = self.owner(file) else { continue };
            let Some(own) = registered.get(&from) else { continue };
            let gateway = &self.list[from];
            let written = gateway.env.keys().chain(gateway.props.keys()).any(|k| canonical(k).starts_with("zuulroutes"));
            if written
                || custom.iter().any(|by| by.is_none_or(|i| i == from))
                || !self.configured_here(from)
                || self.off(from, "eurekaclientfetchregistry")
            {
                continue;
            }
            let split = |key: &str| -> Vec<String> {
                self.set_for(from, key).iter().flat_map(|(v, _)| v.split(',')).map(|v| v.trim().to_ascii_lowercase()).collect()
            };
            let (ignored, closed, prefixes) = (split("zuulignoredservices"), split("zuulignoredpatterns"), split("zuulprefix"));
            if ignored.iter().chain(&closed).chain(&prefixes).any(|v| unknown(v)) {
                continue;
            }
            let prefix = prefixes.first().map(|p| p.trim_matches('/')).unwrap_or("");
            for (&to, theirs) in &registered {
                let s = &self.list[to];
                let left_out = self.off(to, "eurekaclientregisterwitheureka") || self.off(to, "springcloudserviceregistryautoregistrationenabled");
                if to == from || left_out || !serving.contains(s.id().as_str()) || self.infra.contains_key(&to) || theirs.is_disjoint(own) {
                    continue;
                }
                // The registry knows it by its application name, and Zuul in lower case.
                // The environment wins over files, and no profile over any profile.
                let mut names = self.set_for(to, "eurekainstanceappname");
                if names.is_empty() {
                    names = self.set_for(to, "springapplicationname");
                }
                let Some((name, named)) = names.first() else { continue };
                let path = |name: &str| [prefix, &name.to_ascii_lowercase()].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join("/");
                let hidden = |name: &str| {
                    let (word, path) = (name.to_ascii_lowercase(), path(name));
                    let parts: Vec<&str> = path.split('/').collect();
                    let closes = |p: &String| closes(&p.trim_start_matches('/').split('/').collect::<Vec<_>>(), &parts);
                    unknown(name) || ignored.iter().any(|p| covers(p, &word)) || closed.iter().any(closes)
                };
                if names.iter().any(|(n, _)| hidden(n)) {
                    continue;
                }
                let (from, to) = (gateway.id(), s.id());
                let config = json!([{"variable": format!("/{}/**", path(name)), "value": name, "file": named.at.file, "line": named.at.line}]);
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
                            "a Zuul gateway routes to every service in its registry by name, and nothing in the workspace leaves this one out".into(),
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
        // Other spellings, patterns and places.
        assert_eq!(links(&[("gateway/Dockerfile", "FROM x\nENV ZUUL_IGNOREDSERVICES_0=users-api\n")]), both[..1]);
        assert_eq!(links(&[(own, "zuul.ignored-patterns: /**/users-api/**\n")]), both[..1]);
        assert_eq!(links(&[(own, "zuul.ignored-patterns: /user*/**, /*/admin/**\n")]), both[..1]);
        assert!(links(&[(own, "zuul.ignored-services: ${IGNORED:*}\n")]).is_empty());
        assert!(links(&[(own, "zuul.ignored-services: ${IGNORED}\n")]).is_empty());
        assert_eq!(links(&[(own, "zuul.prefix: ${API_PREFIX:/api}\n")])[0], "gateway -> orders /api/orders-api/**");
        for start in ["CMD [\"java\", \"-jar\", \"a.jar\", \"--zuul.ignored-services=*\"]", "ENV JAVA_OPTS=\"-Dzuul.ignored-services=*\""] {
            assert!(links(&[("gateway/Dockerfile", &format!("FROM x\n{start}\n"))]).is_empty());
        }
        let compose = "services:\n  gateway:\n    build: ./gateway\n    command: java -jar a.jar --zuul.ignored-services=*\n";
        assert!(links(&[("docker-compose.yml", compose)]).is_empty());
        let options = "services:\n  gateway:\n    build: ./gateway\n    environment:\n      JAVA_TOOL_OPTIONS: -Dzuul.ignored-services=*\n";
        assert!(links(&[("docker-compose.yml", options)]).is_empty());
        let long = "FROM x\nENTRYPOINT [\"java\", \\\n  \"-jar\", \"a.jar\", \\\n  \"--zuul.ignored-services=*\"]\n";
        assert!(links(&[("gateway/Dockerfile", long)]).is_empty());
        for all in ["/**/*", "/**"] {
            assert!(links(&[(own, &format!("zuul.ignored-patterns: {all}\n"))]).is_empty());
        }
        // Its name in a path is not a setting, and settings for tests are not the service's.
        assert_eq!(links(&[("gateway/Dockerfile", "FROM x\nCMD java -Xmx400m -Dfile.encoding=UTF-8 -jar demo-zuul-server.jar\n")]), both);
        assert!(links(&[("gateway/Dockerfile", "FROM x\nCMD java -Dspring.config.location=/etc/a.yml -jar a.jar\n")]).is_empty());
        let off = "eureka.client.enabled=false\nzuul.ignored-services=*\n";
        assert_eq!(
            links(&[("users/src/test/resources/application-test.properties", off), ("gateway/src/test/resources/application.properties", off)]),
            both
        );
        let code = "@Configuration class Routes { @Bean PatternServiceRouteMapper m() { return null; } }";
        assert!(links(&[("gateway/src/main/java/Routes.java", code)]).is_empty());
        assert!(links(&[("common/pom.xml", "<project/>"), ("common/src/main/java/Routes.java", code)]).is_empty());
        let only_named = "import org.springframework.cloud.netflix.zuul.filters.ZuulProperties;\n// No RouteLocator here.\nclass N {}";
        assert_eq!(links(&[("gateway/src/main/java/N.java", only_named)]), both);
    }

    #[test]
    fn a_service_is_found_by_the_name_and_registry_it_uses() {
        let both = ["gateway -> orders /orders-api/**", "gateway -> users /users-api/**"];
        let users = "users/src/main/resources/application.yml";
        let named = ["gateway -> orders /orders-api/**", "gateway -> users /people/**"];
        assert_eq!(links(&[("users/Dockerfile", "FROM x\nENV SPRING_APPLICATION_NAME=people\n")]), named);
        assert_eq!(links(&[(users, "eureka.instance.appname: people\n")]), named);
        for off in ["eureka.client.enabled", "spring.cloud.discovery.enabled"] {
            assert_eq!(links(&[(users, &format!("{off}: false\n"))]), both[..1]);
        }
        // A registry somewhere else, though the library alone would mean the one here.
        assert_eq!(links(&[(users, "eureka.client.serviceUrl.defaultZone: http://eureka.corp:8761/eureka\n")]), both[..1]);
        assert_eq!(links(&[(users, "eureka.client.serviceUrl.defaultZone: http://localhost:8761/eureka\n")]), both);
        let corp = "services:\n  users:\n    build: ./users\n    environment:\n      EUREKA_URI: http://eureka.corp:8761/eureka\n";
        let zone = "eureka.client.serviceUrl.defaultZone: ${EUREKA_URI:http://localhost:8761/eureka}\n";
        assert_eq!(links(&[(users, zone)]), both);
        assert_eq!(links(&[(users, zone), ("docker-compose.yml", corp)]), both[..1]);
        let two = "eureka.client.serviceUrl.defaultZone: http://localhost:8761/eureka,http://eureka.corp:8761/eureka\n";
        assert_eq!(links(&[(users, two)]), both[..1]);
        let start = "FROM x\nCMD java -jar a.jar --eureka.client.register-with-eureka=false\n";
        assert_eq!(links(&[("users/Dockerfile", start)]), both[..1]);
        // Only the name it registers with counts, and it must be known.
        let hides = ("gateway/src/main/resources/application.yml", "zuul.ignored-services: users-api\n");
        assert_eq!(links(&[(users, "eureka.instance.appname: people\n"), hides]), named);
        assert_eq!(links(&[(users, "eureka.instance.appname: '@project.artifactId@'\n")]), both[..1]);
        // Only events reach this one.
        let listens = "public class W { @KafkaListener(topics = \"jobs\") public void on(String s) {} }";
        assert_eq!(links(&[("worker/src/main/java/W.java", listens)]), both);
    }

    #[test]
    fn a_gateway_with_settings_from_elsewhere_is_not_read() {
        let own = "gateway/src/main/resources/bootstrap.yml";
        let uri = "spring.cloud.config.uri: http://config:8888\n";
        assert!(links(&[(own, uri)]).is_empty());
        assert_eq!(links(&[(own, uri), (own, "spring.cloud.config.enabled: false\n")]).len(), 2);
        // Off in one profile only, or on again in the environment.
        assert!(links(&[(own, uri), ("gateway/src/main/resources/application-dev.yml", "spring.cloud.config.enabled: false\n")]).is_empty());
        let on = ("gateway/Dockerfile", "FROM x\nENV SPRING_CLOUD_CONFIG_ENABLED=true\n");
        assert!(links(&[(own, uri), (own, "spring.cloud.config.enabled: false\n"), on]).is_empty());
        let off = ("gateway/Dockerfile", "FROM x\nENV SPRING_CLOUD_CONFIG_ENABLED=false\n");
        assert_eq!(links(&[(own, uri), off]).len(), 2);
        // The library is in a parent build file; or it is another product's.
        for library in ["spring-cloud-starter-config", "spring-cloud-starter-consul-config", "spring-cloud-starter-kubernetes-all"] {
            let parent =
                format!("<project><dependencies>\n<dependency>\n<artifactId>{library}</artifactId>\n</dependency>\n</dependencies></project>");
            assert!(links(&[("pom.xml", &parent)]).is_empty());
        }
        assert!(links(&[(own, "spring.cloud.consul.config.prefix: conf\n")]).is_empty());
        assert!(links(&[(own, "spring.cloud.config.fail-fast: true\n")]).is_empty());
        assert_eq!(links(&[(own, "spring.cloud.config.discovery.enabled: false\n")]).len(), 2);
        assert!(keeps_settings("spring-cloud-starter-consul-config") && !keeps_settings("spring-cloud-config-server"));
        // A config server that hands out files of the workspace.
        let server =
            "<project><dependencies>\n<dependency>\n<artifactId>spring-cloud-config-server</artifactId>\n</dependency>\n</dependencies></project>";
        let native = "spring.cloud.config.server.native.search-locations: classpath:/shared\n";
        let here = [("config/pom.xml", server), ("config/src/main/resources/application.yml", native), (own, uri)];
        let handed = |text: &'static str| links(&[&here[..], &[("config/src/main/resources/shared/gateway.yml", text)]].concat());
        assert_eq!(handed("server.port: 80\n").len(), 2);
        assert!(handed("zuul.ignoredServices: '*'\n").is_empty());
        // One that also hands out what marco does not read.
        for more in [
            "spring.cloud.config.server.native.search-locations: classpath:/shared,file:/etc/config\n",
            "spring.cloud.config.server.native.search-locations: 'classpath:/shared,classpath:/shared/{application}'\n",
            "spring.cloud.config.server.overrides.zuul.ignored-services: '*'\n",
        ] {
            assert!(links(&[&here[..], &[("config/src/main/resources/application-more.yml", more)]].concat()).is_empty());
        }
        // One that reads a repository of its own.
        let git = [
            ("config/pom.xml", server),
            ("config/src/main/resources/application.yml", "spring.cloud.config.server.git.uri: https://x/y\n"),
            (own, uri),
        ];
        assert!(links(&git).is_empty());
        let other = [&here[..], &[(own, "spring.cloud.config.uri: https://config.corp.example:8888\n")]].concat();
        assert!(links(&other).is_empty());
        let and_git = [&here[..], &[("config/src/main/resources/application-git.yml", "spring.cloud.config.server.git.uri: https://x/y\n")]].concat();
        assert!(links(&and_git).is_empty());
    }

    #[test]
    fn only_an_annotation_turns_a_gateway_on() {
        assert_eq!(enabled(GATEWAY), Some(3));
        assert_eq!(enabled("@SpringBootApplication @EnableZuulProxy\nclass A {}"), Some(1));
        assert_eq!(enabled("/*\n@EnableZuulProxy\n*/\nclass A {}"), None);
        assert_eq!(enabled("import org.springframework.cloud.netflix.zuul.EnableZuulProxy;"), None);
        assert_eq!(enabled("@org.springframework.cloud.netflix.zuul.EnableZuulProxy\nclass A {}"), Some(1));
        assert_eq!(enabled("@MyEnableZuulProxy class A {}"), None);
        assert_eq!(enabled("@EnableZuulProxyThing class A {}"), None);
        assert_eq!(enabled("@SpringBootApplication /*\n@EnableZuulProxy\n*/\nclass A {}"), None);
        assert_eq!(enabled("/* gw */ @EnableZuulProxy\nclass A {}"), Some(1));
        assert_eq!(enabled("class A { String s = \"@EnableZuulProxy\"; }"), None);
    }
}
