//! Spring Cloud Gateway routes: a route the gateway serves, and the URL it
//! forwards matching requests to. Routes come from the Java DSL
//! (`builder.routes().route(r -> r.path("/orders/**").filters(f -> f.stripPrefix(1)).uri("lb://orders"))`)
//! and from `spring.cloud.gateway.routes` in `application.yml`, in shortcut
//! form (`Path=/orders/**`, `Method=GET`, `StripPrefix=1`) or full form
//! (`name: Path` with `args: {patterns: /orders/**}`).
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

/// The routes `application*.yml` and `.properties` files declare, each with
/// the line its `uri` is on.
pub(super) fn configured(files: &[TextFile]) -> Vec<(Forward, Location)> {
    let mut out = Vec::new();
    for f in files.iter().filter(|f| config::spring_profile(&f.rel).is_some()) {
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
                out.push((route, Location { file: f.rel.clone(), line, column: 1 }));
            }
        }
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
