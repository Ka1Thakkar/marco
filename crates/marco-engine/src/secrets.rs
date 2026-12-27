//! Secrets written in a URL: `http://user:secret@host`, `?token=secret`. Code
//! that has one is shown in the graph (endpoint names, snippets, reasons), so the
//! finished graph is cleaned of them. Placeholders for a secret stay, as they
//! say where it comes from.

use std::borrow::Cow;
use std::ops::Range;

use marco_graph::{Graph, NodeKind};
use serde_json::Value;

/// Does the name of a variable or parameter say that its value is a secret, however
/// it is written: `API_KEY`, `api.key`, `apiKey`? Text before the name does not matter.
pub(crate) fn names_secret(name: &str) -> bool {
    const SECRET: [&str; 10] = ["password", "passwd", "pwd", "pass", "secret", "token", "apikey", "accesskey", "secretkey", "privatekey"];
    let end: Vec<char> = name.chars().rev().filter(|c| !matches!(c, '.' | '-' | '_')).take(10).map(|c| c.to_ascii_lowercase()).collect();
    SECRET.iter().any(|w| w.len() <= end.len() && w.chars().rev().eq(end[..w.len()].iter().copied()))
}

/// A value of the variable `name` as it may be shown.
pub(crate) fn shown(name: &str, value: &str) -> String {
    if names_secret(name) && !filled_in(value) { "***".into() } else { crate::services::redact(value) }
}

/// Is a value only filled in when the code runs: `{PASS}`, `${pass}`, `%s`?
fn filled_in(value: &str) -> bool {
    let mut depth = 0;
    let mut rest = String::new();
    for c in value.chars() {
        match c {
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            // `{env:PASS=secret}` has a default.
            '=' if depth > 0 => return false,
            _ if depth == 0 && c != '$' => rest.push(c),
            _ => {}
        }
    }
    depth == 0 && matches!(rest.as_str(), "" | "%s" | "%v" | "***")
}

/// Where the secret of an address that starts at `from`, after its scheme, is.
fn userinfo(text: &str, from: usize, web: bool) -> Option<Range<usize>> {
    let (mut depth, mut colon, mut at) = (0, None, None);
    for (i, c) in text[from..].char_indices().map(|(i, c)| (from + i, c)) {
        match c {
            '\n' => break,
            '{' => depth += 1,
            '}' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            '/' | '?' | '#' | '"' | '\'' | '`' | '\\' | '}' => break,
            _ if c.is_whitespace() => break,
            ':' if colon.is_none() => colon = Some(i + 1),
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

/// Hide the secrets of the URLs in a text.
pub(crate) fn hide_in(text: &str) -> Cow<'_, str> {
    let mut found: Vec<Range<usize>> = Vec::new();
    for (i, _) in text.match_indices("://") {
        let scheme = text[..i].rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or_default();
        let web = scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https");
        found.extend(userinfo(text, i + 3, web));
    }
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    // `?token=x`, and the default in code of a variable: `{env:TOKEN=x}`.
    for (i, sign) in text.match_indices(['?', '&']).chain(text.match_indices("{env:")) {
        let start = i + sign.len();
        let rest = &text[start..];
        let end = rest.find(|c| !name(c)).unwrap_or(rest.len());
        if !rest[end..].starts_with('=') || rest[end..].starts_with("==") || !names_secret(&rest[..end]) {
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
            depth == 0 && (c.is_whitespace() || matches!(c, '&' | '#' | '"' | '\'' | '`' | '\\' | '}' | '|'))
        });
        found.push(value..stop.map_or(text.len(), |s| value + s));
    }
    found.retain(|r| !r.is_empty() && !filled_in(&text[r.clone()]));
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
    for t in graph.state_machines.iter_mut().flat_map(|m| &mut m.transitions) {
        [&mut t.id, &mut t.trigger, &mut t.function, &mut t.code].into_iter().for_each(clean);
        t.event.iter_mut().for_each(clean);
        t.provenance.reason.iter_mut().for_each(clean);
        for g in &mut t.guards {
            clean(&mut g.text);
            g.caller.iter_mut().for_each(clean);
        }
    }
    // URLs that differ in the secret only are one endpoint now.
    let mut first = std::collections::HashMap::new();
    let mut again = Vec::new();
    for (i, n) in graph.nodes.iter().enumerate().filter(|(_, n)| n.kind == NodeKind::Endpoint && n.id.contains("***")) {
        if let Some(&one) = first.get(&n.id) {
            again.push((one, i));
        } else {
            first.insert(n.id.clone(), i);
        }
    }
    for (one, i) in again.into_iter().rev() {
        let gone = graph.nodes.remove(i);
        let kept: &mut marco_graph::Node = &mut graph.nodes[one];
        kept.locations.extend(gone.locations);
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
}
