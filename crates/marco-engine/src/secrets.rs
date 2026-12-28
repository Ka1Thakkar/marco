//! Secrets written in a URL: `http://user:secret@host`, `?token=secret`, and tokens
//! known by their form (`ghp_..`). Code that has one is shown in the graph (endpoint
//! names, snippets, reasons), so the finished graph is cleaned of them. Placeholders
//! for a secret stay, as they say where it comes from. Snippets are cleaned of the
//! other secrets in code when they are made, see [`code`].

pub(crate) mod code;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use marco_graph::{Graph, Location, Node, NodeKind};
use serde_json::Value;

use crate::services::Setting;

/// Does the name of a variable or parameter say that its value is a secret, however
/// it is written: `API_KEY`, `api.key`, `apiKey`? Text before the name does not matter.
pub(crate) fn names_secret(name: &str) -> bool {
    const SECRET: [&str; 10] = ["password", "passwd", "pwd", "pass", "secret", "token", "apikey", "accesskey", "secretkey", "privatekey"];
    // Where a list goes on, and words that only end in one.
    const OTHER: [&str; 7] = ["pagetoken", "nexttoken", "cursortoken", "continuationtoken", "synctoken", "bypass", "compass"];
    let end: Vec<char> = name.chars().rev().filter(|c| !matches!(c, '.' | '-' | '_')).take(17).map(|c| c.to_ascii_lowercase()).collect();
    let ends = |w: &&str| w.len() <= end.len() && w.chars().rev().eq(end[..w.len()].iter().copied());
    SECRET.iter().any(ends) && !OTHER.iter().any(ends)
}

/// A value of the variable `name` as it may be shown.
pub(crate) fn shown(name: &str, value: &str) -> String {
    if names_secret(name) && !filled_in(value) { "***".into() } else { crate::services::redact(value) }
}

/// What a URL shows for the variable `name` in it, whose value comes from these settings.
pub(crate) fn filled(name: &str, value: &str, used: &[(String, Setting)]) -> String {
    let secret = |name: &str, value: &str| names_secret(name) && !filled_in(value);
    if secret(name, value) || used.first().is_some_and(|(k, _)| secret(k, value)) {
        return "***".into();
    }
    // A property may be made of others.
    let inner = used.iter().skip(1).filter(|(k, s)| !s.value.is_empty() && secret(k, &s.value));
    inner.fold(value.to_string(), |v, (_, s)| v.replace(&s.value, "***"))
}

/// Is a value only filled in when the code runs (`{PASS}`, `${pass}`, `%s`), with
/// no default that is written there?
fn filled_in(value: &str) -> bool {
    let (mut depth, mut start) = (0, 0);
    let mut rest = String::new();
    for (i, c) in value.char_indices() {
        match c {
            '{' => {
                depth += 1;
                if depth == 1 {
                    start = i + 1;
                }
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 && !names_only(&value[start..i]) {
                    return false;
                }
            }
            _ if depth == 0 && c != '$' => rest.push(c),
            _ => {}
        }
    }
    depth == 0 && matches!(rest.as_str(), "" | "%s" | "%v" | "***")
}

/// Does what is in a placeholder only name a value? `X:x`, `env.X || "x"` and
/// `getenv("X", "x")` also give one.
fn names_only(inside: &str) -> bool {
    let inside = inside.strip_prefix("env:").unwrap_or(inside);
    // Kotlin's and Java's `A::b` is a name.
    let gives = inside.replace("::", "").contains([':', '=', '|', '{']) || ["??", "?:", " or ", " if ", " ? "].iter().any(|w| inside.contains(w));
    let texts = inside.matches(['"', '\'', '`']).count();
    // The name of a variable is a text too: `env["X"]`.
    !gives && (texts == 0 || (texts == 2 && inside.to_ascii_lowercase().contains("env")))
}

/// Where the secret of an address that starts at `from`, after its scheme, is.
fn userinfo(text: &str, from: usize, web: bool) -> Option<Range<usize>> {
    let (mut depth, mut colon, mut at, mut path) = (0, None, None, false);
    for (i, c) in text[from..].char_indices().map(|(i, c)| (from + i, c)) {
        match c {
            '\n' => break,
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '"' | '\'' | '`' | '\\' | '}' => break,
            _ if c.is_whitespace() => break,
            '/' | '?' | '#' if !path => {
                // `host:80/`, or a password with a slash in it.
                let port = |p: &str| p.chars().all(|c| c.is_ascii_digit()) || filled_in(p);
                if at.is_some() || colon.is_none_or(|c: usize| port(&text[c..i])) {
                    break;
                }
                path = true;
            }
            ':' if colon.is_none() => colon = Some(i + 1),
            // A path may have another one.
            '@' if path => {
                at = Some(i);
                break;
            }
            '@' => at = Some(i),
            _ => {}
        }
        // Nothing this long is an address.
        if i - from > 4096 {
            break;
        }
    }
    let at = at?;
    match colon.filter(|c| *c <= at) {
        Some(colon) => Some(colon..at),
        // A lone name on the web is a token, but for the user of a repository.
        None => (web && &text[from..at] != "git").then_some(from..at),
    }
}

