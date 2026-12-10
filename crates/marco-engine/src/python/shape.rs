//! The shape of a Python class that holds a state: its fields (with those of
//! its project base classes), each typed as JSON would see it.
//!
//! Fields come from annotations (dataclasses, Pydantic, SQLAlchemy `Mapped`),
//! Django model fields, and SQLAlchemy `Column`s. Enums list their members,
//! `Literal[...]` its strings, collections become arrays, and project classes
//! expand a little way before they are left as names. A field is optional
//! when it says so: `Optional[...]`, `| None`, `null=True`, `nullable=True`.

use std::collections::HashSet;

use tree_sitter::Node;

use super::domains::{Index, assignments, keyword, last, string};
use crate::model::Domain;
use crate::shape::{Field, Shape, data_shape};
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, text};

/// Classes expand this deep below the one that holds the state.
const DEPTH: usize = 2;

const STRINGS: &[&str] =
    &["str", "bytes", "datetime", "date", "time", "timedelta", "UUID", "Decimal", "EmailStr", "HttpUrl", "AnyUrl", "SecretStr", "Path"];
const NUMBERS: &[&str] = &["int", "float", "complex", "PositiveInt", "NonNegativeInt", "PositiveFloat", "conint", "confloat"];
const ARRAYS: &[&str] = &["list", "List", "set", "Set", "frozenset", "FrozenSet", "tuple", "Tuple", "Sequence", "Iterable", "Collection"];
const ANY: &[&str] = &["dict", "Dict", "Mapping", "Any", "object", "Json", "JSON", "JSONB", "PickleType"];

/// Django model fields and SQLAlchemy column types, by what JSON sees.
const FIELD_STRINGS: &[&str] = &[
    "CharField",
    "TextField",
    "SlugField",
    "EmailField",
    "URLField",
    "UUIDField",
    "DateField",
    "DateTimeField",
    "TimeField",
    "DurationField",
    "GenericIPAddressField",
    "FileField",
    "ImageField",
    "FilePathField",
    "BinaryField",
    "String",
    "Text",
    "Unicode",
    "UnicodeText",
    "VARCHAR",
    "CHAR",
    "TEXT",
    "DateTime",
    "Date",
    "Time",
    "Interval",
    "Uuid",
    "LargeBinary",
];
const FIELD_NUMBERS: &[&str] = &[
    "IntegerField",
    "BigIntegerField",
    "SmallIntegerField",
    "PositiveIntegerField",
    "PositiveSmallIntegerField",
    "PositiveBigIntegerField",
    "FloatField",
    "DecimalField",
    "AutoField",
    "BigAutoField",
    "SmallAutoField",
    "Integer",
    "BigInteger",
    "SmallInteger",
    "Float",
    "Numeric",
    "Double",
    "INTEGER",
    "BIGINT",
    "NUMERIC",
    "FLOAT",
];
const FIELD_BOOLEANS: &[&str] = &["BooleanField", "NullBooleanField", "Boolean", "BOOLEAN"];

struct Builder<'a, 't> {
    ix: &'a Index<'t>,
    seen: HashSet<usize>,
}

