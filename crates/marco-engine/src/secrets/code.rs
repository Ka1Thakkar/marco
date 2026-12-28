//! Secrets written in code: `password: "x"`, `setToken("x")`, `getenv("API_KEY", "x")`.
//! A snippet is a piece of any of the languages, often not a whole statement, so
//! it is only read as texts, names and operators. In doubt a text next to the name
//! of a secret is hidden, but not one a secret is read with: `token = read("/token")`.

use std::borrow::Cow;
use std::ops::Range;

use super::{filled_in, hide_in, mask, names_secret};

/// How deep texts are read inside of texts.
const DEPTH: usize = 4;

/// Hide the secrets in a piece of code, those of its URLs too.
pub(crate) fn hide_in_code(code: &str) -> String {
    let code = hide_in(code);
    let mut found = Vec::new();
    scan(&code, 0, 0, false, &mut found);
    match mask(&code, found) {
        Cow::Owned(hidden) => hidden,
        Cow::Borrowed(_) => code.into_owned(),
    }
}

/// A name without its separators, in lower case.
fn plain(name: &str) -> String {
    name.chars().filter(|c| !matches!(c, '_' | '-' | '.')).map(|c| c.to_ascii_lowercase()).collect()
}

fn secret(name: &str) -> bool {
    const ALSO: [&str; 5] = ["authorization", "passphrase", "signingkey", "encryptionkey", "authkey"];
    names_secret(name) || ALSO.iter().any(|w| plain(name).ends_with(w))
}

/// Is a text the key of a secret? A sentence that ends in "password" is not.
fn key(text: &str) -> bool {
    !text.contains(char::is_whitespace) && secret(text)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$') || b >= 0x80
}

#[derive(Clone, Copy, PartialEq)]
enum Prev {
    Start,
    Name,
    Text,
    Close,
    Operator,
}

/// What is known between two brackets.
#[derive(Default)]
struct Frame<'a> {
    open: &'a str,
    /// Is the value read now for a secret?
    assigned: bool,
    /// In a comparison: is it one with a secret?
    compared: Option<bool>,
    /// `typeof x` is no secret, whatever `x` is.
    type_of: bool,
    /// A `:` gave the value, so a type may follow: `password: String = "x"`.
    typed: bool,
    ternaries: usize,
    /// The name or text read last, and what it is a member of.
    last: &'a str,
    of: &'a str,
    /// Every argument is a secret.
    all: bool,
    /// Only a text that stands alone is: `apiKey={"x"}`.
    lone: bool,
    /// Names and values take turns: `set("password", "x")`.
    keyed: bool,
    /// The call reads a setting, for a secret or not: `getenv("X", "default")`.
    reads: bool,
    wanted: bool,
    /// The call compares its arguments.
    compares: bool,
    /// `x["name"]`
    index: bool,
    first: Option<&'a str>,
    /// What the closed bracket stands for.
    result: &'a str,
    /// The text read last, and one that is compared with what follows.
    text: Range<usize>,
    other: Option<Range<usize>>,
}

impl<'a> Frame<'a> {
    fn value(&mut self, assigned: bool) {
        (self.assigned, self.compared, self.typed) = (assigned, None, false);
    }

    fn hides(&self) -> bool {
        self.compared.unwrap_or(self.assigned)
    }

    /// `last` is a value that may be missing, and another follows.
    fn or_else(&mut self, prev: Prev) {
        self.value(self.assigned || (prev != Prev::Text && secret(self.last)));
    }

    /// The arguments of the setting's call, or their default, after its name.
    fn setting(&self) -> bool {
        self.reads && (self.wanted || self.first.is_some_and(key))
    }

