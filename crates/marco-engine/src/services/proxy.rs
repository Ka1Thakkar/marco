//! Reverse proxies: nginx and Apache configuration that forwards requests to
//! other services (`proxy_pass`, `ProxyPass`).
//!
//! A forward becomes a link between two services, not a route of the proxy: a
//! `location /` takes every path, so as a route it would fit any client call.

use std::collections::{BTreeMap, BTreeSet};

use marco_graph::{Confidence, Edge, EdgeKind, Location, Provenance, Source};
use serde_json::json;

use super::{Service, Services, basename, location, redact};
use crate::config::{self, ConfigFile, Kind};

/// The server a configuration file is written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Product {
    Nginx,
    Apache,
}

impl Product {
    fn name(self) -> &'static str {
        match self {
            Product::Nginx => "nginx",
            Product::Apache => "apache",
        }
    }

    /// Does an image or a path inside one belong to this server?
    fn runs(self, text: &str) -> bool {
        let words: &[&str] = match self {
            Product::Nginx => &["nginx", "openresty"],
            Product::Apache => &["httpd", "apache", "apache2"],
        };
        text.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|w| words.contains(&w))
    }
}

/// One rule: requests under `path` go to `url`, whose `{env:NAME}` markers are
/// filled from the environment of the service that runs the proxy.
#[derive(Clone, Debug, PartialEq)]
struct Rule {
    path: String,
    url: String,
    line: usize,
}

/// What a proxy's configuration file says.
#[derive(Clone, Debug, Default, PartialEq)]
struct Rules {
    rules: Vec<Rule>,
    /// `upstream` or `balancer://` name → the addresses behind it.
    groups: BTreeMap<String, BTreeSet<String>>,
}

/// A link from the service that runs a proxy to one it forwards to.
#[derive(Clone, Debug)]
pub(super) struct Forward {
    from: usize,
    to: usize,
    path: String,
    url: String,
    at: Location,
    /// The configuration is known to run in `from`, and the address names `to`.
    sure: bool,
}

/// A directive: its words, whether it opens a block, and its line. A word of
/// `}` closes the innermost block.
struct Directive {
    words: Vec<String>,
    opens: bool,
    line: usize,
}

/// The directives of an nginx configuration.
fn nginx_directives(text: &str) -> Vec<Directive> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let (mut line, mut start) = (1, 1);
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\n' {
            line += 1;
        }
        if let Some(q) = quote {
            match c {
                '\\' if chars.peek() == Some(&q) => word.extend(chars.next()),
                c if c == q => quote = None,
                c => word.push(c),
            }
            continue;
        }
        if words.is_empty() && word.is_empty() {
            start = line;
        }
        match c {
            '"' | '\'' if word.is_empty() => quote = Some(c),
            '#' if word.is_empty() => while chars.next_if(|c| *c != '\n').is_some() {},
            // `${NAME}` is a variable, not a block.
            '$' if chars.peek() == Some(&'{') => {
                word.push(c);
                while let Some(c) = chars.next_if(|c| *c != '\n') {
                    word.push(c);
                    if c == '}' {
                        break;
                    }
                }
            }
            c if c.is_whitespace() || matches!(c, ';' | '{' | '}') => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                if matches!(c, ';' | '{') && !words.is_empty() {
                    out.push(Directive { words: std::mem::take(&mut words), opens: c == '{', line: start });
                }
                if c == '}' {
                    words.clear();
                    out.push(Directive { words: vec!["}".into()], opens: false, line });
                }
            }
            c => word.push(c),
        }
    }
    out
}