impl<'t> Builder<'_, 't> {
    /// An enum class's members, as the state machines name them.
    fn members(&self, ci: usize) -> Vec<String> {
        let c = &self.ix.classes[ci];
        let src = self.ix.src(c.fi);
        assignments(c.body)
            .into_iter()
            .filter_map(|a| a.child_by_field_name("left").filter(|l| l.kind() == "identifier").map(|l| text(l, src).to_string()))
            .filter(|n| !n.starts_with('_'))
            .collect()
    }

    /// A class named in the code: its enum members, its fields, or its name.
    fn named(&mut self, name: &str, fi: usize, depth: usize) -> Shape {
        let name = name.trim().trim_matches(|c| c == '"' || c == '\'');
        let Some(ci) = self.ix.class(name, fi) else { return Shape::Ref(last(name).to_string()) };
        if self.ix.is_enum(ci, 0) {
            return Shape::Enum(self.members(ci));
        }
        if depth >= DEPTH || !self.seen.insert(ci) {
            return Shape::Ref(self.ix.classes[ci].name.clone());
        }
        let fields = self.fields(ci, depth + 1);
        self.seen.remove(&ci);
        Shape::Object(fields)
    }

    /// An annotation as JSON sees it, and whether it allows `None`.
    fn annotation(&mut self, t: &str, fi: usize, depth: usize) -> (Shape, bool) {
        let t = unquote(t);
        let (base, args) = generic(t);
        let arg = |i: usize| args.get(i).copied().unwrap_or("Any");
        // `X | None`, `Union[X, None]`, `Optional[X]`
        let alternatives = split(t, '|');
        let parts: Vec<&str> = match base {
            _ if alternatives.len() > 1 => alternatives,
            "Union" => args.clone(),
            "Optional" => vec![arg(0), "None"],
            _ => Vec::new(),
        };
        if !parts.is_empty() {
            let some: Vec<&str> = parts.iter().map(|p| unquote(p)).filter(|p| *p != "None").collect();
            let mut nullable = some.len() < parts.len();
            let mut shapes = Vec::new();
            for p in some {
                let (shape, n) = self.annotation(p, fi, depth);
                nullable |= n;
                shapes.push(shape);
            }
            let shape = if shapes.len() == 1 { shapes.remove(0) } else { Shape::Union(shapes) };
            return (shape, nullable);
        }
        let shape = match base {
            "Mapped" | "Final" | "Required" | "NotRequired" | "ReadOnly" => return self.annotation(arg(0), fi, depth),
            "Annotated" => return self.annotation(arg(0), fi, depth),
            "Literal" => Shape::Enum(args.iter().map(|a| unquote(a).to_string()).collect()),
            "bool" | "StrictBool" => Shape::Boolean,
            "None" => Shape::Null,
            b if NUMBERS.contains(&b) => Shape::Number,
            b if STRINGS.contains(&b) => Shape::String,
            b if ARRAYS.contains(&b) => Shape::Array(Box::new(self.annotation(arg(0), fi, depth).0)),
            b if ANY.contains(&b) => Shape::Any,
            _ => self.named(t, fi, depth),
        };
        (shape, false)
    }

    /// A Django field or SQLAlchemy column call as JSON sees it, and whether it is nullable.
    fn column(&mut self, call: Node, fi: usize, depth: usize) -> Option<(Shape, bool)> {
        let src = self.ix.src(fi);
        let function = last(text(call.child_by_field_name("function")?, src));
        let positional: Vec<Node> = call
            .child_by_field_name("arguments")
            .map(named_children)
            .unwrap_or_default()
            .into_iter()
            .filter(|a| a.kind() != "keyword_argument")
            .collect();
        let flag = |k: &str| keyword(call, k, src).is_some_and(|v| text(v, src) == "True");
        let target =
            |me: &mut Self| positional.first().map(|t| string(*t, src).unwrap_or_else(|| text(*t, src).to_string())).map(|t| me.named(&t, fi, depth));
        let shape = match function {
            "ForeignKey" | "OneToOneField" => target(self)?,
            "ManyToManyField" => Shape::Array(Box::new(target(self)?)),
            "relationship" => {
                let to = target(self)?;
                if keyword(call, "uselist", src).is_some_and(|v| text(v, src) == "True") { Shape::Array(Box::new(to)) } else { to }
            }
            "JSONField" | "HStoreField" => Shape::Any,
            "ArrayField" => Shape::Array(Box::new(positional.first().and_then(|b| self.column(*b, fi, depth)).map(|s| s.0).unwrap_or(Shape::Any))),
            // SQLAlchemy: the type is the first positional argument after an optional column name.
            "Column" | "mapped_column" => {
                let ty = positional.iter().find(|a| a.kind() != "string")?;
                return Some((self.sql_type(*ty, fi, depth)?, flag("nullable")));
            }
            f if FIELD_STRINGS.contains(&f) => Shape::String,
            f if FIELD_NUMBERS.contains(&f) => Shape::Number,
            f if FIELD_BOOLEANS.contains(&f) => Shape::Boolean,
            _ => return None,
        };
        Some((shape, flag("null") || flag("nullable")))
    }

    /// A SQLAlchemy type (`String(50)`, `Enum(Status)`, `ARRAY(Integer)`, `ForeignKey(...)` is not one).
    fn sql_type(&mut self, ty: Node, fi: usize, depth: usize) -> Option<Shape> {
        let src = self.ix.src(fi);
        let (name, arg) = if ty.kind() == "call" {
            let first = ty.child_by_field_name("arguments").and_then(|a| named_children(a).into_iter().find(|x| x.kind() != "keyword_argument"));
            (last(text(ty.child_by_field_name("function")?, src)), first)
        } else {
            (last(text(ty, src)), None)
        };
        let shape = match name {
            "Enum" => match arg {
                Some(e) if e.kind() == "string" => Shape::Enum(
                    ty.child_by_field_name("arguments").map(named_children).unwrap_or_default().into_iter().filter_map(|s| string(s, src)).collect(),
                ),
                Some(e) => self.named(text(e, src), fi, depth),
                None => Shape::String,
            },
            "ARRAY" => Shape::Array(Box::new(arg.and_then(|a| self.sql_type(a, fi, depth)).unwrap_or(Shape::Any))),
            n if ANY.contains(&n) => Shape::Any,
            n if FIELD_STRINGS.contains(&n) => Shape::String,
            n if FIELD_NUMBERS.contains(&n) => Shape::Number,
            n if FIELD_BOOLEANS.contains(&n) => Shape::Boolean,
            _ => return None,
        };
        Some(shape)
    }

    /// The fields of a class: its project bases' first, then its own.
    fn fields(&mut self, ci: usize, depth: usize) -> Vec<Field> {
        let c = &self.ix.classes[ci];
        let (fi, body) = (c.fi, c.body);
        let src = self.ix.src(fi);
        let mut out: Vec<Field> = Vec::new();
        // Python looks a name up in the first base that has it, so earlier bases go last.
        for b in c.bases.clone().into_iter().rev() {
            if let Some(p) = self.ix.class(&b, fi).filter(|p| *p != ci && !self.ix.is_enum(*p, 0))
                && self.seen.insert(p)
            {
                for f in self.fields(p, depth) {
                    out.retain(|x| x.name != f.name);
                    out.push(f);
                }
                self.seen.remove(&p);
            }
        }
        for a in assignments(body) {
            let Some(name) = a.child_by_field_name("left").filter(|l| l.kind() == "identifier").map(|l| text(l, src)) else { continue };
            // Private names, class constants (`STATUS_NEW = "new"`) and Django's `objects` manager are not data.
            if name.starts_with('_') || name == "objects" || name.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit()) {
                continue;
            }
            let ty = a.child_by_field_name("type").map(|t| text(t, src));
            if ty.is_some_and(|t| generic(unquote(t)).0 == "ClassVar") {
                continue;
            }
            let right = a.child_by_field_name("right").filter(|r| r.kind() == "call");
            let found = match (ty, right) {
                // SQLAlchemy 2: `status: Mapped[str] = mapped_column(...)` adds `nullable=True`.
                (Some(t), r) => {
                    let (shape, nullable) = self.annotation(t, fi, depth);
                    let flagged = r.is_some_and(|r| keyword(r, "nullable", src).is_some_and(|v| text(v, src) == "True"));
                    Some((shape, nullable || flagged))
                }
                (None, Some(r)) => self.column(r, fi, depth),
                (None, None) => None,
            };
            let Some((shape, optional)) = found else { continue };
            out.retain(|f| f.name != name); // a subclass field hides its base's
            out.push(Field { name: name.to_string(), shape, optional });
        }
        out
    }
}

