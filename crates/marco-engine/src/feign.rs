//! What a call to a Feign client sends, for Java and Kotlin. Each adapter reads
//! its interfaces into an `Interface`; which methods a client has, whose prefix
//! counts and which interface a name means are worked out here.

use std::collections::{BTreeMap, HashMap};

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
    pub parents: Vec<usize>,
    pub methods: Vec<Method>,
}

/// The requests a call sends, of those a method name declares: the overloads
/// that take its number of arguments and the ones it names, else all of them.
/// As in Java, one that takes any number is only meant when no other fits.
pub(crate) fn overloads<'r, R>(requests: &'r [(Vec<Parameter>, R)], given: usize, named: &[&str]) -> impl Iterator<Item = &'r R> {
    let fits = |ps: &[Parameter], rest: bool| {
        let least = ps.iter().filter(|p| !p.optional && !p.rest).count();
        let most = if rest && ps.iter().any(|p| p.rest) { usize::MAX } else { ps.len() };
        (rest || !ps.iter().any(|p| p.rest)) && (least..=most).contains(&given) && named.iter().all(|n| ps.iter().any(|p| p.name == *n))
    };
    let exact: Vec<bool> = requests.iter().map(|(ps, _)| fits(ps, false)).collect();
    let loose: Vec<bool> = requests.iter().map(|(ps, _)| fits(ps, true)).collect();
    let chosen = [exact, loose].into_iter().find(|c| c.contains(&true)).unwrap_or_else(|| vec![true; requests.len()]);
    requests.iter().zip(chosen).filter(|(_, c)| *c).map(|((_, r), _)| r)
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
        for p in &known[i].parents {
            below.entry(*p).or_insert(given);
        }
    }
    let none = [String::new()];
    let mut out = Vec::new();
    // A method declared again replaces the one it inherits.
    let mut seen: Vec<&Method> = Vec::new();
    for i in &order {
        let interface = &known[i];
        // An interface a client shares with the controller says where its routes are.
        let above = match interface.parents.as_slice() {
            [one] => prefix(*one, &known),
            _ => &[],
        };
        let options = match (*i == client, below.get(i).copied().unwrap_or_default()) {
            (true, _) => [above, &interface.prefix, &none],
            (false, below) => [prefix(*i, &known), below, &none],
        };
        let prefixes = options.into_iter().find(|p| !p.is_empty()).unwrap_or(&none);
        for m in &interface.methods {
            // Only a mapping or a body replaces: a method repeated without either keeps its mapping.
            if seen.iter().any(|s| replaces(s, m, &interface.generics)) || (m.mappings.is_empty() && !m.body) {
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
            seen.push(m);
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
    for p in parents.into_iter().rev() {
        collect(p, read, known, order);
    }
    order.push(i);
}

/// The nearest prefix, looking up while there is one interface to look at.
fn prefix(mut i: usize, known: &HashMap<usize, Interface>) -> &[String] {
    for _ in 0..known.len() {
        let interface = &known[&i];
        match interface.parents.as_slice() {
            [one] if interface.prefix.is_empty() => i = *one,
            _ => return &interface.prefix,
        }
    }
    &[]
}

/// Does `by` override `m`, a method of an interface with these type parameters?
fn replaces(by: &Method, m: &Method, generics: &[String]) -> bool {
    let same = |(a, b): (&Parameter, &Parameter)| {
        let (a, b) = (erased(&a.ty), erased(&b.ty));
        a == b || generics.iter().chain(&m.generics).any(|g| *g == b)
    };
    by.name == m.name && by.parameters.len() == m.parameters.len() && by.parameters.iter().zip(&m.parameters).all(same)
}

/// A type without its arguments, package and `?`: `java.util.List<Card>` → `List`.
fn erased(ty: &str) -> String {
    let mut depth = 0usize;
    let mut out = String::new();
    for c in ty.chars().filter(|c| !c.is_whitespace()) {
        match c {
            '<' => depth += 1,
            '>' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    if out.contains('(') { out } else { out.rsplit('.').next().unwrap_or("").trim_end_matches('?').to_string() }
}

/// What the names in a file mean: its package, the names its imports give with
/// what each stands for, and its wildcard imports.
pub(crate) struct Names {
    pub package: String,
    pub imports: Vec<(String, String)>,
    pub stars: Vec<String>,
}

/// The interface a name in a file means, of those with their package and
/// module. Of two copies of one, each module sees its own.
pub(crate) fn meant(written: &str, names: &Names, module: Option<&str>, all: &[(usize, &str, &str, Option<&str>)]) -> Option<usize> {
    // Is `full` the interface `name` of `package`, perhaps inside a class of it?
    let is = |full: &str, package: &str, name: &str| {
        let rest = if package.is_empty() { Some(full) } else { full.strip_prefix(package).and_then(|r| r.strip_prefix('.')) };
        rest.is_some_and(|r| r == name || r.strip_suffix(name).is_some_and(|o| o.ends_with('.') && o.starts_with(char::is_uppercase)))
    };
    let (first, rest) = written.split_once('.').map_or((written, None), |(f, r)| (f, Some(r)));
    let imported = names.imports.iter().find(|(n, _)| n == first).map(|(_, full)| rest.map_or(full.clone(), |r| format!("{full}.{r}")));
    let full = imported.or_else(|| first.starts_with(char::is_lowercase).then(|| written.to_string()));
    // The nearest meaning first: a named import, the file's own package, a wildcard import.
    let mut levels: BTreeMap<u8, Vec<(usize, Option<&str>)>> = BTreeMap::new();
    for &(i, package, name, module) in all {
        let level = match &full {
            Some(full) if is(full, package, name) => 0,
            Some(_) => continue,
            None if written.rsplit('.').next() != Some(name) => continue,
            None if names.package == package => 1,
            None if names.stars.iter().any(|s| is(&format!("{s}.{written}"), package, name)) => 2,
            None => continue,
        };
        levels.entry(level).or_default().push((i, module));
    }
    let found = levels.into_values().next()?;
    let near: Vec<usize> = found.iter().filter(|(_, m)| *m == module).map(|(i, _)| *i).collect();
    match (near.as_slice(), found.as_slice()) {
        ([one], _) | (_, [(one, _)]) => Some(*one),
        _ => None,
    }
}