/// The directives of an Apache configuration, one to a line. `<Location /x>`
/// opens a block and `</Location>` closes it.
fn apache_directives(text: &str) -> Vec<Directive> {
    let mut out = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((n, first)) = lines.next() {
        let mut full = first.trim().to_string();
        while full.ends_with('\\') {
            full.pop();
            let Some((_, more)) = lines.next() else { break };
            full.push(' ');
            full.push_str(more.trim());
        }
        if full.starts_with('#') || full.is_empty() {
            continue;
        }
        if full.starts_with("</") {
            out.push(Directive { words: vec!["}".into()], opens: false, line: n + 1 });
            continue;
        }
        let opens = full.starts_with('<');
        let body = if opens { full.trim_start_matches('<').trim_end_matches('>') } else { &full };
        let mut words = Vec::new();
        let mut rest = body.trim_start();
        while !rest.is_empty() {
            let (word, after) = match rest.chars().next().filter(|c| matches!(c, '"' | '\'')) {
                Some(q) => rest[1..].split_once(q).unwrap_or((&rest[1..], "")),
                None => rest.split_once(char::is_whitespace).unwrap_or((rest, "")),
            };
            words.push(word.to_string());
            rest = after.trim_start();
        }
        if !words.is_empty() {
            out.push(Directive { words, opens, line: n + 1 });
        }
    }
    out
}

/// `text` with its variables filled in: from `set` where the file gives a
/// variable one value, else as an `{env:NAME}` marker for `${NAME}`. A `$name`
/// nginx fills per request stays, so an address holding one names no service.
fn fill(text: &str, set: &BTreeMap<String, BTreeSet<String>>, depth: usize) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find('$') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let braced = after.strip_prefix('{').and_then(|a| a.split_once('}'));
        let (name, next) = match braced {
            Some((name, next)) => (name, next),
            None => after.split_at(after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(after.len())),
        };
        match set.get(name).map(|v| v.iter().collect::<Vec<_>>()).as_deref() {
            Some([one]) if depth < 4 => out.push_str(&fill(one, set, depth + 1)),
            // The path the client asked for.
            None if matches!(name, "request_uri" | "uri" | "document_uri") => out.push('/'),
            None if braced.is_some() && config::env_name(name) => out.push_str(&format!("{{env:{name}}}")),
            _ => out.push_str(&format!("${name}")),
        }
        rest = next;
    }
    out.push_str(rest);
    out
}

fn nginx(text: &str) -> Rules {
    let directives = nginx_directives(text);
    let mut set: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for d in &directives {
        if let [word, name, value] = d.words.as_slice()
            && word == "set"
        {
            set.entry(name.trim_start_matches('$').to_string()).or_default().insert(value.clone());
        }
    }
    let mut out = Rules::default();
    let mut blocks: Vec<&[String]> = Vec::new();
    for d in &directives {
        let word = d.words[0].as_str();
        if word == "}" {
            blocks.pop();
        } else if d.opens {
            blocks.push(&d.words);
        } else if let (Some(argument), Some(block)) = (d.words.get(1), blocks.last()) {
            if word == "server" && block[0] == "upstream" {
                out.groups.entry(block.get(1).cloned().unwrap_or_default().to_ascii_lowercase()).or_default().insert(fill(argument, &set, 0));
            } else if word == "proxy_pass" {
                // The last word: `location ~* \.php$`, `location = /health`.
                let path = blocks.iter().rev().find(|b| b[0] == "location").and_then(|b| b.last());
                let path = path.cloned().unwrap_or_else(|| "/".into());
                out.rules.push(Rule { path, url: fill(argument, &set, 0), line: d.line });
            }
        }
    }
    out
}