/// Tokens and keys known by how they are written.
fn known(text: &str, found: &mut Vec<Range<usize>>) {
    const STARTS: [&str; 21] = [
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "whsec_",
        "sk-",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "xoxa-",
        "xapp-",
        "npm_",
        "hf_",
        "AIza",
        "AKIA",
        "ASIA",
    ];
    // Shorter than any of them.
    if text.len() < 20 {
        return;
    }
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let after = |i: usize| text[..i].ends_with(|c| part(c) || c == '.');
    for start in STARTS {
        for (i, _) in text.match_indices(start).filter(|(i, _)| !after(*i)) {
            let rest = &text[i + start.len()..];
            let rest = &rest[..rest.find(|c| !part(c)).unwrap_or(rest.len())];
            let aws = matches!(start, "AKIA" | "ASIA");
            let fits = if aws { rest.len() == 16 && !rest.contains(|c: char| c.is_ascii_lowercase()) } else { rest.len() >= 16 };
            if fits && (aws || rest.contains(|c: char| c.is_ascii_digit())) {
                found.push(i..i + start.len() + rest.len());
            }
        }
    }
    // A JWT, `header.payload.signature`.
    for (i, _) in text.match_indices("eyJ").filter(|(i, _)| !after(*i)) {
        let rest = &text[i..];
        let rest = &rest[..rest.find(|c| !part(c) && c != '.').unwrap_or(rest.len())];
        if rest.len() >= 30 && rest.matches('.').count() == 2 {
            found.push(i..i + rest.len());
        }
    }
    let mut done = 0;
    for (i, sign) in text.match_indices("PRIVATE KEY-----") {
        // In the body of the one before.
        if i < done {
            continue;
        }
        let Some(begin) = text[done..i].rfind("-----BEGIN ").map(|b| done + b).filter(|b| i - b < 40) else { continue };
        let body = i + sign.len();
        // `x.startsWith("-----BEGIN PRIVATE KEY-----")` has no key.
        let key: String = text[body..].chars().take(64).collect::<String>().replace("\\r", " ").replace("\\n", " ");
        let key = key.trim_start_matches(|c: char| c.is_whitespace() || "\"'`+,\\".contains(c));
        let base64 = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/');
        let starts = key.chars().take_while(|c| base64(*c)).count() >= 16;
        // A line of a key may come after headers or signs of the code. No name is that long.
        let until = text[body..].find("-----").map_or(text.len(), |e| body + e);
        if !starts && !text[body..until].split(|c| !base64(c)).any(|w| w.len() >= 40) {
            continue;
        }
        done = text[body..].find("-----END ").map_or(text.len(), |e| body + e);
        found.push(begin..done);
        if done == text.len() {
            break;
        }
    }
}

/// `text` with these parts hidden.
fn mask(text: &str, mut found: Vec<Range<usize>>) -> Cow<'_, str> {
    if found.is_empty() {
        return Cow::Borrowed(text);
    }
    found.sort_by_key(|r| r.start);
    let (mut out, mut last) = (String::new(), 0);
    for r in found {
        if r.start >= last {
            out.push_str(&text[last..r.start]);
            out.push_str("***");
        }
        last = last.max(r.end);
    }
    out.push_str(&text[last..]);
    Cow::Owned(out)
}