    /// The call of `last`; `on_text` when it is a method of a text.
    fn call(&self, on_text: bool) -> Frame<'a> {
        // What makes the same value of another type.
        const SAME: [&str; 23] = [
            "some",
            "ok",
            "from",
            "new",
            "of",
            "string",
            "str",
            "ptr",
            "pointer",
            "secretstring",
            "secretstr",
            "just",
            "bytes",
            "encode",
            "b64encode",
            "btoa",
            "valueof",
            "ofnullable",
            "value",
            "literal",
            "sensitive",
            "buffer",
            "fromstr",
        ];
        const UNCHANGED: [&str; 13] =
            ["tostring", "trim", "strip", "lower", "upper", "tolowercase", "touppercase", "asstr", "asderef", "unwrap", "clone", "ok", "get"];
        const ALONE: [&str; 10] = ["password", "passwd", "pwd", "pass", "secret", "token", "apikey", "accesskey", "secretkey", "authorization"];
        const TAKES: [&str; 11] = ["set", "with", "use", "add", "hash", "check", "verify", "compare", "encode", "encrypt", "validate"];
        const KEYED: [&str; 17] = [
            "set",
            "header",
            "env",
            "default",
            "put",
            "append",
            "add",
            "config",
            "property",
            "param",
            "with",
            "field",
            "entry",
            "pair",
            "attribute",
            "insert",
            "get",
        ];
        const READS: [&str; 5] = ["env", "config", "propert", "setting", "viper"];
        const EQUAL: [&str; 3] = ["equal", "compare", "strcmp"];
        const DEFAULT: [&str; 5] = ["unwrapor", "orelse", "ordefault", "ifempty", "ifblank"];

        let (name, of) = (plain(self.last), plain(self.of));
        let any = |words: &[&str]| words.iter().any(|w| name.contains(w));
        let compares = any(&EQUAL) || name == "eq";
        let takes = secret(self.last) && (ALONE.contains(&name.as_str()) || TAKES.iter().any(|w| name.starts_with(w)));
        let all = takes || (secret(self.of) && (compares || any(&DEFAULT)));
        Frame {
            open: "(",
            all,
            assigned: all || (self.hides() && (SAME.contains(&name.as_str()) || any(&DEFAULT))),
            keyed: name == "of" || any(&KEYED),
            reads: READS.iter().any(|w| name.contains(w) || of.contains(w)),
            wanted: self.hides(),
            compares,
            other: (on_text && compares).then(|| self.text.clone()),
            result: if UNCHANGED.contains(&name.as_str()) && !self.of.is_empty() { self.of } else { self.last },
            ..Frame::default()
        }
    }
}