fn apache(text: &str) -> Rules {
    let directives = apache_directives(text);
    let mut set: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for d in &directives {
        if let [word, name, value] = d.words.as_slice()
            && word.eq_ignore_ascii_case("Define")
        {
            set.entry(name.clone()).or_default().insert(value.clone());
        }
    }
    let mut out = Rules::default();
    let mut blocks: Vec<&[String]> = Vec::new();
    for d in &directives {
        let word = d.words[0].to_ascii_lowercase();
        if word == "}" {
            blocks.pop();
        } else if d.opens {
            blocks.push(&d.words);
        } else if word == "balancermember" {
            let group = blocks.iter().rev().find(|b| b[0].eq_ignore_ascii_case("Proxy")).and_then(|b| b.get(1)).and_then(|n| balancer(n));
            if let (Some(group), Some(member)) = (group, d.words.get(1)) {
                out.groups.entry(group).or_default().insert(fill(member, &set, 0));
            }
        } else if word == "proxypass" || word == "proxypassmatch" {
            // Inside `<Location /x>` the path is the block's.
            let within = blocks.iter().rev().find(|b| b[0].to_ascii_lowercase().starts_with("location")).and_then(|b| b.last());
            let (path, url) = match (within, &d.words[1..]) {
                (Some(path), [url, ..]) => (path, url),
                (None, [path, url, ..]) => (path, url),
                _ => continue,
            };
            // `ProxyPass /static !` keeps a path from being forwarded.
            if url != "!" {
                out.rules.push(Rule { path: fill(path, &set, 0), url: fill(url, &set, 0), line: d.line });
            }
        }
    }
    out
}

/// The name in `balancer://name/path`, lowercased.
fn balancer(url: &str) -> Option<String> {
    url.strip_prefix("balancer://").and_then(|r| r.split('/').next()).map(str::to_ascii_lowercase)
}

/// The rules of a configuration file and the server it is for, if it forwards anything.
fn read(text: &str) -> Option<(Product, Rules)> {
    let (product, rules) = if text.contains("proxy_pass") || text.contains("upstream") {
        (Product::Nginx, nginx(text))
    } else if text.to_ascii_lowercase().contains("proxypass") {
        (Product::Apache, apache(text))
    } else {
        return None;
    };
    (!rules.rules.is_empty() || !rules.groups.is_empty()).then_some((product, rules))
}

/// The addresses `url` stands for: those behind its upstream or balancer, else itself.
fn addresses(url: &str, groups: &BTreeMap<String, BTreeSet<String>>) -> Vec<String> {
    let Some((scheme, rest)) = url.split_once("://").filter(|(s, _)| !s.starts_with("unix:")) else { return Vec::new() };
    let host = rest.split('/').next().unwrap_or(rest).to_ascii_lowercase();
    let http = |member: &String| if member.contains("://") { member.clone() } else { format!("http://{member}") };
    match groups.get(&host) {
        Some(members) => members.iter().filter(|m| !m.starts_with("unix:")).map(http).collect(),
        None if scheme == "balancer" => Vec::new(),
        None => vec![url.to_string()],
    }
}