/// Hide the secrets of the URLs in a text, and known tokens.
pub(crate) fn hide_in(text: &str) -> Cow<'_, str> {
    let mut found: Vec<Range<usize>> = Vec::new();
    known(text, &mut found);
    if !text.contains("://") && !text.contains(['?', '&']) && !text.contains("{env:") {
        return mask(text, found);
    }
    for (i, _) in text.match_indices("://") {
        let scheme = text[..i].rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
        let web = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        found.extend(userinfo(text, i + 3, web));
    }
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    // `jdbc:sqlserver://db;password=x`, but no code after a semicolon.
    let in_url = |i: usize| {
        let word = text[..i].char_indices().rev().take(2048).take_while(|(_, c)| !c.is_whitespace() && !matches!(c, '"' | '\'' | '`'));
        word.last().is_some_and(|(start, _)| text[start..i].contains("://"))
    };
    // The default in code of a variable: `{env:TOKEN=x}`, and `?token=x`.
    let defaults: Vec<(usize, &str)> = text.match_indices("{env:").collect();
    let parameters: Vec<(usize, &str)> = text.match_indices(['?', '&', ';']).collect();
    for signs in [defaults, parameters] {
        // A value is read once, whatever is in it.
        let mut done = 0;
        for (i, sign) in signs {
            let start = i + sign.len();
            let rest = &text[start..];
            let end = rest.find(|c| !name(c)).unwrap_or(rest.len());
            let sets = rest[end..].starts_with('=') && !rest[end..].starts_with("==");
            if i < done || !sets || !names_secret(&rest[..end]) || (sign == ";" && !in_url(i)) {
                continue;
            }
            let value = start + end + 1;
            let mut depth = 0;
            let stop = text[value..].find(|c: char| {
                match c {
                    '{' => depth += 1,
                    '}' if depth > 0 => {
                        depth -= 1;
                        return false;
                    }
                    _ => {}
                }
                depth == 0 && (c.is_whitespace() || matches!(c, '&' | ';' | '#' | '"' | '\'' | '`' | '\\' | '}' | '|'))
            });
            done = stop.map_or(text.len(), |s| value + s);
            found.push(value..done);
        }
    }
    found.retain(|r| !r.is_empty() && !filled_in(&text[r.clone()]));
    mask(text, found)
}

fn clean(text: &mut String) {
    if let Cow::Owned(hidden) = hide_in(text) {
        *text = hidden;
    }
}

fn clean_value(value: &mut Value) {
    match value {
        Value::String(s) => clean(s),
        Value::Array(items) => items.iter_mut().for_each(clean_value),
        Value::Object(map) => map.values_mut().for_each(clean_value),
        _ => {}
    }
}

