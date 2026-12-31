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

    /// The words a server is called by.
    fn words(self) -> &'static [&'static str] {
        match self {
            Product::Nginx => &["nginx", "openresty"],
            Product::Apache => &["httpd", "apache", "apache2"],
        }
    }

    /// Is this path in a container one of the server's folders (`/etc/nginx/conf.d`)?
    fn keeps(self, path: &str) -> bool {
        path.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).any(|w| self.words().contains(&w))
    }

    /// Does an image run this server? Every other word of its name has to say
    /// nothing: `nginx-unprivileged` is nginx, `nginx-prometheus-exporter` is not.
    fn image(self, image: &str) -> bool {
        const PLAIN: [&str; 15] = [
            "unprivileged",
            "alpine",
            "slim",
            "stable",
            "mainline",
            "server",
            "proxy",
            "reverse",
            "ssl",
            "brotli",
            "php",
            "fpm",
            "php7",
            "php8",
            "certbot",
        ];
        let image = basename(image.split('@').next().unwrap_or(image)).to_ascii_lowercase();
        let (name, tag) = image.split_once(':').unwrap_or((&image, ""));
        let words = |text: &str| text.split(['-', '_', '.']).map(String::from).collect::<Vec<_>>();
        let is = |w: &String| self.words().contains(&w.as_str());
        let named = words(name);
        // `php:8.3-apache` runs Apache.
        (named.iter().any(is) && named.iter().all(|w| is(w) || PLAIN.contains(&w.as_str()))) || (self == Product::Apache && words(tag).iter().any(is))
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
    groups: Groups,
}

type Groups = BTreeMap<String, BTreeSet<String>>;

/// Who runs a configuration file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Runners {
    /// These services, and whether that is certain.
    Known(Vec<usize>, bool),
    /// Nothing in the workspace: a server set up elsewhere.
    Outside,
    /// Several services could.
    Unclear,
}

/// More than any real file has; a longer one is not worth its time.
const MAX_RULES: usize = 1000;
const MAX_MEMBERS: usize = 64;

