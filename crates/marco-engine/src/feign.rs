//! What a call to a Feign client sends, for Java and Kotlin. Each adapter reads
//! its interfaces into an `Interface`; which methods a client has, whose prefix
//! counts and which interface a name means are worked out here.

use std::collections::HashMap;

use crate::java::join;

/// A request a declared client method sends: (HTTP method, URL, library).
pub(crate) type Request = (String, String, &'static str);

/// (Feign or Retrofit interface, method) → the request of each mapping, with
/// its method's parameters.
pub(crate) type Declared = HashMap<(usize, String), Vec<(Vec<Parameter>, Request)>>;

/// A path marco cannot read (`@GetMapping(Paths.ALL)`, declared elsewhere): the
/// call reaches the service, but no route of it is known.
pub(crate) const UNKNOWN_PATH: &str = "{**}";

#[derive(Clone, Default)]
pub(crate) struct Parameter {
    pub name: String,
    /// The type as written.
    pub ty: String,
    /// Has a default value.
    pub optional: bool,
    /// Takes any number of arguments (`String... ids`, `vararg ids: String`).
    pub rest: bool,
}

pub(crate) struct Method {
    pub name: String,
    pub parameters: Vec<Parameter>,
    pub generics: Vec<String>,
    pub body: bool,
    /// The HTTP methods and paths of each mapping on it.
    pub mappings: Vec<(Vec<String>, Vec<String>)>,
}

pub(crate) struct Interface {
    /// The paths of its `@RequestMapping`, empty when it gives none.
    pub prefix: Vec<String>,
    pub generics: Vec<String>,
    /// What it extends; `None` for one that is not in the workspace.
    pub parents: Vec<Option<usize>>,
    pub methods: Vec<Method>,
}

/// The requests a call sends, of those a method name declares: the overloads
/// that take its number of arguments and the ones it names, else all of them.
/// One that takes as many is meant before one that fills in defaults, and that
/// before one that takes any number.
pub(crate) fn overloads<'r, R>(requests: &'r [(Vec<Parameter>, R)], given: usize, named: &[&str]) -> impl Iterator<Item = &'r R> {
    let level = |ps: &[Parameter]| {
        let least = ps.iter().filter(|p| !p.optional && !p.rest).count();
        let rest = ps.iter().any(|p| p.rest);
        if given < least || (given > ps.len() && !rest) || !named.iter().all(|n| ps.iter().any(|p| p.name == *n)) {
            return 3;
        }
        if rest { 2 } else { u8::from(given < ps.len()) }
    };
    let best = requests.iter().map(|(ps, _)| level(ps)).min();
    requests.iter().filter(move |(ps, _)| Some(level(ps)) == best).map(|(_, r)| r).collect::<Vec<_>>().into_iter()
}

/// The requests of each method a client declares or inherits, with the method's
/// parameters. `read` gives an interface by its index.
pub(crate) fn requests(base: &str, client: usize, read: impl Fn(usize) -> Interface) -> Vec<(String, Vec<Parameter>, Request)> {
    let mut known: HashMap<usize, Interface> = HashMap::new();
    let mut order = Vec::new();
    collect(client, &read, &mut known, &mut order);
    order.reverse();
    // The prefix of the interfaces below each one, for those without their own.
    let mut below: HashMap<usize, &[String]> = HashMap::new();
    for i in &order {
        let own = known[i].prefix.as_slice();
        let given = if own.is_empty() { below.get(i).copied().unwrap_or_default() } else { own };
        for p in known[i].parents.iter().flatten().filter(|_| !given.is_empty()) {
            below.entry(*p).or_insert(given);
        }
    }
    let none = [String::new()];
    let mut out = Vec::new();
    // A method declared again replaces the one it inherits.
    let mut seen: Vec<(usize, &Method)> = Vec::new();
    for i in &order {
        let interface = &known[i];
        // An interface a client shares with the controller says where its routes are.
        let above = match interface.parents.as_slice() {
            [Some(one)] => prefix(*one, &known),
            _ => &[],
        };
        let options = match (*i == client, below.get(i).copied().unwrap_or_default()) {
            (true, _) => [above, &interface.prefix, &none],
            (false, below) => [prefix(*i, &known), below, &none],
        };
        let prefixes = options.into_iter().find(|p| !p.is_empty()).unwrap_or(&none);
        for m in &interface.methods {
            // Only a mapping or a body replaces: a method repeated without either keeps its mapping.
            let replaced = seen.iter().any(|(by, s)| extends(*by, *i, &known) && replaces(s, m, &interface.generics));
            if replaced || (m.mappings.is_empty() && !m.body) {
                continue;
            }
            for (verbs, paths) in &m.mappings {
                for prefix in prefixes {
                    for path in paths {
                        let mut url = join(&join(base, prefix), path);
                        // Nothing is known after a part that is not known.
                        if let Some(at) = url.find(UNKNOWN_PATH) {
                            url.truncate(at + UNKNOWN_PATH.len());
                        }
                        out.extend(verbs.iter().map(|v| (m.name.clone(), m.parameters.clone(), (v.clone(), url.clone(), "feign"))));
                    }
                }
            }
            seen.push((*i, m));
        }
    }
    out
}