/// Is this address the machine the proxy itself runs on?
fn local(url: &str) -> bool {
    super::host_port(url).is_some_and(|(host, _)| matches!(host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0"))
}

impl Services {
    /// Read the workspace's proxy configuration. Each file belongs to the
    /// services that run it: the compose services mounting it into an nginx or
    /// Apache folder, else the service whose Dockerfile, in whose folder it is,
    /// builds on that server, else the one service running that server's image.
    /// Files nothing in the workspace runs are for a server set up elsewhere,
    /// which gets a service of its own when it forwards to one of the others.
    pub(super) fn proxies(&mut self, files: &[ConfigFile]) {
        // (file, product, rules, the services that run it)
        let mut found: Vec<(&ConfigFile, Product, Rules, Vec<usize>)> = Vec::new();
        for f in files.iter().filter(|f| config::kind(&f.rel) == Some(Kind::Proxy)) {
            if let Some((product, rules)) = read(&f.text) {
                found.push((f, product, rules, self.running(product, &f.rel, files)));
            }
        }
        let mut forwards = Vec::new();
        let mut outside: BTreeMap<Product, Vec<Forward>> = BTreeMap::new();
        for (f, product, rules, by) in &found {
            // An upstream may be in another file of the same server.
            let mut groups = rules.groups.clone();
            for (_, p, other, others) in &found {
                if p == product && others == by {
                    for (name, members) in &other.groups {
                        if !rules.groups.contains_key(name) {
                            groups.entry(name.clone()).or_default().extend(members.iter().cloned());
                        }
                    }
                }
            }
            let sample = f.rel.to_ascii_lowercase().split('/').any(|p| p.starts_with("example") || p.starts_with("sample") || p == "docs");
            let runners: Vec<Option<usize>> = match by.as_slice() {
                [] if sample => continue,
                [] => vec![None],
                some => some.iter().copied().map(Some).collect(),
            };
            for rule in &rules.rules {
                for from in &runners {
                    let env: Vec<&Service> = from.iter().map(|&i| &self.list[i]).collect();
                    for address in addresses(&rule.url, &groups) {
                        for x in self.expand_in(&env, &address) {
                            // Inside a container `localhost` is the container.
                            if from.is_some() && local(&x.url) {
                                continue;
                            }
                            let Some(target) = self.target(&x.url) else { continue };
                            let Some(to) = self.list.iter().position(|s| std::ptr::eq(s, target.service)) else { continue };
                            let forward = Forward {
                                from: from.unwrap_or(self.list.len()),
                                to,
                                path: rule.path.clone(),
                                url: redact(&x.url),
                                at: location(&f.rel, rule.line, 1),
                                sure: from.is_some() && target.by_name,
                            };
                            match from {
                                Some(from) if *from == to => {}
                                Some(_) => forwards.push(forward),
                                None => outside.entry(*product).or_default().push(forward),
                            }
                        }
                    }
                }
            }
        }
        for (product, mut found) in outside {
            // A service of that name that does not run the file: which server reads it is unknown.
            if self.list.iter().any(|s| s.name.eq_ignore_ascii_case(product.name())) {
                continue;
            }
            let from = self.list.len();
            found.iter_mut().for_each(|f| f.from = from);
            self.list.push(Service {
                name: product.name().into(),
                root: None,
                source: "proxy",
                image: None,
                hosts: BTreeSet::new(),
                ports: BTreeSet::new(),
                env: BTreeMap::new(),
                props: BTreeMap::new(),
                from: None,
                depends: Vec::new(),
                mounts: Vec::new(),
                at: location(&found[0].at.file, 1, 1),
            });
            forwards.extend(found);
        }
        self.forwards = forwards;
    }

    /// The services that run a server of this product with the file `rel`.
    fn running(&self, product: Product, rel: &str, files: &[ConfigFile]) -> Vec<usize> {
        let holds = |folder: &str| rel == folder || rel.strip_prefix(folder).is_some_and(|r| r.starts_with('/'));
        let some = |f: &dyn Fn(&Service) -> bool| -> Vec<usize> { (0..self.list.len()).filter(|&i| f(&self.list[i])).collect() };
        let mounted = some(&|s| s.mounts.iter().any(|(from, to)| !from.is_empty() && holds(from) && product.runs(to)));
        if !mounted.is_empty() {
            return mounted;
        }
        if let Some(i) = self.owner(rel) {
            let mut dockerfiles = files.iter().filter(|f| config::kind(&f.rel) == Some(Kind::Dockerfile) && self.owner(&f.rel) == Some(i));
            // Any stage: a frontend is built with Node, then served by nginx.
            if dockerfiles.any(|f| bases(&f.text).any(|image| product.runs(basename(image)))) {
                return vec![i];
            }
        }
        let images = some(&|s| s.image.as_deref().is_some_and(|i| product.runs(basename(i))));
        if images.len() == 1 { images } else { Vec::new() }
    }

    /// `requests` edges from each proxy to the services it forwards to, one per
    /// pair, listing every rule.
    pub(super) fn forwarded(&self) -> Vec<Edge> {
        let mut pairs: BTreeMap<(usize, usize), Vec<&Forward>> = BTreeMap::new();
        for f in &self.forwards {
            let rules = pairs.entry((f.from, f.to)).or_default();
            if !rules.iter().any(|o| (&o.path, &o.url, &o.at) == (&f.path, &f.url, &f.at)) {
                rules.push(f);
            }
        }
        pairs
            .into_iter()
            .map(|((from, to), rules)| {
                let (from, to) = (self.list[from].id(), self.list[to].id());
                let sure = rules.iter().any(|r| r.sure);
                let config = |r: &&Forward| json!({"variable": r.path, "value": r.url, "file": r.at.file, "line": r.at.line});
                Edge {
                    id: format!("requests:{from}->{to}"),
                    kind: EdgeKind::Requests,
                    locations: rules.iter().map(|r| r.at.clone()).collect(),
                    attrs: BTreeMap::from([
                        ("via".into(), json!("proxy")),
                        ("service".into(), json!(to)),
                        ("config".into(), json!(rules.iter().map(config).collect::<Vec<_>>())),
                    ]),
                    provenance: Provenance {
                        source: Source::Config,
                        rule: Some("services/proxy".into()),
                        confidence: if sure { Confidence::High } else { Confidence::Medium },
                        reason: Some(if sure {
                            "the proxy's configuration forwards to the service's host".into()
                        } else {
                            "a proxy configuration forwards to it, matched by port or not tied to a service that runs it".into()
                        }),
                    },
                    from,
                    to,
                }
            })
            .collect()
    }
}

/// The images a Dockerfile's stages build on.
fn bases(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|l| {
        let mut words = l.split_whitespace();
        words.next().filter(|w| w.eq_ignore_ascii_case("FROM"))?;
        words.find(|w| !w.starts_with("--"))
    })
}

#[cfg(test)]
mod tests {
    use super::super::discover;
    use super::*;

    /// Each link as `from -> to path url line confidence`.
    fn forwards(list: &[(&str, &str)]) -> Vec<String> {
        let files: Vec<ConfigFile> = list.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect();
        let edges = discover(&files).forwarded();
        let rules = |e: &Edge| e.attrs["config"].as_array().cloned().unwrap_or_default();
        let name = |id: &str| id.trim_start_matches("service:").to_string();
        let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
        edges
            .iter()
            .flat_map(|e| {
                rules(e).into_iter().map(move |c| {
                    let sure = if e.provenance.confidence == Confidence::High { "high" } else { "medium" };
                    format!("{} -> {} {} {} {} {sure}", name(&e.from), name(&e.to), text(&c["variable"]), text(&c["value"]), c["line"])
                })
            })
            .collect()
    }

    const COMPOSE: &str = "services:
  web:
    image: nginx:1.27
    environment: { API_HOST: api }
    volumes: ['./deploy/nginx:/etc/nginx/conf.d:ro']
  api:
    build: ./api
    ports: ['8000:8000']
  auth:
    build: ./auth
";

    #[test]
    fn nginx_forwards_to_the_services_it_names() {
        let conf = r#"
# proxy_pass http://auth;
upstream backend { least_conn; server api:8000 weight=2; server unix:/tmp/x.sock; }
server {
  set $login http://auth:9000;
  location / { proxy_pass http://backend; }
  location ~ "^/v[0-9]{1}/" {
    proxy_set_header Host $host; # not { a block
    proxy_pass
      "http://${API_HOST}:8000/v";
  }
  location = /login { proxy_pass $login$request_uri; }
  location /any { proxy_pass http://$host; }
  location /out { proxy_pass https://example.com; }
  location /self { proxy_pass http://localhost:8000; }
}
"#;
        let want = [
            "web -> api / http://api:8000 6 high",
            "web -> api ^/v[0-9]{1}/ http://api:8000/v 9 high",
            "web -> auth /login http://auth:9000/ 12 high",
        ];
        assert_eq!(forwards(&[("compose.yml", COMPOSE), ("deploy/nginx/site.conf", conf)]), want);
    }

    #[test]
    fn an_upstream_may_be_in_another_file_of_the_server() {
        let pass = "server { location /api { proxy_pass http://backend; } }";
        let upstream = "upstream backend { server api:8000; }";
        let files = [("compose.yml", COMPOSE), ("deploy/nginx/site.conf", pass), ("deploy/nginx/upstream.conf.template", upstream)];
        assert_eq!(forwards(&files), ["web -> api /api http://api:8000 1 high"]);
    }

    #[test]
    fn a_dockerfile_that_serves_with_nginx_runs_the_file_beside_it() {
        let compose = "services:\n  ui: { build: ./ui }\n  api: { build: ./api }\n";
        let conf = "location /api/ { proxy_pass http://api:8000/; }";
        let nginx = "FROM node AS build\nRUN npm run build\nFROM --platform=linux/amd64 nginxinc/nginx-unprivileged:1\nCOPY nginx.conf /etc/nginx/\n";
        let run = |dockerfile| forwards(&[("compose.yml", compose), ("ui/Dockerfile", dockerfile), ("ui/nginx.conf", conf)]);
        assert_eq!(run(nginx), ["ui -> api /api/ http://api:8000/ 1 high"]);
        // Nothing says the service runs nginx, so the server is one of its own.
        assert_eq!(run("FROM node\n"), ["nginx -> api /api/ http://api:8000/ 1 medium"]);
    }

    #[test]
    fn apache_forwards_by_path_block_and_balancer() {
        let conf = r#"
Define CART "/cart"
<IfModule proxy_module>
  ProxyPass "/static" !
  proxypass "${CART}" "http://localhost:11082"
  ProxyPassReverse "${CART}" "http://localhost:11082"
  # ProxyPass /old http://localhost:11080
  <Location "/shop">
    ProxyPass http://localhost:11081/ \
      retry=0
  </Location>
</IfModule>
<Proxy "balancer://pool">
  BalancerMember http://localhost:11080
</Proxy>
ProxyPass / balancer://pool/
"#;
        let port = |n: &str| format!("server:\n  port: {n}\n");
        let (a, b, c) = (port("11080"), port("11081"), port("11082"));
        let files = [
            ("content/pom.xml", ""),
            ("content/src/main/resources/application.yml", a.as_str()),
            ("product/pom.xml", ""),
            ("product/src/main/resources/application.yml", b.as_str()),
            ("cart/pom.xml", ""),
            ("cart/src/main/resources/application.yml", c.as_str()),
        ];
        let with = |rel| forwards(&[files.as_slice(), &[(rel, conf)]].concat());
        let want = [
            "apache -> cart /cart http://localhost:11082 5 medium",
            "apache -> content / http://localhost:11080 16 medium",
            "apache -> product /shop http://localhost:11081/ 9 medium",
        ];
        let mut got = with("conf/httpd-shop.conf");
        got.sort();
        assert_eq!(got, want);
        // A sample is not a server.
        assert!(with("docs/httpd-shop.conf").is_empty());
    }

    #[test]
    fn a_file_no_known_server_runs_is_left_alone_when_several_could() {
        let compose = "services:\n  nginx: { image: nginx }\n  edge: { image: nginx }\n  api: { build: ./api }\n";
        let conf = "location / { proxy_pass http://api; }";
        assert!(forwards(&[("compose.yml", compose), ("ops/site.conf", conf)]).is_empty());
        let one = "services:\n  edge: { image: nginx }\n  api: { build: ./api }\n";
        assert_eq!(forwards(&[("compose.yml", one), ("ops/site.conf", conf)]), ["edge -> api / http://api 1 high"]);
        // Nor does one that forwards outside the workspace make a service.
        let out = [("compose.yml", "services:\n  api: { build: ./api }\n"), ("ops/site.conf", "location / { proxy_pass http://example.com; }")];
        let files: Vec<ConfigFile> = out.iter().map(|(rel, text)| ConfigFile { rel: rel.to_string(), text: text.to_string() }).collect();
        assert_eq!(discover(&files).list.len(), 1);
    }

    #[test]
    fn broken_files_are_read_without_failing() {
        let whole = "upstream é { server api; }\nserver { set $a $a; location ~ \"x\\\"{\" { proxy_pass http://${A${B}$a$; } }\n<Location \"/é>\nProxyPass \"/ü\" 'http://api \\\n";
        for end in (0..=whole.len()).filter(|&i| whole.is_char_boundary(i)) {
            nginx(&whole[..end]);
            apache(&whole[..end]);
            nginx(&whole[end..]);
            apache(&whole[end..]);
        }
    }
}
