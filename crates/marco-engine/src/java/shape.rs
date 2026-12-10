//! The shape of a Java class that holds a state: its fields (with those of
//! its superclasses, or a record's components), each typed as JSON would see
//! it. Enums list their constants, collections become arrays, and classes in
//! the code expand a little way before they are left as names.
//!
//! Java does not say which fields may be null; a field is optional only when
//! it says so (`Optional<T>`, `@Nullable`).

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::model::Domain;
use crate::shape::{Field, Shape, data_shape};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, text, walk};

/// Classes expand this deep below the one that holds the state.
const DEPTH: usize = 2;

const STRINGS: [&str; 22] = [
    "String",
    "char",
    "Character",
    "CharSequence",
    "UUID",
    "URI",
    "URL",
    "LocalDate",
    "LocalDateTime",
    "LocalTime",
    "Instant",
    "OffsetDateTime",
    "ZonedDateTime",
    "Date",
    "Timestamp",
    "Duration",
    "Period",
    "ZoneId",
    "Currency",
    "Locale",
    "Year",
    "YearMonth",
];
const NUMBERS: [&str; 18] = [
    "int",
    "long",
    "short",
    "byte",
    "double",
    "float",
    "Integer",
    "Long",
    "Short",
    "Byte",
    "Double",
    "Float",
    "BigDecimal",
    "BigInteger",
    "Number",
    "AtomicInteger",
    "AtomicLong",
    "OptionalInt",
];
const COLLECTIONS: [&str; 13] = [
    "List",
    "ArrayList",
    "LinkedList",
    "Set",
    "HashSet",
    "LinkedHashSet",
    "TreeSet",
    "SortedSet",
    "Collection",
    "Iterable",
    "Stream",
    "Queue",
    "Deque",
];
const MAPS: [&str; 7] = ["Map", "HashMap", "LinkedHashMap", "TreeMap", "SortedMap", "ConcurrentMap", "ConcurrentHashMap"];

struct Index<'t> {
    files: &'t [SourceFile],
    /// Simple name → (file, declaration) for classes and records.
    classes: HashMap<String, Vec<(usize, Node<'t>)>>,
    /// Simple name → constants, for every enum (not only state domains).
    enums: HashMap<String, Vec<String>>,
}

impl<'t> Index<'t> {
    fn new(files: &'t [SourceFile]) -> Self {
        let mut classes: HashMap<String, Vec<(usize, Node<'t>)>> = HashMap::new();
        let mut enums: HashMap<String, Vec<String>> = HashMap::new();
        for (fi, file) in files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                let Some(name) = n.child_by_field_name("name").map(|v| text(v, src).to_string()) else { return };
                match n.kind() {
                    "class_declaration" | "record_declaration" => classes.entry(name).or_default().push((fi, n)),
                    "enum_declaration" => {
                        let values = n
                            .child_by_field_name("body")
                            .map(named_children)
                            .unwrap_or_default()
                            .into_iter()
                            .filter(|c| c.kind() == "enum_constant")
                            .filter_map(|c| c.child_by_field_name("name").map(|v| text(v, src).to_string()))
                            .collect();
                        enums.entry(name).or_insert(values);
                    }
                    _ => {}
                }
            });
        }
        Index { files, classes, enums }
    }

    /// The class `name`, preferring one declared in file `near`.
    fn class(&self, name: &str, near: usize) -> Option<(usize, Node<'t>)> {
        let found = self.classes.get(name)?;
        found.iter().find(|(f, _)| *f == near).or_else(|| found.first()).copied()
    }
}