/// The interfaces a client extends, every one before the interfaces that extend it.
fn collect(i: usize, read: &impl Fn(usize) -> Interface, known: &mut HashMap<usize, Interface>, order: &mut Vec<usize>) {
    if known.contains_key(&i) {
        return;
    }
    let interface = read(i);
    let parents = interface.parents.clone();
    known.insert(i, interface);
    for p in parents.into_iter().rev().flatten() {
        collect(p, read, known, order);
    }
    order.push(i);
}

/// The nearest prefix, looking up while there is one interface to look at.
fn prefix(mut i: usize, known: &HashMap<usize, Interface>) -> &[String] {
    for _ in 0..known.len() {
        let interface = &known[&i];
        match interface.parents.as_slice() {
            [Some(one)] if interface.prefix.is_empty() => i = *one,
            _ => return &interface.prefix,
        }
    }
    &[]
}

/// Does `sub` extend `base`, directly or through others?
fn extends(sub: usize, base: usize, known: &HashMap<usize, Interface>) -> bool {
    let mut all = vec![sub];
    let mut at = 0;
    while let Some(i) = all.get(at) {
        let new: Vec<usize> = known[i].parents.iter().flatten().copied().filter(|p| !all.contains(p)).collect();
        all.extend(new);
        at += 1;
    }
    sub != base && all.contains(&base)
}

/// Does `by` override `m`, a method of an interface with these type parameters?
fn replaces(by: &Method, m: &Method, generics: &[String]) -> bool {
    let generic = |t: &String| generics.contains(t) || m.generics.contains(t);
    let same = |(a, b): (&Parameter, &Parameter)| {
        let (a, b) = (words(&a.ty), words(&b.ty));
        // `java.util.Date` is not `java.sql.Date`, but may be what `Date` means.
        let word = |(a, b): (&String, &String)| {
            let last = |t: &str| t.rsplit('.').next().map(str::to_string);
            a == b || generic(b) || ((!a.contains('.') || !b.contains('.')) && last(a) == last(b))
        };
        matches!(b.as_slice(), [one] if generic(one)) || (a.len() == b.len() && a.iter().zip(&b).all(word))
    };
    by.name == m.name && by.parameters.len() == m.parameters.len() && by.parameters.iter().zip(&m.parameters).all(same)
}

/// The names and signs of a type, without type arguments and `?`:
/// `(java.util.List<Card>) -> Unit` → `(`, `java.util.List`, `)`, `-`, `>`, `Unit`.
fn words(ty: &str) -> Vec<String> {
    let mut depth = 0usize;
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    for c in ty.chars() {
        let part = c.is_alphanumeric() || matches!(c, '_' | '.' | '$');
        match c {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth > 0 || c == '?' || c.is_whitespace() => {}
            _ if part && inside => out.iter_mut().last().into_iter().for_each(|w| w.push(c)),
            _ => out.push(c.to_string()),
        }
        inside = part && depth == 0;
    }
    out
}

/// What names mean where an interface is written: the file's package, the
/// classes around the interface (the outermost first), the names imports give
/// with what each stands for, and wildcard imports.
pub(crate) struct Names {
    pub package: String,
    pub around: Vec<String>,
    pub imports: Vec<(String, String)>,
    pub stars: Vec<String>,
}

/// The interface a name means, of those given with their full name and module.
/// Of two copies of one, each module sees its own.
pub(crate) fn meant(written: &str, names: &Names, module: Option<&str>, all: &[(usize, String, Option<&str>)]) -> Option<usize> {
    let find = |full: &[String]| {
        let found: Vec<_> = all.iter().filter(|(_, name, _)| full.contains(name)).collect();
        let near: Vec<_> = found.iter().copied().filter(|(_, _, m)| *m == module).collect();
        match (near.as_slice(), found.as_slice()) {
            (_, []) => None,
            ([one], _) | (_, [one]) => Some(Some(one.0)),
            _ => Some(None),
        }
    };
    let own = |around: &[String]| {
        let parts = std::iter::once(names.package.as_str()).chain(around.iter().map(String::as_str)).chain([written]);
        [parts.filter(|p| !p.is_empty()).collect::<Vec<_>>().join(".")]
    };
    // The nearest meaning counts: the classes around it, then what is imported by name.
    if let Some(found) = (1..=names.around.len()).rev().find_map(|n| find(&own(&names.around[..n]))) {
        return found;
    }
    let first = written.split('.').next().unwrap_or(written);
    if let Some((_, full)) = names.imports.iter().find(|(n, _)| n == first) {
        return find(&[format!("{full}{}", &written[first.len()..])]).flatten();
    }
    let stars: Vec<String> = names.stars.iter().map(|s| format!("{s}.{written}")).collect();
    find(&own(&[])).or_else(|| find(&[written.to_string()]).filter(|_| written.contains('.'))).or_else(|| find(&stars)).flatten()
}