/// Find the secrets in `text`, which starts at `at` of the whole, and may be `given`
/// to a secret itself.
fn scan(text: &str, at: usize, depth: usize, given: bool, found: &mut Vec<Range<usize>>) {
    const OPERATORS: [&str; 20] =
        ["===", "!==", "||=", "??=", "==", "!=", "<>", "<=", ">=", "=>", "->", "&&", "||", "??", "?:", "?.", "!!", "::", ":=", "+="];
    let b = text.as_bytes();
    let mut frames = vec![Frame { assigned: given, ..Frame::default() }];
    let (mut i, mut prev) = (0, Prev::Start);
    // After a `.`, and whether a text is before it.
    let (mut member, mut on_text) = (false, false);
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let f = frames.last_mut().expect("a frame");

        // In a text, the quotes of another may be escaped.
        let escaped = depth > 0 && c == b'\\' && matches!(b.get(i + 1), Some(b'"' | b'\''));
        // Rust's lifetimes have no end.
        let lifetime = c == b'\'' && i > 0 && matches!(b[i - 1], b'&' | b'<');
        if escaped || (matches!(c, b'"' | b'`' | b'\'') && !lifetime) {
            let triple = text[i..].starts_with("\"\"\"") || text[i..].starts_with("'''");
            let start = i + if escaped {
                2
            } else if triple {
                3
            } else {
                1
            };
            let end = closing(text, start, &text[i..start]);
            let content = &text[start..end];
            i = (end + start - i).min(b.len());
            f.text = start..end;
            f.first.get_or_insert(content);
            f.last = content;
            (prev, member, on_text) = (Prev::Text, false, true);
            if f.index {
                continue;
            }
            let hides = if f.lone { text[i..].trim_start().starts_with('}') } else { f.hides() };
            if hides {
                give(content, at + start, depth, found);
            } else if depth < DEPTH {
                in_text(content, at + start, found);
                scan(content, at + start, depth + 1, false, found);
            }
            continue;
        }

        if is_word(c) {
            let end = b[i..].iter().position(|c| !is_word(*c)).map_or(b.len(), |n| i + n);
            let name = &text[i..end];
            i = end;
            if let Some(b'"' | b'\'') = b.get(end) {
                // The letters before a text: `f"x"`, `rb'x'`.
                if name.len() < 3 && name.chars().all(|c| "frbucnFRBUCN$".contains(c)) {
                    continue;
                }
                // `don't`
                let rest = &b[end + 1..];
                let letters = rest.iter().take_while(|c| is_word(**c)).count();
                if b[end] == b'\'' && (1..3).contains(&letters) && rest.get(letters) != Some(&b'\'') {
                    i = end + 1 + letters;
                    continue;
                }
            }
            if !member {
                let operator = match name {
                    "or" | "OR" | "else" => {
                        f.or_else(prev);
                        true
                    }
                    "and" | "AND" | "if" => {
                        f.compared = None;
                        true
                    }
                    // Kotlin's pairs.
                    "to" if prev == Prev::Text => {
                        f.value(key(f.last));
                        true
                    }
                    "is" if matches!(prev, Prev::Name | Prev::Close) => {
                        f.compared = Some(secret(f.last));
                        true
                    }
                    _ => false,
                };
                if operator {
                    prev = Prev::Operator;
                    continue;
                }
                // The next statement.
                if matches!(prev, Prev::Text | Prev::Close) || matches!(name, "return" | "const" | "let" | "var" | "val" | "where" | "WHERE") {
                    f.value(false);
                }
                f.type_of = name == "typeof" || (f.type_of && prev == Prev::Name);
                on_text = false;
            }
            // Go's `password string = "x"`.
            if member || name != "string" || prev != Prev::Name {
                f.of = if member { f.last } else { "" };
                f.last = name;
            }
            (prev, member) = (Prev::Name, false);
            continue;
        }

        let sign = OPERATORS.into_iter().find(|o| b[i..].starts_with(o.as_bytes())).unwrap_or(&text[i..i + 1]);
        i += sign.len();
        if matches!(sign, "." | "?." | "::") {
            member = true;
            continue;
        }
        if sign == "!!" && matches!(prev, Prev::Name | Prev::Close) {
            continue;
        }
        // `"x" == password`
        if matches!(prev, Prev::Name | Prev::Close)
            && let Some(r) = f.other.take().filter(|_| secret(f.last))
        {
            give(&text[r.clone()], at + r.start, depth, found);
        }
        let was = prev;
        (prev, member) = (Prev::Operator, false);
        match sign {
            "(" | "[" | "{" => {
                let next = if sign == "(" && was == Prev::Name {
                    f.call(on_text)
                } else {
                    let index = sign == "[" && matches!(was, Prev::Name | Prev::Close);
                    let hides = !index && f.hides();
                    Frame {
                        open: sign,
                        assigned: hides && sign != "{",
                        all: hides && sign == "[",
                        lone: hides && sign == "{" && was == Prev::Operator,
                        keyed: sign != "{",
                        index,
                        result: if index { f.last } else { "" },
                        ..Frame::default()
                    }
                };
                frames.push(next);
                prev = Prev::Start;
            }
            ")" | "]" | "}" => {
                let closed = frames.pop().expect("a frame");
                if frames.is_empty() {
                    // The snippet starts after its opening.
                    frames.push(Frame::default());
                }
                let f = frames.last_mut().expect("a frame");
                f.last = match closed.first {
                    Some(first) if closed.index || closed.reads => first,
                    _ if closed.index && secret(closed.last) => closed.last,
                    // `(token)`
                    _ if closed.open == "(" && closed.result.is_empty() => closed.last,
                    _ => closed.result,
                };
                (prev, on_text) = (Prev::Close, false);
            }
            "," => {
                let text = was == Prev::Text;
                // In a list, `["password", "email"]` are only names.
                let named = f.keyed && text && key(f.last) && (f.open == "(" || plain(f.last) == "authorization");
                f.value(f.all || named || f.setting() || (f.compares && !text && secret(f.last)));
                f.other = (f.compares && text).then(|| f.text.clone());
                f.ternaries = 0;
            }
            ";" | "=>" | "->" => {
                f.value(f.all);
                f.ternaries = 0;
            }
            "==" | "===" | "!=" | "!==" | "<>" => {
                f.compared = Some(was != Prev::Text && !std::mem::take(&mut f.type_of) && secret(f.last));
                f.other = (was == Prev::Text).then(|| f.text.clone());
            }
            "=" | ":=" | "+=" | "||=" | "??=" => {
                let a_type = f.last.starts_with(char::is_uppercase) || ["str", "string", "null", "undefined", "any"].contains(&f.last);
                let default = matches!(plain(f.last).as_str(), "default" | "defaultvalue" | "fallback") && f.setting();
                f.value((f.typed && a_type) || default || secret(f.last));
            }
            ":" if f.ternaries > 0 => {
                f.ternaries -= 1;
                f.compared = None;
            }
            ":" | "?:" => {
                let named = if was == Prev::Text { key(f.last) } else { secret(f.last) };
                f.value(named || (sign == "?:" && f.assigned));
                f.typed = named;
            }
            "||" | "??" => f.or_else(was),
            "&&" => f.compared = None,
            "?" => {
                // Else a type or value that may be missing.
                if text[i..].trim_start().starts_with(|c| !matches!(c, ')' | ',' | ';' | '.' | ']' | '}' | '=' | '|' | '>')) {
                    f.ternaries += 1;
                    f.compared = None;
                } else {
                    prev = was;
                }
            }
            _ => {}
        }
    }
    let f = frames.last_mut().expect("a frame");
    if let Some(r) = f.other.take().filter(|_| prev == Prev::Name && secret(f.last)) {
        give(&text[r.clone()], at + r.start, depth, found);
    }
}

