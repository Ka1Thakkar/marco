//! Spring Cloud Gateway routes: a route the gateway serves, and the URL it
//! forwards matching requests to. Routes come from the Java DSL
//! (`builder.routes().route(r -> r.path("/orders/**").filters(f -> f.stripPrefix(1)).uri("lb://orders"))`)
//! and from `spring.cloud.gateway.routes` in `application.yml`, in shortcut
//! form (`Path=/orders/**`, `Method=GET`, `StripPrefix=1`) or full form
//! (`name: Path` with `args: {patterns: /orders/**}`). Its predecessor Zuul
//! declares them under `zuul.routes`
//! (`orders: {path: /orders/**, serviceId: order-service}`).
//!
//! The forwarded URL is the route's `uri` with the request's path after the
//! filters. A pattern that ends in `/**` forwards many paths; its URL ends in
//! `{**}`, which reaches the service but no single route of it.

use std::collections::BTreeMap;

use marco_graph::Location;

use crate::config;
use crate::source::TextFile;

/// One gateway route.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Forward {
    /// Path patterns (`/orders/**`); one route each.
    pub patterns: Vec<String>,
    /// HTTP methods the route accepts; empty for any.
    pub verbs: Vec<String>,
    pub uri: String,
    /// `StripPrefix=n`: path segments dropped before forwarding.
    pub strip: usize,
    /// `PrefixPath=/api`: put before the path.
    pub prefix: Option<String>,
    /// `SetPath=/x`: the path forwarded instead.
    pub set: Option<String>,
    /// `RewritePath=regexp, replacement`.
    pub rewrite: Option<(String, String)>,
    /// Declared under `zuul.routes`, not for Spring Cloud Gateway.
    pub zuul: bool,
    /// The application it is for, when a config server hands its file out.
    pub app: Option<String>,
}

impl Forward {
    /// The URL a request matching `pattern` is forwarded to.
    pub fn url(&self, pattern: &str) -> String {
        let path = if let Some(set) = &self.set {
            set.clone()
        } else {
            let parts: Vec<String> = pattern
                .split('/')
                .filter(|p| !p.is_empty())
                .skip(self.strip)
                .map(|p| match p {
                    "**" => "{**}".to_string(),
                    "*" => "{*}".to_string(),
                    _ => p.to_string(),
                })
                .collect();
            let path = format!("/{}", parts.join("/"));
            let path = match &self.prefix {
                Some(prefix) => format!("{}{}", prefix.trim_end_matches('/'), if path == "/" { String::new() } else { path }),
                None => path,
            };
            match &self.rewrite {
                Some((regexp, replacement)) => rewrite(regexp, replacement, &path).unwrap_or_else(|| "/{?}".into()),
                None => path,
            }
        };
        let base = self.uri.trim_end_matches('/');
        // A `uri` with a path of its own is replaced by the request's path, as the gateway does.
        let base = match base.split_once("://").filter(|_| !base.contains('{')) {
            Some((scheme, rest)) => format!("{scheme}://{}", rest.split('/').next().unwrap_or(rest)),
            None => base.to_string(),
        };
        format!("{base}{path}")
    }

    /// A predicate or filter in shortcut form: `Path=/a/**,/b`, `StripPrefix=1`.
    fn shortcut(&mut self, s: &str) {
        let Some((name, value)) = s.split_once('=') else { return };
        let values = || value.split(',').map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        match name.trim() {
            "Path" => self.patterns.extend(values()),
            "Method" => self.verbs.extend(values().map(|v| v.to_ascii_uppercase())),
            "StripPrefix" => self.strip = value.trim().parse().unwrap_or(0),
            "PrefixPath" => self.prefix = Some(value.trim().to_string()),
            "SetPath" => self.set = Some(value.trim().to_string()),
            "RewritePath" => {
                let (regexp, replacement) = value.split_once(',').unwrap_or((value, ""));
                self.rewrite = Some((regexp.trim().to_string(), replacement.trim().to_string()));
            }
            _ => {}
        }
    }
}