/// Hide the secrets in URLs everywhere the graph shows code or a URL.
pub(crate) fn hide(graph: &mut Graph) {
    for n in &mut graph.nodes {
        clean(&mut n.id);
        clean(&mut n.name);
        n.attrs.values_mut().for_each(clean_value);
        n.provenance.reason.iter_mut().for_each(clean);
    }
    for e in &mut graph.edges {
        [&mut e.id, &mut e.from, &mut e.to].into_iter().for_each(clean);
        e.attrs.values_mut().for_each(clean_value);
        e.provenance.reason.iter_mut().for_each(clean);
    }
    for m in &mut graph.state_machines {
        // A state is a text of the code, and transitions name it.
        m.states.iter_mut().for_each(|s| clean(&mut s.value));
        let mut seen = HashSet::new();
        m.states.retain(|s| seen.insert(s.value.clone()));
        for t in &mut m.transitions {
            [&mut t.id, &mut t.trigger, &mut t.function, &mut t.code].into_iter().for_each(clean);
            t.from.iter_mut().chain(&mut t.to).chain(&mut t.event).chain(&mut t.provenance.reason).for_each(clean);
            for g in &mut t.guards {
                clean(&mut g.text);
                g.caller.iter_mut().for_each(clean);
            }
        }
        for s in &mut m.shapes {
            clean_value(&mut s.schema);
            s.examples = std::mem::take(&mut s.examples)
                .into_iter()
                .map(|(state, mut example)| {
                    clean_value(&mut example);
                    (hide_in(&state).into_owned(), example)
                })
                .collect();
            for v in s.alternatives.iter_mut().flat_map(|a| &mut a.variants) {
                clean(&mut v.label);
                clean_value(&mut v.example);
            }
        }
    }
    // URLs that differ in the secret only are one endpoint now.
    let mut places: HashMap<String, Vec<Location>> = HashMap::new();
    let hidden = |n: &Node| n.kind == NodeKind::Endpoint && n.id.contains("***");
    graph.nodes.retain_mut(|n| match places.get_mut(&n.id).filter(|_| hidden(n)) {
        Some(more) => {
            more.append(&mut n.locations);
            false
        }
        None => {
            if hidden(n) {
                places.insert(n.id.clone(), Vec::new());
            }
            true
        }
    });
    for n in graph.nodes.iter_mut().filter(|n| hidden(n)) {
        n.locations.append(&mut places.remove(&n.id).unwrap_or_default());
    }
    // An edge may be called after them.
    let mut taken: HashMap<String, usize> = HashMap::new();
    for e in graph.edges.iter_mut().filter(|e| e.id.contains("***")) {
        let n = taken.entry(e.id.clone()).or_default();
        *n += 1;
        if *n > 1 {
            e.id = format!("{}#{n}", e.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_sources;

    #[test]
    fn secrets_in_urls_are_hidden_and_placeholders_stay() {
        for (text, want) in [
            ("fetch(\"http://u:pw@api:3000/pay\", { x: 1 })", "fetch(\"http://u:***@api:3000/pay\", { x: 1 })"),
            ("redis://:p@w@cache/0 and amqp://a:b@mq", "redis://:***@cache/0 and amqp://a:***@mq"),
            ("https://ghp_1@github.com/x", "https://***@github.com/x"),
            ("GET /z?a=1&api_key=k&b=2", "GET /z?a=1&api_key=***&b=2"),
            ("`${base}/x?token=abc`", "`${base}/x?token=***`"),
            ("http://u:é@h/?Password=ü", "http://u:***@h/?Password=***"),
            ("{env:API_TOKEN=abc}/x {env:URL=http://u:pw@h}/y", "{env:API_TOKEN=***}/x {env:URL=http://u:***@h}/y"),
            ("http://{env:USER}:{env:PASS=pw}@h", "http://{env:USER}:***@h"),
            // A default is written down.
            ("`http://u:${process.env.P || \"pw\"}@h`", "`http://u:***@h`"),
            ("`/x?token=${process.env.T ?? \"t\"}`", "`/x?token=***`"),
            ("f\"http://u:{os.getenv('P', 'pw')}@h\"", "f\"http://u:***@h\""),
            ("f\"http://u:{os.environ.get('P') or 'pw'}@h\"", "f\"http://u:***@h\""),
            ("\"http://u:${System.getenv(\"P\") ?: \"pw\"}@h\"", "\"http://u:***@h\""),
            ("http://u:${P:pw}@h", "http://u:***@h"),
            // Not a port.
            ("http://app:Ab3/pw@api:3000/pay?x=me@home", "http://app:***@api:3000/pay?x=me@home"),
            ("jdbc:sqlserver://db:1433;user=a;password=pw;x=1", "jdbc:sqlserver://db:1433;user=a;password=***;x=1"),
        ] {
            assert_eq!(hide_in(text), want);
            assert_eq!(hide_in(want), want);
        }
        for text in [
            "http://${user}:${opts.pass}@api/x?token=${token}",
            "http://{env:USER}:{env:PASS}@api/x",
            "\"http://%s:%s@h\"",
            "https://git@github.com/x ssh://git@h postgres://app@db/x",
            "http://a:8080/x?mail=me@home",
            "https://medium.com/@me:x",
            "a ? token==b : c",
            "http://a:80 me@home",
            "http://a:${port}/x@y http://a:80/x@y",
            "f\"http://u:{os.environ['P']}@h\" `http://u:${process.env[\"P\"]}@h`",
            "/x?page_token=abc&bypass=true&nextToken=b",
            "let a = b;token=c;",
            "?page=2&next=token",
            "://",
            "http://{a",
        ] {
            assert_eq!(hide_in(text), text);
        }
    }

    #[test]
    fn names_say_what_is_secret() {
        let all = ["DB_PASSWORD", "api.key", "apiKey", "api-key", "AWS_SECRET_ACCESS_KEY", "x password", "é.token"];
        assert!(all.iter().all(|n| names_secret(n)));
        assert!(!["TOKEN_URL", "key", "API_URL", "keyboard", "", "sort.key"].iter().any(|n| names_secret(n)));
        assert_eq!((shown("api.key", "abc"), shown("URL", "http://u:p@h")), ("***".to_string(), "http://u:***@h".to_string()));
        assert_eq!(shown("API_TOKEN", "${TOKEN}"), "${TOKEN}");
    }

    #[test]
    fn no_secret_of_a_url_reaches_the_graph() {
        let compose = "services:\n  web:\n    build: ./web\n    environment:\n      API_URL: http://user:LEAK1@api:3000\n      API_TOKEN: LEAK2\n      API_PASS: LEAK3\n  api:\n    build: ./api\n";
        let web = r#"
export async function a() { await fetch(`${process.env.API_URL}/pay`, { method: "POST" }); }
export async function b() { await fetch(`http://api:3000/pay?token=${process.env.API_TOKEN}`, { method: "POST" }); }
export async function c() { await fetch(`http://u:${process.env.API_PASS}@api:3000/gone`); }
export async function d() { await fetch("http://u:LEAK4@api:3000/pay", { method: "POST" }); }
export async function e() { await fetch("https://u:LEAK5@other.example.com/x"); }
export async function f() { await fetch("https://u:LEAK6@other.example.com/x"); }
export async function g() { await fetch("https://other.example.com/z?api_key=LEAK7"); }
"#;
        let api = "import express from \"express\";\nconst app = express();\napp.post(\"/pay\", (req, res) => { res.json({}); });\n";
        let g = index_sources(&[("docker-compose.yml", compose), ("web/a.ts", web), ("api/s.ts", api)], &[]).unwrap();
        let text = serde_json::to_string(&g).unwrap();
        assert!(!text.contains("LEAK"), "{text}");
        // The calls are still matched, and one URL is one endpoint.
        let calls = |to: &str| g.edges.iter().filter(|e| e.kind == marco_graph::EdgeKind::Requests && e.to == to).count();
        assert_eq!((calls("endpoint:http:POST /pay"), calls("endpoint:http:GET https://u:***@other.example.com/x")), (3, 2));
        let node: Vec<_> = g.nodes.iter().filter(|n| n.id == "endpoint:http:GET https://u:***@other.example.com/x").collect();
        assert_eq!((node.len(), node[0].locations.len()), (1, 2));
        let call = g.edges.iter().find(|e| e.attrs.contains_key("resolvedUrl")).unwrap();
        assert_eq!(call.attrs["resolvedUrl"], "http://api:3000/pay?token=***");
    }

    #[test]
    fn snippets_states_and_edges_are_clean() {
        let long = "x".repeat(140);
        let code = format!(
            "export async function a() {{ if (await ping(\"https://deploy:LEAK{long}@h.example.com/x\")) {{ await fetch(\"https://deploy:LEAK{long}@h.example.com/x\"); }} }}\n"
        );
        let state = "type Hook = \"https://u:LEAK@h.example.com/x\" | \"none\";\ninterface Job { status: Hook; name: string }\nexport function start(job: Job) { job.status = \"https://u:LEAK@h.example.com/x\"; }\nexport function stop(job: Job) { if (job.status === \"https://u:LEAK@h.example.com/x\") { job.status = \"none\"; } }\n";
        let g = index_sources(&[("a.ts", &code), ("b.ts", state)], &[]).unwrap();
        let text = serde_json::to_string(&g).unwrap();
        assert!(!text.contains("LEAK"), "{text}");
        let m = &g.state_machines[0];
        let states: Vec<&str> = m.states.iter().map(|s| s.value.as_str()).collect();
        assert!(states.contains(&"https://u:***@h.example.com/x"));
        assert!(m.transitions.iter().all(|t| t.to.iter().all(|s| states.contains(&s.as_str()))));

        // Two routes of a gateway keep an id each.
        let route =
            |n: u8| format!("        - id: r{n}\n          uri: http://u:LEAK{n}@api:3000\n          predicates:\n            - Path=/r{n}/**\n");
        let yml = format!("spring:\n  cloud:\n    gateway:\n      routes:\n{}{}", route(1), route(2));
        let g = index_sources(&[("gw/pom.xml", "<project/>"), ("gw/src/main/resources/application.yml", &yml)], &[]).unwrap();
        let ids: Vec<&str> = g.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len(), "{ids:?}");
        assert!(!serde_json::to_string(&g).unwrap().contains("LEAK"));
    }

    #[test]
    fn a_resolved_url_hides_only_the_secret() {
        let compose = "services:\n  web:\n    build: ./web\n    environment:\n      API_URL: http://api:3000\n      OTHER_TOKEN: api\n  api:\n    build: ./api\n";
        let web = "export async function a() { await fetch(`${process.env.API_URL}/bot/${process.env.OTHER_TOKEN}/api?token=${process.env.TK}`); }\n";
        let g = index_sources(&[("docker-compose.yml", compose), ("web/a.ts", web)], &[]).unwrap();
        let call = g.edges.iter().find(|e| e.attrs.contains_key("resolvedUrl")).unwrap();
        assert_eq!(call.attrs["resolvedUrl"], "http://api:3000/bot/***/api?token={TK}");
    }

    #[test]
    fn long_texts_take_no_longer_than_they_are() {
        for part in ["?token=a", "&token={", ";password=a", "http://a:b", "://{", "{env:TOKEN="] {
            let start = std::time::Instant::now();
            hide_in(&part.repeat(20_000));
            assert!(start.elapsed().as_secs() < 5, "{part} {:?}", start.elapsed());
        }
    }
}