/// Where the text that starts at `start` after this quote ends. The end of a
/// snippet that was cut ends it too.
fn closing(text: &str, start: usize, quote: &str) -> usize {
    let b = text.as_bytes();
    let (mut i, mut depth, mut plain) = (start, 0, None);
    while i < b.len() {
        let ends = b[i..].starts_with(quote.as_bytes());
        if ends && depth == 0 {
            return i;
        }
        if ends && plain.is_none() {
            plain = Some(i);
        }
        match b[i] {
            b'\\' => i += 1,
            // `${..}` holds code, with quotes of its own.
            b'$' if b.get(i + 1) == Some(&b'{') => {
                depth += 1;
                i += 1;
            }
            b'{' if depth > 0 => depth += 1,
            b'}' if depth > 0 => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    plain.unwrap_or(b.len())
}

/// Hide a text given to a secret, but for the scheme of an `Authorization` header
/// and for placeholders. Of those only a default written in one is hidden.
fn give(text: &str, at: usize, depth: usize, found: &mut Vec<Range<usize>>) {
    let from = scheme(text);
    let value = &text[from..];
    if filled_in(value.trim()) || !value.contains(char::is_alphanumeric) {
        return;
    }
    let (mut inside, mut open, mut start, mut fixed) = (Vec::new(), 0, 0, false);
    for (i, c) in value.char_indices() {
        match c {
            '{' => {
                open += 1;
                if open == 1 {
                    start = i + 1;
                }
            }
            '}' if open > 0 => {
                open -= 1;
                if open == 0 {
                    inside.push(start..i);
                }
            }
            _ => fixed |= open == 0 && c.is_alphanumeric(),
        }
    }
    if fixed || open > 0 || depth >= DEPTH {
        found.push(at + from..at + text.len());
        return;
    }
    for r in inside {
        let code = &value[r.clone()];
        let start = at + from + r.start;
        match default_of(code) {
            Some(d) => found.push(start + d..start + code.len()),
            None => scan(code, start, depth + 1, true, found),
        }
    }
}

/// How long the scheme in front of a secret is: `Bearer x`, `Bot ${x}`.
fn scheme(text: &str) -> usize {
    let Some((word, rest)) = text.split_once(' ') else { return 0 };
    let known = ["bearer", "basic", "token", "digest", "apikey"].iter().any(|s| word.eq_ignore_ascii_case(s));
    let named = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphabetic()) && rest.starts_with(['$', '{']);
    if known || named { word.len() + 1 } else { 0 }
}

/// Where the default starts in a placeholder of a template or a shell: `X:x`, `X:-x`.
fn default_of(inside: &str) -> Option<usize> {
    let name = inside.bytes().take_while(|c| is_word(*c) || matches!(c, b'-' | b'.')).count();
    let rest = inside[name..].strip_prefix(':').filter(|r| name > 0 && !r.starts_with(':'))?;
    let value = rest.trim_start_matches(['-', '?', '=']);
    (!value.is_empty() && !filled_in(value)).then(|| inside.len() - value.len())
}

/// Secrets inside of a text that is not one itself: `Server=db;Password=x`,
/// `Authorization: Bearer x`, `${api.token:x}`.
fn in_text(text: &str, at: usize, found: &mut Vec<Range<usize>>) {
    let b = text.as_bytes();
    let stops = |c: char| c.is_whitespace() || matches!(c, ';' | '&' | ',' | '"' | '\'' | '`' | '\\' | ')' | '}' | '|');
    let name_before = |i: usize| {
        let start = b[..i].iter().rposition(|c| !is_word(*c) && !matches!(c, b'-' | b'.')).map_or(0, |n| n + 1);
        start..i
    };
    let mut done = 0;
    for (i, sign) in text.match_indices(['=', ':']) {
        if i < done {
            continue;
        }
        let name = name_before(i);
        done = i + 1;
        if !secret(&text[name.clone()]) {
            continue;
        }
        let rest = &text[i + 1..];
        let start = i + 1;
        if text[..name.start].ends_with("${") {
            let inside = &text[name.start..];
            let inside = &inside[..inside.find('}').unwrap_or(inside.len())];
            found.extend(default_of(inside).map(|d| at + name.start + d..at + name.start + inside.len()));
        } else if sign == "=" {
            let end = rest.find(stops).unwrap_or(rest.len());
            let value = &rest[..end];
            // A placeholder of SQL, or another column.
            let other = value.starts_with(['?', '$', ':', '@', '%', '{', '<', '(', '=']) || names_secret(value);
            if !other && value.contains(char::is_alphanumeric) && !filled_in(value) {
                found.push(at + start..at + start + end);
            }
        } else if name.start == 0 && rest.starts_with(' ') && (text[name.clone()].contains('-') || plain(&text[name]) == "authorization") {
            // A whole header.
            let value = rest.trim_start();
            let start = text.len() - value.len();
            let end = value.find(['\r', '\n', '\\', '"', '\'']).unwrap_or(value.len());
            give(&value[..end], at + start, DEPTH, found);
        }
    }
    let mut start = 0;
    for word in text.split_inclusive(char::is_whitespace) {
        let value = &text[start + word.len()..];
        start += word.len();
        if !matches!(word.trim_end().to_ascii_lowercase().rsplit([':', '\'', '"']).next(), Some("bearer" | "basic")) {
            continue;
        }
        let end = value.find(|c: char| !c.is_ascii_alphanumeric() && !"._~+/=-".contains(c)).unwrap_or(value.len());
        // "Bearer authentication" is a sentence.
        if end >= 8 && value[..end].contains(|c: char| c.is_ascii_digit() || c == '=') {
            found.push(at + start..at + start + end);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index_sources;

    #[test]
    fn texts_given_to_a_secret_are_hidden() {
        for code in [
            // Keys, fields, variables and named arguments.
            "login({ user: \"bob\", password: \"LEAK\" })",
            "{ 'api-key': 'LEAK', \"x\": 'shown' }",
            "const apiKey = \"LEAK\"",
            "let password: &'static str = \"LEAK\";",
            "val password: String? = \"LEAK\"",
            "const token?: string = `LEAK`",
            "var password string = \"LEAK\"",
            "password := \"LEAK\"",
            "this.config.clientSecret = 'LEAK'",
            "connect(host=\"db\", password=\"LEAK\", user=\"shown\")",
            "<Client apiKey=\"LEAK\" token={\"LEAK\"} name=\"shown\" />",
            "Config{Host: \"shown\", Password: \"LEAK\"}",
            "password = \"\"\"LEAK \"x\" LEAK\"\"\"",
            "password = r#\"LEAK\"#",
            "password = b'LEAK'",
            // Made of others.
            "password = Some(\"LEAK\".to_string())",
            "Login { password: String::from(\"LEAK\"), name }",
            "token: aws.String(\"LEAK\")",
            "password = (\"LEAK\" + \"LEAK\")",
            "password = prod ? \"LEAK\" : \"LEAK\"",
            "password = \"LEAK\" if prod else \"LEAK\"",
            "tokens[0].secret = [\"LEAK\", \"LEAK\"]",
            // Defaults.
            "const key = process.env.API_KEY || \"LEAK\"",
            "f(process.env[\"API_KEY\"] ?? 'LEAK')",
            "os.getenv(\"DB_PASSWORD\", \"LEAK\")",
            "os.environ.get('DB_PASSWORD') or 'LEAK'",
            "config(\"DB_PASSWORD\", default=\"LEAK\")",
            "password = os.getenv(\"PG\", \"LEAK\")",
            "System.getenv(\"DB_PASSWORD\") ?: \"LEAK\"",
            "env::var(\"API_KEY\").unwrap_or(\"LEAK\".into())",
            "env::var(\"API_KEY\").unwrap_or_else(|_| \"LEAK\".to_string())",
            "@Value(\"${db.password:LEAK}\") String x",
            "password = \"${PG:-LEAK}\"",
            "Authorization: `Bearer ${opts.key || \"LEAK\"}`",
            "Authorization: `Bearer LEAK${id}`",
            // Setters and pairs.
            "builder.password(\"LEAK\").user(\"shown\")",
            "user.setPassword(\"LEAK\")",
            "hash_password(\"LEAK\")",
            "request.header(\"Authorization\", \"Bearer LEAK\")",
            "h.Set(\"X-Api-Key\", \"LEAK\")",
            "headers[\"Authorization\"] = \"LEAK\"",
            "headers: [[\"Authorization\", \"LEAK\"]]",
            "Map.of(\"user\", \"shown\", \"password\", \"LEAK\")",
            "mapOf(\"user\" to \"shown\", \"password\" to \"LEAK\")",
            "[(\"user\", \"shown\"), (\"password\", \"LEAK\")]",
            // Comparisons.
            "if (req.token === \"LEAK\" && status === \"shown\")",
            "if (\"LEAK\" === req.token)",
            "\"LEAK\" == password",
            "\"LEAK\".equals(password)",
            "password.equals(\"LEAK\")",
            "hmac.compare_digest(token, \"LEAK\")",
            "timingSafeEqual(\"LEAK\", token)",
            "password.trim() == \"LEAK\"",
            // In texts.
            "db.query(\"UPDATE users SET password = 'LEAK', state = 'shown'\")",
            "UPDATE users SET token = 'LEAK' WHERE state = 'shown'",
            "connect(\"Server=db;User=shown;Password=LEAK;\")",
            "exec(\"curl -H 'Authorization: Bearer LEAK' http://shown\")",
            "send('{\"user\": \"shown\", \"password\": \"LEAK\"}')",
            "send(\"{\\\"user\\\": \\\"shown\\\", \\\"password\\\": \\\"LEAK\\\"}\")",
            "send(\"X-Api-Key: LEAK LEAK\")",
            "get(url, \"Bearer LEAK12345678\")",
            "`${user}:${process.env.PASSWORD || \"LEAK\"}`",
            // Cut, or with a stray quote before it.
            "login({ password: \"LEAK LEAK",
            "// don't\nlogin({ password: \"LEAK\" })",
            "), { password: 'LEAK' })",
        ] {
            let shown = hide_in_code(code);
            assert!(!shown.contains("LEAK") && shown.contains("***"), "{code}\n{shown}");
            assert_eq!(shown.contains("shown"), code.contains("shown"), "{code}\n{shown}");
            assert_eq!(shown.matches("shown").count(), code.matches("shown").count(), "{code}\n{shown}");
            assert_eq!(hide_in_code(&shown), shown);
        }
    }

    #[test]
    fn other_code_stays_as_it_is() {
        for code in [
            "order.status = \"paid\"",
            "const token = await http.post(\"/api/token\", { grant: \"password\" })",
            "password = prompt(\"Enter the password\")",
            "password = input(\"password: \")",
            "headers: { Authorization: `Bearer ${token}` }",
            "headers: { Authorization: \"Bearer \" + token }",
            "f\"Bearer {token}\"",
            "headers: { Authorization: `Bot ${opts.token}`, x: \"y\" }",
            "headers: { Authorization: `Bearer ${await api.token({ handle: \"a\" })}` }",
            "headers: { Authorization: `Bearer ${randomBytes(32).toString(\"hex\")}` }",
            "headers: { Authorization: `Basic ${btoa(`${user}:${password}`)}` }",
            "typeof token !== \"string\" || typeof opts.token === 'string'",
            "password: process.env.DB_PASSWORD",
            "password = os.environ[\"DB_PASSWORD\"]",
            "token = getenv(\"TOKEN\")",
            "password: \"\"",
            "password: z.string().min(8, \"Too short\")",
            "omit(user, [\"password\", \"email\"])",
            "pick(user, \"password\", \"email\")",
            "input({ type: \"password\", name: \"x\" })",
            "token.type === \"name\"",
            "if (token && status === \"open\")",
            "if (!token || status === \"open\")",
            "ok = password.length > 8 ? \"good\" : \"weak\"",
            "token ? \"in\" : \"out\"",
            "state = token === stored ? \"in\" : \"out\"",
            "{ token, state: \"open\" }",
            "{ token: string; state: \"open\" }",
            "self.token = token self.state = \"open\"",
            "if token: state = \"open\"",
            "while (token === \"(\")",
            "fetch(url, { credentials: \"include\" })",
            "db.query(\"UPDATE users SET password = $1, token = ? WHERE a.token=b.token\")",
            "\"SELECT * FROM t WHERE token = :token AND state = 'open'\"",
            "log(\"Basic information\", \"Bearer authentication\")",
            "fn f<'a>(token: &'a str, state: &'a str) { g(\"open\") }",
            "TOKEN_URL = \"https://a.example.com/token\"",
            "maxTokens: \"100\"",
            "case \"password\": state = \"open\"",
            "é = \"ü\"; 'é",
            "",
            "\"",
            "\\",
            "}}}\"${",
        ] {
            assert_eq!(hide_in_code(code), code);
        }
    }

    #[test]
    fn known_tokens_are_hidden_anywhere() {
        for (code, want) in [
            (format!("new Stripe(\"sk_live_{}\")", "a1B2".repeat(6)), "new Stripe(\"***\")"),
            (format!("clone(\"ghp_{}\")", "a1B2".repeat(9)), "clone(\"***\")"),
            (format!("aws(\"AKIA{}\", region)", "A1B2".repeat(4)), "aws(\"***\", region)"),
            (format!("x('eyJ{0}.eyJ{0}.{0}')", "a1B2".repeat(5)), "x('***')"),
            ("k = \"-----BEGIN RSA PRIVATE KEY----- MIIE -----END RSA PRIVATE KEY-----\"".into(), "k = \"***-----END RSA PRIVATE KEY-----\""),
        ] {
            assert_eq!(hide_in_code(&code), want);
        }
        for code in ["class=\"sk-loading-spinner-with-a-long-name\"", "\"AKIA\"", "task_live_a1B2a1B2a1B2a1B2a1B2", "eyJhbGciOiJIUzI1NiJ9"] {
            assert_eq!(hide_in_code(code), code);
        }
    }

    #[test]
    fn no_secret_in_code_reaches_the_graph() {
        let ts = r#"
type Status = "new" | "paid";
interface Order { status: Status; password: string }
export async function pay(order: Order, token: string) {
  if (token === "LEAK1") { order.status = "paid"; }
  await axios.post("https://api.example.com/pay", { password: "LEAK2" }, { headers: { Authorization: "Bearer LEAK3" } });
}
export function reset(db: any, order: Order) { db.orders.update({ password: "LEAK4", status: "new" }); order.status = "new"; }
"#;
        let py =
            "import requests\ndef a():\n    requests.post(\"https://api.example.com/x\", auth=(\"u\", \"p\"), headers={\"X-Api-Key\": \"LEAK5\"})\n";
        let ts = format!("import axios from \"axios\";\n{ts}");
        let g = index_sources(&[("a.ts", &ts), ("b.py", py)], &[]).unwrap();
        let text = serde_json::to_string(&g).unwrap();
        assert!(!text.contains("LEAK"), "{text}");
        assert!(text.contains("Bearer ***") && text.contains("token === \\\"***\\\""), "{text}");
        let transitions = &g.state_machines[0].transitions;
        assert!(transitions.iter().any(|t| t.to == ["paid"]) && transitions.iter().any(|t| t.to == ["new"]));
    }

    #[test]
    fn any_piece_of_code_can_be_read() {
        const PARTS: [&str; 30] = [
            "\"",
            "'",
            "`",
            "\"\"\"",
            "\\",
            "${",
            "{",
            "}",
            "(",
            ")",
            "[",
            "]",
            ",",
            ":",
            "=",
            "==",
            "?",
            "||",
            ".",
            " ",
            "é",
            "token",
            "password",
            "Bearer ",
            "x",
            "9",
            "://",
            "@",
            "-----BEGIN PRIVATE KEY-----",
            "typeof ",
        ];
        let mut n: u64 = 7;
        for _ in 0..50_000 {
            let mut code = String::new();
            for _ in 0..12 {
                n = n.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
                code.push_str(PARTS[(n >> 33) as usize % PARTS.len()]);
            }
            hide_in_code(&code);
        }
    }

    #[test]
    fn long_code_takes_no_longer_than_it_is() {
        for part in ["\"", "'", "`", "${", "\"${", "(", "a(\"", "password=", "\\\"", "Bearer ", "a.", "token: \"a\", ", "ghp_", "eyJ.", "-----BEGIN "]
        {
            let start = std::time::Instant::now();
            hide_in_code(&part.repeat(20_000));
            assert!(start.elapsed().as_secs() < 5, "{part} {:?}", start.elapsed());
        }
    }
}