/// A link from the service that runs a proxy, or a cluster's ingress, to one it forwards to.
#[derive(Clone, Debug)]
pub(super) struct Forward {
    pub from: usize,
    pub to: usize,
    pub path: String,
    pub url: String,
    pub at: Location,
    /// The configuration is known to run in `from`, and the address names `to`.
    pub sure: bool,
    /// `proxy`, or `ingress`.
    pub via: &'static str,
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
    // `""` is a word too.
    let mut quoted = false;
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
            '"' | '\'' if word.is_empty() => {
                quote = Some(c);
                quoted = true;
            }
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
                if !word.is_empty() || quoted {
                    words.push(std::mem::take(&mut word));
                    quoted = false;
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

/// Variables a file sets, by the block they are set in: their values there, and
/// whether one of them always holds (is not in an `if`).
#[derive(Default)]
struct Variables(BTreeMap<String, BTreeMap<usize, (BTreeSet<String>, bool)>>);

impl Variables {
    fn set(&mut self, name: &str, block: usize, value: &str, always: bool) {
        let known = self.0.entry(name.to_string()).or_default().entry(block).or_default();
        known.0.insert(value.to_string());
        known.1 |= always;
    }

    /// The values a variable may have in `blocks`: those of the innermost block
    /// that always sets it, and those an `if` further in may set. `None` when
    /// the file does not set it there.
    fn values(&self, name: &str, blocks: &[usize]) -> Option<BTreeSet<&String>> {
        let by = self.0.get(name)?;
        let mut out = BTreeSet::new();
        for (values, always) in blocks.iter().rev().filter_map(|b| by.get(b)) {
            out.extend(values);
            if *always {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// `text` with its variables filled in, as code in `blocks` (the outermost
    /// first) sees them: from the innermost block that sets one, when it gives
    /// one value. `${NAME}` and `$NAME` that the file does not set become
    /// `{env:NAME}` markers. A `$name` nginx fills per request stays, so an
    /// address holding one names no service.
    fn fill(&self, text: &str, blocks: &[usize]) -> String {
        // Values may name each other, in circles or many times over.
        let out = self.expand(text, blocks, &mut 64, 0);
        // No address is this long.
        if out.len() > 2048 { "$".into() } else { out }
    }

    fn expand(&self, text: &str, blocks: &[usize], left: &mut usize, depth: usize) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(i) = rest.find('$') {
            if *left == 0 || out.len() > 2048 {
                break;
            }
            *left -= 1;
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            let braced = after.strip_prefix('{').and_then(|a| a.split_once('}'));
            let (name, next) = match braced {
                Some((name, next)) => (name, next),
                None => after.split_at(after.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(after.len())),
            };
            let shell = !name.is_empty() && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            match self.values(name, blocks).map(|v| v.into_iter().collect::<Vec<_>>()).as_deref() {
                Some([one]) if depth < 4 && one.len() <= 2048 => out.push_str(&self.expand(one, blocks, left, depth + 1)),
                // The path the client asked for.
                None if matches!(name, "request_uri" | "uri" | "document_uri") => out.push('/'),
                None if (shell || braced.is_some()) && config::env_name(name) => out.push_str(&format!("{{env:{name}}}")),
                _ => out.push_str(&format!("${name}")),
            }
            rest = next;
        }
        out.push_str(rest);
        out
    }
}

/// A block a directive is in: its number and its words.
type Block<'d> = (usize, &'d [String]);

/// Every directive that opens no block, with the blocks around it, the
/// outermost first. Block 0 is the file.
fn within<'d>(directives: &'d [Directive], mut each: impl FnMut(&'d Directive, &[usize], &[Block<'d>])) {
    let mut ids = vec![0];
    let mut blocks: Vec<Block> = Vec::new();
    for (i, d) in directives.iter().enumerate() {
        if d.words[0] == "}" {
            if blocks.pop().is_some() {
                ids.pop();
            }
        } else if d.opens {
            blocks.push((i + 1, &d.words));
            ids.push(i + 1);
        } else {
            each(d, &ids, &blocks);
        }
    }
}

fn nginx(text: &str) -> Rules {
    let directives = nginx_directives(text);
    let mut set = Variables::default();
    within(&directives, |d, _, blocks| {
        if let [word, name, value] = d.words.as_slice()
            && word == "set"
        {
            // What an `if` sets may or may not hold after it, in the block around it.
            let always = blocks.last().is_none_or(|(_, b)| b[0] != "if");
            let block = blocks.iter().rev().find(|(_, b)| b[0] != "if").map_or(0, |(id, _)| *id);
            set.set(name.trim_start_matches('$'), block, value, always);
        }
    });
    let mut out = Rules::default();
    within(&directives, |d, ids, blocks| {
        let word = d.words[0].as_str();
        let (Some(argument), Some((_, block))) = (d.words.get(1), blocks.last()) else { return };
        if word == "server" && block[0] == "upstream" {
            let members = out.groups.entry(block.get(1).cloned().unwrap_or_default().to_ascii_lowercase()).or_default();
            // `down` takes a server out of use.
            if !d.words.iter().any(|w| w == "down") {
                members.insert(set.fill(argument, ids));
            }
        } else if word == "proxy_pass" {
            // The last word: `location ~* \.php$`, `location = /health`.
            let path = blocks.iter().rev().find(|(_, b)| b[0] == "location").and_then(|(_, b)| b.last());
            let path = path.cloned().unwrap_or_else(|| "/".into());
            out.rules.push(Rule { path, url: set.fill(argument, ids), line: d.line });
        }
    });
    out
}

fn apache(text: &str) -> Rules {
    let directives = apache_directives(text);
    let mut set = Variables::default();
    // `Define` holds for the whole file, wherever it is.
    within(&directives, |d, _, _| {
        if let [word, name, value] = d.words.as_slice()
            && word.eq_ignore_ascii_case("Define")
        {
            set.set(name, 0, value, true);
        }
    });
    let mut out = Rules::default();
    within(&directives, |d, ids, blocks| {
        let word = d.words[0].to_ascii_lowercase();
        if word == "balancermember" {
            let group = blocks.iter().rev().find(|(_, b)| b[0].eq_ignore_ascii_case("Proxy")).and_then(|(_, b)| b.get(1)).and_then(|n| balancer(n));
            if let (Some(group), Some(member)) = (group, d.words.get(1)) {
                let members = out.groups.entry(group).or_default();
                // `status=+D` takes a member out of use.
                if !d.words.iter().any(|w| w.to_ascii_lowercase().strip_prefix("status=").is_some_and(|s| s.contains('d') && !s.contains("-d"))) {
                    members.insert(set.fill(member, ids));
                }
            }
        } else if word == "proxypass" || word == "proxypassmatch" {
            // Inside `<Location /x>` the path is the block's.
            let within = blocks.iter().rev().find(|(_, b)| b[0].to_ascii_lowercase().starts_with("location")).and_then(|(_, b)| b.last());
            let (path, url) = match (within, &d.words[1..]) {
                (Some(path), [url, ..]) => (path, url),
                (None, [path, url, ..]) => (path, url),
                _ => return,
            };
            // `ProxyPass /static !` keeps a path from being forwarded.
            if url != "!" {
                out.rules.push(Rule { path: set.fill(path, ids), url: set.fill(url, ids), line: d.line });
            }
        }
    });
    out
}

/// The name in `balancer://name/path`, lowercased.
fn balancer(url: &str) -> Option<String> {
    url.strip_prefix("balancer://").and_then(|r| r.split('/').next()).map(str::to_ascii_lowercase)
}

/// The rules of a configuration file and the server it is for, if it forwards anything.
fn read(text: &str) -> Option<(Product, Rules)> {
    let some = |r: &Rules| !r.rules.is_empty() || !r.groups.is_empty();
    // An Apache file may well say "upstream" in a comment.
    if text.contains("proxy_pass") || text.contains("upstream") {
        let rules = nginx(text);
        if some(&rules) {
            return Some((Product::Nginx, rules));
        }
    }
    text.to_ascii_lowercase().contains("proxypass").then(|| (Product::Apache, apache(text))).filter(|(_, r)| some(r))
}

/// The name an upstream or balancer would have to have for `url` to mean it.
fn group(url: &str) -> Option<String> {
    url.split_once("://").and_then(|(_, rest)| rest.split('/').next()).map(str::to_ascii_lowercase)
}

/// The folder a server's configuration starts in, for a file in it or in one of
/// the folders it usually includes: `nginx` for `nginx/conf.d/site.conf`.
fn tree(rel: &str) -> &str {
    let mut folder = config::dir(rel);
    loop {
        let name = basename(folder).to_ascii_lowercase();
        let included = name.ends_with(".d")
            || ["sites", "conf", "vhosts", "upstreams", "snippets", "includes", "include", "servers", "locations"].contains(&name.as_str())
            || name.starts_with("sites-")
            || name.starts_with("conf-");
        if !included {
            return folder;
        }
        folder = config::dir(folder);
    }
}

/// The addresses `url` stands for: those behind its upstream or balancer, else itself.
fn addresses(url: &str, groups: &Groups) -> Vec<String> {
    // `proxy_pass ${API_URL};`: the whole address is a setting.
    if url.starts_with("{env:") {
        return vec![url.to_string()];
    }
    let Some(name) = group(url).filter(|_| !url.starts_with("unix:")) else { return Vec::new() };
    let http = |member: &String| if member.contains("://") { member.clone() } else { format!("http://{member}") };
    match groups.get(&name) {
        Some(members) => members.iter().filter(|m| !m.starts_with("unix:")).take(MAX_MEMBERS).map(http).collect(),
        None if url.starts_with("balancer://") => Vec::new(),
        None => vec![url.to_string()],
    }
}

/// Is this address the machine the proxy itself runs on?
fn local(url: &str) -> bool {
    super::host_port(url).is_some_and(|(host, _)| matches!(host.as_str(), "localhost" | "127.0.0.1" | "0.0.0.0"))
}

impl Services {
    /// Read the workspace's proxy configuration. Files nothing in the workspace
    /// runs are for a server set up elsewhere, which gets a service of its own
    /// when it forwards to one of the others.
    pub(super) fn proxies(&mut self, files: &[ConfigFile]) {
        let bases: BTreeMap<&str, Vec<&str>> =
            files.iter().filter(|f| config::kind(&f.rel) == Some(Kind::Dockerfile)).map(|f| (f.rel.as_str(), bases(&f.text).collect())).collect();
        let mut found: Vec<(&ConfigFile, Product, Rules, Runners)> = Vec::new();
        for f in files.iter().filter(|f| config::kind(&f.rel) == Some(Kind::Proxy)) {
            let Some((product, rules)) = read(&f.text) else { continue };
            let by = self.running(product, f, &bases);
            let sample = f.rel.to_ascii_lowercase().split('/').any(|p| p.starts_with("example") || p.starts_with("sample") || p == "docs");
            if by != Runners::Unclear && !(by == Runners::Outside && sample) {
                found.push((f, product, rules, by));
            }
        }
        // An upstream may be in another file of the same server. Which files a
        // server set up elsewhere reads is unknown: those of one configuration folder.
        let server = |f: &ConfigFile, product: Product, by: &Runners| {
            let folder = if *by == Runners::Outside { tree(&f.rel).to_string() } else { String::new() };
            (product, by.clone(), folder)
        };
        let mut shared: BTreeMap<_, Groups> = BTreeMap::new();
        for (f, product, rules, by) in &found {
            let groups = shared.entry(server(f, *product, by)).or_default();
            for (name, members) in &rules.groups {
                groups.entry(name.clone()).or_default().extend(members.iter().cloned());
            }
        }
        // Names that are an upstream in some file of a server set up elsewhere.
        let elsewhere: BTreeSet<&String> = found.iter().filter(|(.., by)| *by == Runners::Outside).flat_map(|(_, _, r, _)| r.groups.keys()).collect();
        let mut forwards = Vec::new();
        let mut outside: BTreeMap<Product, Vec<Forward>> = BTreeMap::new();
        for (f, product, rules, by) in &found {
            let others = &shared[&server(f, *product, by)];
            let (runners, certain) = match by {
                Runners::Known(some, certain) => (some.iter().copied().map(Some).collect(), *certain),
                _ => (vec![None], false),
            };
            for rule in rules.rules.iter().take(MAX_RULES) {
                // The file's own upstream before one of the same name elsewhere.
                let name = group(&rule.url).unwrap_or_default();
                let own = rules.groups.contains_key(&name);
                // An upstream this file may or may not see: it may not be a host.
                if *by == Runners::Outside && !others.contains_key(&name) && elsewhere.contains(&name) {
                    continue;
                }
                let behind = addresses(&rule.url, if own { &rules.groups } else { others });
                for from in &runners {
                    let env: Vec<&Service> = from.iter().map(|&i| &self.list[i]).collect();
                    for x in behind.iter().flat_map(|a| self.expand_in(&env, a)) {
                        // Inside a container `localhost` is the container.
                        if from.is_some_and(|i| !self.list[i].host_network) && local(&x.url) {
                            continue;
                        }
                        let Some((to, named)) = self.reached(*from, &x.url).filter(|(to, _)| Some(*to) != *from) else { continue };
                        // The place of a server set up elsewhere is set once it has one.
                        let forward = Forward {
                            from: from.unwrap_or_default(),
                            to,
                            path: rule.path.clone(),
                            url: redact(&x.url),
                            at: location(&f.rel, rule.line, 1),
                            sure: certain && named,
                            via: "proxy",
                        };
                        match from {
                            Some(_) => forwards.push(forward),
                            None => outside.entry(*product).or_default().push(forward),
                        }
                    }
                }
            }
        }
        for (product, found) in outside {
            // A service of that name that does not run the file: which server reads it is unknown.
            if self.list.iter().any(|s| s.name.eq_ignore_ascii_case(product.name())) {
                continue;
            }
            let from = self.list.len();
            self.list.push(Service::new(product.name().into(), "proxy", location(&found[0].at.file, 1, 1)));
            forwards.extend(found.into_iter().map(|f| Forward { from, ..f }));
        }
        self.forwards = forwards;
    }