/// `RewritePath` for the regular expressions gateways are configured with:
/// a literal prefix, then one group that takes the rest (`/api/(?<segment>.*)`,
/// `/api/?(.*)`), replaced by text that puts the group back (`/$\{segment}`,
/// `/v2/$1`). `None` for any other expression, or a path it does not match.
pub(super) fn rewrite(regexp: &str, replacement: &str, path: &str) -> Option<String> {
    let regexp = regexp.trim_start_matches('^');
    let open = regexp.find('(')?;
    let (prefix, group) = regexp.split_at(open);
    let group = group.trim_end_matches('$');
    let name = match group.strip_prefix("(?<").or_else(|| group.strip_prefix("(?P<")) {
        Some(rest) => {
            let (name, body) = rest.split_once('>')?;
            if !matches!(body, ".*)" | ".+)") {
                return None;
            }
            Some(name)
        }
        None if matches!(group, "(.*)" | "(.+)") => None,
        None => return None,
    };
    if prefix.contains(['(', '[', '*', '+', '|', '\\', '.']) && !prefix.ends_with("/?") {
        return None;
    }
    let rest = match prefix.strip_suffix("/?") {
        Some(p) => path.strip_prefix(p).map(|r| r.strip_prefix('/').unwrap_or(r)),
        None => path.strip_prefix(prefix),
    }?;
    let replacement = replacement.replace("$\\{", "${");
    let out = match name {
        Some(n) => replacement.replace(&format!("${{{n}}}"), rest),
        None => replacement.replace("${1}", rest).replace("$1", rest),
    };
    Some(if out.starts_with('/') { out } else { format!("/{out}") })
}

const ROUTES: [&str; 3] = ["spring.cloud.gateway.routes", "spring.cloud.gateway.server.webflux.routes", "spring.cloud.gateway.server.webmvc.routes"];

/// The routes under `zuul.routes` in an application's files (each with the
/// profile its name gives it), and where each is. A route's id is its service
/// when it names neither a `serviceId` nor a `url`, and a route written as
/// `orders: /orders/**` only gives its path. What a profile sets is put over
/// what the route has without one.
fn zuul(files: &[(&TextFile, String)]) -> Vec<(Forward, Location)> {
    #[derive(Clone)]
    struct Route {
        at: Location,
        path: Option<String>,
        service: Option<String>,
        url: Option<String>,
        strip: Option<bool>,
    }
    // Relaxed binding: `serviceId`, `service-id`.
    let canonical = |k: &str| k.replace(['-', '_'], "").to_ascii_lowercase();
    // (profile, id) → route; the profile `""` sorts first.
    let mut routes: BTreeMap<(String, String), Route> = BTreeMap::new();
    let mut prefixes: BTreeMap<String, String> = BTreeMap::new();
    let mut strips: BTreeMap<String, bool> = BTreeMap::new();
    for (file, named) in files {
        for p in config::spring_properties(&file.rel, &file.text) {
            let Some(key) = p.key.strip_prefix("zuul.") else { continue };
            let profile = if p.profile.is_empty() { named.clone() } else { p.profile };
            let yes = p.value.trim() != "false";
            match canonical(key).as_str() {
                "prefix" => {
                    prefixes.insert(profile, p.value);
                    continue;
                }
                "stripprefix" => {
                    strips.insert(profile, yes);
                    continue;
                }
                _ => {}
            }
            let Some(rest) = key.strip_prefix("routes.") else { continue };
            let (id, field) = match rest.rsplit_once('.') {
                Some((id, f)) => (id, canonical(f)),
                None => (rest, String::new()),
            };
            let known = ["path", "serviceid", "url", "stripprefix"].contains(&field.as_str());
            if !known && !p.value.starts_with('/') {
                continue; // `sensitiveHeaders`, `retryable`
            }
            let at = Location { file: file.rel.clone(), line: p.line, column: 1 };
            let route = routes.entry((profile, if known { id } else { rest }.to_string())).or_insert_with(|| Route {
                at,
                path: None,
                service: None,
                url: None,
                strip: None,
            });
            match field.as_str() {
                "serviceid" => route.service = Some(p.value),
                "url" => route.url = Some(p.value),
                "stripprefix" => route.strip = Some(yes),
                _ => route.path = Some(p.value),
            }
        }
    }
    // A prefix a profile sets is for the routes it does not mention too.
    let global: Vec<String> = prefixes.keys().chain(strips.keys()).filter(|p| !p.is_empty()).cloned().collect();
    for profile in global {
        let shared: Vec<(String, Route)> = routes.iter().filter(|((p, _), _)| p.is_empty()).map(|((_, id), r)| (id.clone(), r.clone())).collect();
        for (id, r) in shared {
            routes.entry((profile.clone(), id)).or_insert(r);
        }
    }
    let mut out: Vec<(Forward, Location)> = Vec::new();
    for ((profile, id), r) in &routes {
        let base = routes.get(&(String::new(), id.clone())).unwrap_or(r);
        let set = |of: fn(&Route) -> &Option<String>| of(r).clone().or_else(|| of(base).clone()).filter(|v| !v.is_empty());
        let id = id.trim_matches(['[', ']', '"']);
        // Naming a service in a profile replaces a URL set without one, and the reverse.
        let place = r.url.clone().or_else(|| r.service.clone()).filter(|p| !p.is_empty());
        let place = place.or_else(|| set(|r| &r.url)).or_else(|| set(|r| &r.service)).unwrap_or_else(|| id.to_string());
        if place.starts_with("forward:") {
            continue; // handled by the gateway itself
        }
        let path = set(|r| &r.path).unwrap_or_else(|| format!("/{id}/**"));
        let path = format!("/{}", path.trim_start_matches('/'));
        let segments = |s: &str| s.split('/').filter(|p| !p.is_empty()).count();
        let prefix = prefixes.get(profile).or_else(|| prefixes.get("")).map(|p| p.trim_matches('/')).unwrap_or("");
        // What comes before the wildcard is dropped, unless the route keeps it.
        let own = match path.find('*') {
            Some(i) if r.strip.or(base.strip).unwrap_or(true) => segments(&path[..i]),
            _ => 0,
        };
        let place = super::http::placeholders(&place);
        // A URL's own path stays in front of the request's.
        let (uri, mut front) = match place.split_once("://") {
            Some((scheme, rest)) if !place.contains('{') => match rest.split_once('/') {
                Some((host, base)) => (format!("{scheme}://{host}"), base.trim_matches('/').to_string()),
                None => (place.clone(), String::new()),
            },
            Some(_) => (place, String::new()),
            None if place.starts_with('{') => (place, String::new()),
            None => (format!("lb://{place}"), String::new()),
        };
        // The prefix for every route goes too, or stays in front of what is left.
        if !strips.get(profile).or_else(|| strips.get("")).copied().unwrap_or(true) {
            front = format!("{front}/{prefix}");
        }
        let front = front.trim_matches('/');
        let route = Forward {
            patterns: vec![if prefix.is_empty() { path } else { format!("/{prefix}{path}") }],
            uri,
            strip: segments(prefix) + own,
            prefix: (!front.is_empty()).then(|| format!("/{front}")),
            zuul: true,
            ..Forward::default()
        };
        if !out.iter().any(|(o, _)| *o == route) {
            out.push((route, r.at.clone()));
        }
    }
    out
}