/// An annotation without the quotes of a forward reference (`"Order"`).
fn unquote(t: &str) -> &str {
    let t = t.trim();
    for q in ['"', '\''] {
        if t.len() >= 2 && t.starts_with(q) && t.ends_with(q) {
            return t[1..t.len() - 1].trim();
        }
    }
    t
}

/// `typing.Dict[str, list[int]]` → `Dict` and its arguments; only when the
/// bracket that opens after the name closes at the very end.
fn generic(t: &str) -> (&str, Vec<&str>) {
    let Some(open) = t.find('[') else { return (last(t), Vec::new()) };
    let mut depth = 0;
    let mut quote = None;
    for (i, c) in t.char_indices().skip_while(|(i, _)| *i < open) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '[') => depth += 1,
            (None, ']') => {
                depth -= 1;
                if depth == 0 {
                    if i + 1 != t.len() {
                        break;
                    }
                    return (last(t[..open].trim()), split(&t[open + 1..i], ','));
                }
            }
            _ => {}
        }
    }
    (last(t), Vec::new())
}

/// Split on a separator outside brackets and string literals.
fn split(s: &str, sep: char) -> Vec<&str> {
    let (mut depth, mut start, mut quote, mut out) = (0i32, 0, None, Vec::new());
    let mut escaped = false;
    for (i, c) in s.char_indices() {
        if let Some(q) = quote {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                c if c == q => quote = None,
                _ => {}
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '[' | '(' => depth += 1,
            ']' | ')' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(s[start..i].trim());
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out
}

/// Give each Python domain the shape of every class that holds it.
pub(super) fn attach(files: &[SourceFile], domains: &mut [Domain]) {
    if domains.is_empty() {
        return;
    }
    let ix = Index::new(files);
    for d in domains.iter_mut() {
        let mut done = HashSet::new();
        for h in d.holders.clone() {
            if done.len() >= 3 || !done.insert(h.owner.clone()) {
                continue;
            }
            let near = files.iter().position(|f| f.rel == h.location.file).unwrap_or(0);
            let Some(ci) = ix.class(&h.owner, near) else { continue };
            let mut builder = Builder { ix: &ix, seen: HashSet::from([ci]) };
            let mut fields = builder.fields(ci, 0);
            // A state kept in a plain string column takes only the machine's states.
            for f in fields.iter_mut().filter(|f| f.name == h.field && matches!(f.shape, Shape::String)) {
                f.shape = Shape::Enum(d.values.clone());
            }
            let shape = Shape::Object(fields);
            let decl = ix.classes[ci].body.parent().unwrap_or(ix.classes[ci].body);
            d.shapes.push(data_shape(&h.owner, loc(&files[ix.classes[ci].fi], decl), &shape, &h.field, &d.values));
        }
    }
}