    /// The service an address reaches from the one at `from`, and whether its
    /// name says so there. A name in compose is first one of the same project's.
    fn reached(&self, from: Option<usize>, url: &str) -> Option<(usize, bool)> {
        let project = from.map(|i| &self.list[i]).filter(|s| s.source == "compose").map(|s| config::dir(&s.at.file));
        if let (Some(project), Some((host, _))) = (project, super::host_port(url)) {
            let of = |s: &Service| s.source == "compose" && config::dir(&s.at.file) == project;
            let mut near = (0..self.list.len()).filter(|&i| of(&self.list[i]) && self.list[i].hosts.contains(&host));
            match (near.next(), near.next()) {
                (Some(one), None) => return Some((one, true)),
                (Some(_), Some(_)) => return None,
                _ => {}
            }
        }
        let target = self.target(url)?;
        let to = self.list.iter().position(|s| std::ptr::eq(s, target.service))?;
        // Another project's service is only reached over a network they share.
        let apart = project.is_some_and(|p| self.list[to].source == "compose" && config::dir(&self.list[to].at.file) != p);
        Some((to, target.by_name && !apart))
    }

    /// Who runs a server of this product with the file `f`: the compose services
    /// that mount it into the server's folder, else the service around it whose
    /// Dockerfile builds on the server, else the one compose service of the
    /// project that runs the server's image and does not say which file it reads.
    fn running(&self, product: Product, f: &ConfigFile, bases: &BTreeMap<&str, Vec<&str>>) -> Runners {
        let holds = |folder: &str| folder.is_empty() || f.rel == folder || f.rel.strip_prefix(folder).is_some_and(|r| r.starts_with('/'));
        let some = |f: &dyn Fn(&Service) -> bool| -> Vec<usize> { (0..self.list.len()).filter(|&i| f(&self.list[i])).collect() };
        // Any stage: a frontend is built with Node, then served by nginx.
        let built = |s: &Service| s.dockerfiles.iter().filter_map(|d| bases.get(d.as_str())).flatten().any(|image| product.image(image));
        let is = |s: &Service| s.image.as_deref().is_some_and(|i| product.image(i)) || built(s);

        let mounted = some(&|s| s.mounts.iter().any(|(from, to)| !from.is_empty() && holds(from) && product.keeps(to)));
        // A helper (`certbot`) may mount the server's folder beside the server itself.
        let servers: Vec<usize> = mounted.iter().copied().filter(|&i| is(&self.list[i])).collect();
        match (servers.is_empty(), mounted.len()) {
            (false, _) => return Runners::Known(servers, true),
            (true, 1) => return Runners::Known(mounted, false),
            (true, 0) => {}
            _ => return Runners::Unclear,
        }

        let mut around = some(&|s| s.owns(&f.rel).is_some() && built(s));
        let depth = around.iter().filter_map(|&i| self.list[i].owns(&f.rel)).max();
        around.retain(|&i| self.list[i].owns(&f.rel) == depth);
        if around.len() > 1 {
            // Several built from one folder: the one whose Dockerfile is beside the file.
            around.retain(|&i| self.list[i].dockerfiles.iter().any(|d| config::dir(d) == config::dir(&f.rel)));
        }
        match around.as_slice() {
            [] if depth.is_some() => return Runners::Unclear,
            [] => {}
            [_] => return Runners::Known(around, true),
            _ => return Runners::Unclear,
        }

        let images = some(&|s| {
            s.image.as_deref().is_some_and(|i| product.image(i))
                && holds(config::dir(&s.at.file))
                && !s.mounts.iter().any(|(_, to)| product.keeps(to) && !to.contains("html"))
        });
        if images.len() == 1 { Runners::Known(images, false) } else { Runners::Outside }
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
                let sure = rules.iter().all(|r| r.sure);
                let via = rules[0].via;
                let reason = match (via, sure) {
                    ("ingress", true) => "a rule for requests from outside the cluster sends them to the service",
                    ("ingress", false) => {
                        "a rule for requests from outside the cluster sends them to its name, but no manifest that deploys the service was found, or not the gateway"
                    }
                    (_, true) => "the proxy's configuration forwards to the service's host",
                    _ => "a proxy configuration forwards to it, but which service runs it, or which one the address is, is not certain",
                };
                let config = |r: &&Forward| json!({"variable": r.path, "value": r.url, "file": r.at.file, "line": r.at.line});
                Edge {
                    id: format!("requests:{from}->{to}"),
                    kind: EdgeKind::Requests,
                    locations: rules.iter().map(|r| r.at.clone()).collect(),
                    attrs: BTreeMap::from([
                        ("via".into(), json!(via)),
                        ("service".into(), json!(to)),
                        ("config".into(), json!(rules.iter().map(config).collect::<Vec<_>>())),
                    ]),
                    provenance: Provenance {
                        source: Source::Config,
                        rule: Some(format!("services/{via}")),
                        confidence: if sure { Confidence::High } else { Confidence::Medium },
                        reason: Some(reason.into()),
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
        assert_eq!(forwards(&[("compose.yml", one), ("ops/site.conf", conf)]), ["edge -> api / http://api 1 medium"]);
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

    #[test]
    fn values_that_name_each_other_end() {
        let conf = |set: &str| format!("server {{ {set} location / {{ proxy_pass http://$a; }} }}");
        let many = |n: &str| format!("\"{}\"", format!("${n}").repeat(300));
        let circle = conf(&format!("set $a {};", many("a")));
        let chain = conf(&format!("set $a {}; set $b {}; set $c {}; set $d \"\";", many("b"), many("c"), many("d")));
        for text in [circle, chain] {
            assert!(forwards(&[("compose.yml", COMPOSE), ("deploy/nginx/site.conf", &text)]).is_empty());
        }
    }

    #[test]
    fn variables_hold_in_the_block_that_sets_them() {
        let conf = r#"
map $host $up { default api:8000; }
server { set $up auth; location /a { proxy_pass http://$up; } location /c { set $up api; proxy_pass http://$up; } }
server { set $path ""; location /b { proxy_pass http://$up; } location /d { proxy_pass http://$API_HOST:8000$path; } }
upstream old { server auth down; }
server { location /e { proxy_pass http://old; } }
"#;
        let want = ["web -> api /c http://api 3 high", "web -> api /d http://api:8000 4 high", "web -> auth /a http://auth 3 high"];
        assert_eq!(forwards(&[("compose.yml", COMPOSE), ("deploy/nginx/site.conf", conf)]), want);
    }

    #[test]
    fn a_name_is_one_of_the_proxys_own_compose_project() {
        let a = "services:\n  api: { build: ./api }\n  only: { build: ./only }\n";
        let b = "services:\n  web: { image: nginx, volumes: ['./n.conf:/etc/nginx/nginx.conf'] }\n  api: { build: ./api }\n";
        let conf = "location / { proxy_pass http://api:80; }\nlocation /o { proxy_pass http://only; }";
        let got = forwards(&[("a/compose.yml", a), ("b/compose.yml", b), ("b/n.conf", &format!("server {{ {conf} }}"))]);
        assert_eq!(got, ["web -> only /o http://only 2 medium", "web -> b/api / http://api:80 1 high"]);
    }

    #[test]
    fn a_shared_build_folder_leaves_each_service_its_dockerfile() {
        let service = |name: &str, file: &str| format!("  {name}: {{ build: {{ context: ., dockerfile: {file} }} }}\n");
        let (nginx, api) = (service("nginx", "nginx/Dockerfile"), service("api", "Dockerfile"));
        let web = "  web: { build: ./web }\n";
        for order in [[&nginx, &api], [&api, &nginx]] {
            let compose = format!("services:\n{}{}{web}", order[0], order[1]);
            let files = [
                ("compose.yml", compose.as_str()),
                ("Dockerfile", "FROM python"),
                ("nginx/Dockerfile", "FROM nginx:1"),
                ("nginx/site.conf", "location / { proxy_pass http://web; }"),
            ];
            assert_eq!(forwards(&files), ["nginx -> web / http://web 1 high"]);
        }
    }

    #[test]
    fn helpers_and_servers_with_files_of_their_own_are_not_the_proxy() {
        let conf = "location / { proxy_pass http://api; }";
        let compose = |more: &str| format!("services:\n  api: {{ build: ./api }}\n{more}");
        let run = |more: &str| forwards(&[("compose.yml", &compose(more)), ("ops/site.conf", conf)]);
        let mount = "volumes: ['./ops:/etc/nginx/conf.d']";
        assert_eq!(run("  metrics: { image: nginx/nginx-prometheus-exporter }\n"), ["nginx -> api / http://api 1 medium"]);
        assert_eq!(
            run(&format!("  certbot: {{ image: certbot/certbot, {mount} }}\n  web: {{ image: nginx, {mount} }}\n")),
            ["web -> api / http://api 1 high"]
        );
        let own = "  static: { image: nginx, volumes: ['./static.conf:/etc/nginx/nginx.conf'] }\n";
        assert_eq!(run(own), ["nginx -> api / http://api 1 medium"]);
        // `${PWD}` is the project's folder; with the host's network `localhost` is the host.
        assert_eq!(run("  web: { image: acme/edge, volumes: ['${PWD}/ops:/etc/nginx/conf.d'] }\n"), ["web -> api / http://api 1 medium"]);
        let host =
            "  web: { image: nginx, network_mode: host, volumes: ['./n.conf:/etc/nginx/nginx.conf'] }\n  shop: { build: ./shop, ports: ['81:80'] }\n";
        let got = forwards(&[("compose.yml", &compose(host)), ("n.conf", "location / { proxy_pass http://localhost:81; }")]);
        assert_eq!(got, ["web -> shop / http://localhost:81 1 medium"]);
    }

    #[test]
    fn files_no_service_runs_share_upstreams_only_in_one_folder() {
        let compose = ("compose.yml", "services:\n  api: { build: ./api }\n");
        let (pass, upstream) = ("location / { proxy_pass http://backend; }", "upstream backend { server api; }");
        assert!(forwards(&[compose, ("edge/a.conf", pass), ("old/b.conf", upstream), ("docs/c.conf", upstream)]).is_empty());
        assert_eq!(forwards(&[compose, ("edge/a.conf", pass), ("edge/b.conf", upstream)]), ["nginx -> api / http://api 1 medium"]);
    }

    #[test]
    fn an_apache_file_may_talk_about_upstreams() {
        let conf = "# forward to the upstream API, like proxy_pass\nProxyPass / http://api/\n";
        let compose = "services:\n  web: { image: 'php:8.3-apache', volumes: ['./w.conf:/etc/apache2/w.conf'] }\n  api: { build: ./api }\n";
        assert_eq!(forwards(&[("compose.yml", compose), ("w.conf", conf)]), ["web -> api / http://api/ 2 high"]);
    }

    #[test]
    fn what_an_if_sets_leaves_the_address_unknown() {
        let conf = |set: &str| format!("server {{ location / {{ set $up api; {set} proxy_pass http://$up; }} }}");
        let run = |set: &str| forwards(&[("compose.yml", COMPOSE), ("deploy/nginx/site.conf", &conf(set))]);
        assert!(run("if ($http_x_canary) { set $up auth; }").is_empty());
        assert_eq!(run("if ($http_x_canary) { set $other auth; }"), ["web -> api / http://api 1 high"]);
        // Nor does it replace what the server sets.
        let conf = "server { set $up api; location / { if ($arg_v) { set $up auth; } proxy_pass http://$up; } }";
        assert!(forwards(&[("compose.yml", COMPOSE), ("deploy/nginx/site.conf", conf)]).is_empty());
    }

    #[test]
    fn a_server_set_up_elsewhere_includes_its_usual_folders() {
        let compose = ("compose.yml", "services:\n  api: { build: ./api }\n  api-v2: { build: ./v2 }\n");
        let (pass, upstream) = ("location / { proxy_pass http://api; }", "upstream api { server api-v2:8000; }");
        let run = |a, b| forwards(&[compose, (a, pass), (b, upstream)]);
        let v2 = ["nginx -> api-v2 / http://api-v2:8000 1 medium"];
        assert_eq!(run("deploy/nginx/conf.d/site.conf", "deploy/nginx/nginx.conf"), v2);
        assert_eq!(run("deploy/nginx/sites/site.conf", "deploy/nginx/upstreams/api.conf"), v2);
        // Whether `api` is the upstream or the host is unknown.
        assert!(run("edge/site.conf", "old/api.conf").is_empty());
    }

    #[test]
    fn a_setting_may_hold_the_whole_address() {
        let compose = COMPOSE.replace("API_HOST: api", "API_URL: 'http://api:8000'");
        let conf = "location / { proxy_pass ${API_URL}; }\nlocation /x { proxy_pass $OTHER; }";
        assert_eq!(forwards(&[("compose.yml", &compose), ("deploy/nginx/site.conf", conf)]), ["web -> api / http://api:8000 1 high"]);
    }
}