/// The routes `application*.yml` and `.properties` files declare, each with
/// the line its `uri` is on.
pub(super) fn configured(files: &[TextFile]) -> Vec<(Forward, Location)> {
    let mut out = Vec::new();
    // Other resource files count only when a config server hands them out.
    let served = config::served_folders(files.iter().map(|f| (f.rel.as_str(), f.text.as_str())));
    let mut names: Vec<String> = Vec::new();
    if !served.is_empty() {
        let spring = files.iter().filter(|f| config::kind(&f.rel) == Some(config::Kind::Spring));
        names.extend(spring.flat_map(|f| config::spring_properties(&f.rel, &f.text)).filter(|p| p.key == "spring.application.name").map(|p| p.value));
    }
    let profiles = config::profiles(files.iter().map(|f| f.rel.as_str()));
    // An application's Zuul files, by folder and application.
    #[allow(clippy::type_complexity)]
    let mut zuuls: BTreeMap<(&str, Option<String>), Vec<(&TextFile, String)>> = BTreeMap::new();
    for f in files {
        let (app, profile) = match config::kind(&f.rel) {
            Some(config::Kind::Spring) => (None, config::spring_profile(&f.rel).unwrap_or("").to_string()),
            Some(config::Kind::Shared) if served.iter().any(|(folder, _)| folder == config::dir(&f.rel)) => {
                let (app, profile) = config::application(config::stem(&f.rel), |n| names.iter().any(|a| a.eq_ignore_ascii_case(n)), &profiles);
                (Some(app.to_string()), profile.to_string())
            }
            _ => continue,
        };
        if f.text.contains("zuul") {
            zuuls.entry((config::dir(&f.rel), app.clone())).or_default().push((f, profile));
        }
        if !f.text.contains("gateway") {
            continue;
        }
        // (routes key, index) → (forward, line of its uri)
        let mut routes: BTreeMap<(usize, usize), (Forward, usize)> = BTreeMap::new();
        // Full-form predicates and filters: (route, list, index) → (name, args in order).
        #[allow(clippy::type_complexity)]
        let mut full: BTreeMap<((usize, usize), String, usize), (Option<String>, Vec<(String, String)>)> = BTreeMap::new();
        for p in config::spring_properties(&f.rel, &f.text) {
            let Some((which, rest)) = ROUTES.iter().enumerate().find_map(|(i, r)| p.key.strip_prefix(r).map(|rest| (i, rest))) else { continue };
            let Some((index, field)) = rest.strip_prefix('[').and_then(|r| r.split_once("].")) else { continue };
            let Ok(index) = index.parse::<usize>() else { continue };
            let (route, line) = routes.entry((which, index)).or_insert_with(|| (Forward::default(), p.line));
            let list = field.split('[').next().unwrap_or(field);
            match list {
                "uri" => {
                    route.uri = super::http::placeholders(&p.value);
                    *line = p.line;
                }
                "predicates" | "filters" => {
                    // `predicates[0]` is a shortcut; `predicates[0].name` and `predicates[0].args.x` the full form.
                    let Some((j, sub)) = field[list.len()..].strip_prefix('[').and_then(|r| r.split_once(']')) else { continue };
                    let Ok(j) = j.parse::<usize>() else { continue };
                    if sub.is_empty() {
                        route.shortcut(&p.value);
                        continue;
                    }
                    let entry = full.entry(((which, index), list.to_string(), j)).or_default();
                    match sub.strip_prefix('.') {
                        Some("name") => entry.0 = Some(p.value.clone()),
                        Some(arg) if arg.starts_with("args.") => {
                            let key = arg["args.".len()..].split('[').next().unwrap_or("").to_string();
                            entry.1.push((key, p.value.clone()));
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        for ((key, _, _), (name, args)) in full {
            let (Some(name), Some((route, _))) = (name, routes.get_mut(&key)) else { continue };
            let value = |k: &str, i: usize| args.iter().find(|(a, _)| a == k).or_else(|| args.get(i)).map(|(_, v)| v.clone()).unwrap_or_default();
            let joined = if name == "RewritePath" {
                format!("{},{}", value("regexp", 0), value("replacement", 1))
            } else {
                args.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(",")
            };
            route.shortcut(&format!("{name}={joined}"));
        }
        for (_, (route, line)) in routes {
            if !route.uri.is_empty() && !route.patterns.is_empty() {
                let route = Forward { app: app.clone(), ..route };
                out.push((route, Location { file: f.rel.clone(), line, column: 1 }));
            }
        }
    }
    for ((_, app), files) in zuuls {
        out.extend(zuul(&files).into_iter().map(|(r, at)| (Forward { app: app.clone(), ..r }, at)));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwarded_urls() {
        let mut f = Forward { uri: "lb://orders/ignored".into(), strip: 1, ..Default::default() };
        assert_eq!(f.url("/api/orders/**"), "lb://orders/orders/{**}");
        f.strip = 0;
        f.prefix = Some("/v1".into());
        assert_eq!(f.url("/orders/{id}"), "lb://orders/v1/orders/{id}");
        f.set = Some("/health".into());
        assert_eq!(f.url("/x"), "lb://orders/health");
        let f = Forward { uri: "http://orders".into(), rewrite: Some(("/api/(?<segment>.*)".into(), "/$\\{segment}".into())), ..Default::default() };
        assert_eq!(f.url("/api/orders/**"), "http://orders/orders/{**}");
    }

    #[test]
    fn rewrites() {
        assert_eq!(rewrite("^/api/v1/(?<rest>.*)$", "/v2/${rest}", "/api/v1/orders/{id}").as_deref(), Some("/v2/orders/{id}"));
        assert_eq!(rewrite("/api/?(.*)", "/$1", "/api").as_deref(), Some("/"));
        assert_eq!(rewrite("/api/(.+)", "$1", "/api/x").as_deref(), Some("/x"));
        assert_eq!(rewrite("/(?<a>[a-z]+)/(?<b>.*)", "/${b}", "/x/y"), None);
        assert_eq!(rewrite("/api/(?<r>.*)", "/${r}", "/other/x"), None);
    }

    #[test]
    fn zuul_routes() {
        let yml = "zuul:\n  ignoredServices: '*'\n  routes:\n    auth-service:\n      path: /uaa/**\n      url: http://auth-service:5000\n      stripPrefix: false\n      sensitiveHeaders:\n    one:\n      path: /api/one/**\n      service-id: Service-One\n    two: /two/**\n    old:\n      path: /old/**\n      url: http://legacy/v1\n    here:\n      path: /here/**\n      url: forward:/local\n    any:\n      path: /**\n      serviceId: web\n";
        let found = configured(&[TextFile { rel: "gw/src/main/resources/application.yml".into(), text: yml.into() }]);
        let mut got: Vec<(String, String)> = found.iter().map(|(r, _)| (r.patterns[0].clone(), r.url(&r.patterns[0]))).collect();
        got.sort();
        let want = [
            ("/**", "lb://web/{**}"),
            ("/api/one/**", "lb://Service-One/{**}"),
            ("/old/**", "http://legacy/v1/{**}"),
            ("/two/**", "lb://two/{**}"),
            ("/uaa/**", "http://auth-service:5000/uaa/{**}"),
        ];
        assert_eq!(got, want.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(found[1].1.line, 5);
        // A prefix for every route, dropped with the route's own.
        let text = "zuul.prefix=/api\nzuul.routes.orders.path=/orders/**\n".into();
        let found = configured(&[TextFile { rel: "gw/src/main/resources/application.properties".into(), text }]);
        assert_eq!((found[0].0.patterns[0].as_str(), found[0].0.url("/api/orders/**").as_str()), ("/api/orders/**", "lb://orders/{**}"));
    }

    #[test]
    fn zuul_profiles_and_kept_prefixes() {
        let file = |rel: &str, text: &str| TextFile { rel: format!("gw/src/main/resources/{rel}"), text: text.into() };
        let urls = |files: &[TextFile]| -> Vec<(String, String)> {
            configured(files).iter().map(|(r, _)| (r.patterns[0].clone(), r.url(&r.patterns[0]))).collect()
        };
        let both = |a: &str, b: &str| (a.to_string(), b.to_string());
        // A profile's file sets one field of a route; the rest stays.
        let main = file("application.yml", "zuul:\n  prefix: /v1\n  routes:\n    orders:\n      path: /api/orders/**\n      serviceId: orders\n");
        let docker = file("application-docker.yml", "zuul.routes.orders.url: http://orders:80\n");
        assert_eq!(urls(&[docker, main]), [both("/v1/api/orders/**", "lb://orders/{**}"), both("/v1/api/orders/**", "http://orders:80/{**}")]);
        // The prefix is kept and the route's own part still goes.
        let kept = file("application.yml", "zuul:\n  prefix: /api\n  strip-prefix: false\n  routes:\n    orders: /orders/**\n");
        assert_eq!(urls(&[kept]), [both("/api/orders/**", "lb://orders/api/{**}")]);
        // A prefix only a profile sets.
        let plain = file("application.yml", "zuul.routes.orders: /orders/**\n");
        let v2 = file("application-docker.yml", "zuul.prefix: /v2\n");
        assert_eq!(urls(&[plain, v2]), [both("/orders/**", "lb://orders/{**}"), both("/v2/orders/**", "lb://orders/{**}")]);
        // A file no config server hands out configures nothing.
        assert!(urls(&[file("samples/example.yml", "zuul.routes.orders: /orders/**\n")]).is_empty());
    }

    #[test]
    fn full_form_routes() {
        let yml = "spring:\n  cloud:\n    gateway:\n      routes:\n        - id: orders\n          uri: lb://orders\n          predicates:\n            - name: Path\n              args:\n                patterns: /api/orders/**\n            - name: Method\n              args:\n                methods: [GET, POST]\n          filters:\n            - name: RewritePath\n              args:\n                regexp: /api/(?<segment>.*)\n                replacement: /$\\{segment}\n";
        let found = configured(&[TextFile { rel: "gw/src/main/resources/application.yml".into(), text: yml.into() }]);
        let (r, _) = &found[0];
        assert_eq!(r.patterns, ["/api/orders/**"]);
        assert_eq!(r.verbs, ["GET", "POST"]);
        assert_eq!(r.url("/api/orders/**"), "lb://orders/orders/{**}");
    }

    #[test]
    fn routes_from_yaml() {
        let yml = "spring:\n  cloud:\n    gateway:\n      routes:\n        - id: orders\n          uri: ${ORDERS_URL:http://orders:8080}\n          predicates:\n            - Path=/api/orders/**,/api/carts\n            - Method=GET,POST\n          filters:\n            - StripPrefix=1\n";
        let found = configured(&[TextFile { rel: "gw/src/main/resources/application.yml".into(), text: yml.into() }]);
        assert_eq!(found.len(), 1);
        let (r, at) = &found[0];
        assert_eq!(r.patterns, ["/api/orders/**", "/api/carts"]);
        assert_eq!(r.verbs, ["GET", "POST"]);
        assert_eq!(r.strip, 1);
        assert_eq!(at.line, 6);
        assert_eq!(r.url("/api/carts"), "{env:ORDERS_URL=http://orders:8080}/carts");
    }
}