/// `Map<String, List<Order>>` → `Map` and its type arguments, split at top-level commas.
fn generic(ty: &str) -> (&str, Vec<&str>) {
    let Some(open) = ty.find('<') else { return (ty.trim(), Vec::new()) };
    let inner = &ty[open + 1..ty.rfind('>').unwrap_or(ty.len())];
    let mut args = Vec::new();
    let (mut depth, mut start) = (0, 0);
    for (i, c) in inner.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                args.push(inner[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    args.push(inner[start..].trim());
    (ty[..open].trim(), args)
}

struct Builder<'a, 't> {
    index: &'a Index<'t>,
    seen: HashSet<String>,
}

impl Builder<'_, '_> {
    /// A Java type as JSON sees it, and whether it is explicitly optional.
    fn ty(&mut self, ty: &str, near: usize, depth: usize) -> (Shape, bool) {
        let ty = ty.trim();
        if let Some(inner) = ty.strip_suffix("[]") {
            if inner.trim() == "byte" {
                return (Shape::String, false); // bytes travel as base64
            }
            return (Shape::Array(Box::new(self.ty(inner, near, depth).0)), false);
        }
        let (base, args) = generic(ty);
        let base = base.rsplit('.').next().unwrap_or(base);
        let arg = |i: usize| args.get(i).copied().unwrap_or("Object");
        if base == "Optional" {
            return (self.ty(arg(0), near, depth).0, true);
        }
        let shape = if base == "boolean" || base == "Boolean" || base == "AtomicBoolean" {
            Shape::Boolean
        } else if NUMBERS.contains(&base) {
            Shape::Number
        } else if STRINGS.contains(&base) {
            Shape::String
        } else if COLLECTIONS.contains(&base) {
            Shape::Array(Box::new(self.ty(arg(0), near, depth).0))
        } else if MAPS.contains(&base) || matches!(base, "Object" | "JsonNode" | "ObjectNode" | "Properties") {
            Shape::Any
        } else if let Some(values) = self.index.enums.get(base) {
            Shape::Enum(values.clone())
        } else if depth < DEPTH
            && !self.seen.contains(base)
            && let Some((file, decl)) = self.index.class(base, near)
        {
            self.seen.insert(base.to_string());
            let fields = self.fields(file, decl, depth + 1);
            self.seen.remove(base);
            Shape::Object(fields)
        } else {
            Shape::Ref(base.to_string())
        };
        (shape, false)
    }

    /// The fields of a class: its superclasses' first, then its own; a record's components.
    fn fields(&mut self, fi: usize, decl: Node, depth: usize) -> Vec<Field> {
        let src = self.index.files[fi].text.as_str();
        let mut out: Vec<Field> = Vec::new();
        if let Some(sup) = decl.child_by_field_name("superclass").and_then(|s| s.named_child(0)) {
            let (name, _) = generic(text(sup, src));
            let name = name.rsplit('.').next().unwrap_or(name).to_string();
            if !self.seen.contains(&name)
                && let Some((f, d)) = self.index.class(&name, fi)
            {
                self.seen.insert(name.clone());
                out.extend(self.fields(f, d, depth));
                self.seen.remove(&name);
            }
        }
        let add = |out: &mut Vec<Field>, me: &mut Self, ty: &str, name: &str, nullable: bool| {
            let (shape, optional) = me.ty(ty, fi, depth);
            out.retain(|f| f.name != name); // a subclass field hides its superclass's
            out.push(Field { name: name.to_string(), shape, optional: optional || nullable });
        };
        if decl.kind() == "record_declaration" {
            for p in decl.child_by_field_name("parameters").map(named_children).unwrap_or_default() {
                if let (Some(t), Some(n)) = (p.child_by_field_name("type"), p.child_by_field_name("name")) {
                    add(&mut out, self, text(t, src), text(n, src), nullable(p, src));
                }
            }
        }
        for m in decl.child_by_field_name("body").map(named_children).unwrap_or_default() {
            if m.kind() != "field_declaration" {
                continue;
            }
            let mods = named_children(m).into_iter().find(|c| c.kind() == "modifiers").map(|c| text(c, src)).unwrap_or("");
            let words: Vec<&str> = mods.split(|c: char| !c.is_alphanumeric() && c != '@').collect();
            if words.iter().any(|w| matches!(*w, "static" | "transient" | "@Transient")) {
                continue;
            }
            let Some(ty) = m.child_by_field_name("type").map(|t| text(t, src)) else { continue };
            for d in named_children(m).into_iter().filter(|d| d.kind() == "variable_declarator") {
                if let Some(n) = d.child_by_field_name("name") {
                    add(&mut out, self, ty, text(n, src), nullable(m, src));
                }
            }
        }
        out
    }
}

/// `@Nullable` on a field or record component.
fn nullable(decl: Node, src: &str) -> bool {
    named_children(decl)
        .into_iter()
        .filter(|c| c.kind() == "modifiers")
        .any(|m| text(m, src).split(|c: char| !c.is_alphanumeric() && c != '@').any(|w| w == "@Nullable" || w == "@CheckForNull"))
}

/// Give each Java domain the shape of every class that holds it.
pub(super) fn attach(files: &[SourceFile], domains: &mut [Domain]) {
    if domains.is_empty() {
        return;
    }
    let index = Index::new(files);
    for d in domains.iter_mut() {
        let mut done = HashSet::new();
        for h in d.holders.clone() {
            if done.len() >= 3 || !done.insert(h.owner.clone()) {
                continue;
            }
            let near = files.iter().position(|f| f.rel == h.location.file).unwrap_or(0);
            let Some((fi, decl)) = index.class(&h.owner, near) else { continue };
            let mut builder = Builder { index: &index, seen: HashSet::from([h.owner.clone()]) };
            let shape = Shape::Object(builder.fields(fi, decl, 0));
            d.shapes.push(data_shape(&h.owner, loc(&files[fi], decl), &shape, &h.field, &d.values));
        }
    }
}
