//! String constants (`static final String ORDERS = "/orders"`, and every
//! field of an interface), so a route, topic or channel named by a constant
//! is followed. A value is a literal, a `+` of values, or another constant:
//! by name in its own class, through a static import, or as `Class.NAME`.
//! A name that could mean two different values is left unresolved.

use std::collections::HashMap;

use tree_sitter::Node;

use crate::source::SourceFile;
use crate::syntax::{named_children, text, walk};

pub(super) struct Constants<'t> {
    files: &'t [SourceFile],
    /// Class chain (`DataDictionary.Table.Order.Column`) → constant name → (file, initializer).
    by_class: HashMap<String, HashMap<String, Vec<(usize, Node<'t>)>>>,
}

const DECLS: [&str; 4] = ["class_declaration", "interface_declaration", "enum_declaration", "record_declaration"];

/// The classes a node sits in, outermost first (`["DataDictionary", "Table"]`).
pub(super) fn classes_of<'s>(n: Node, src: &'s str) -> Vec<&'s str> {
    let mut out = Vec::new();
    let mut cur = n.parent();
    while let Some(p) = cur {
        if DECLS.contains(&p.kind())
            && let Some(name) = p.child_by_field_name("name")
        {
            out.push(text(name, src));
        }
        cur = p.parent();
    }
    out.reverse();
    out
}

impl<'t> Constants<'t> {
    pub fn new(files: &'t [SourceFile]) -> Self {
        let mut by_class: HashMap<String, HashMap<String, Vec<(usize, Node<'t>)>>> = HashMap::new();
        for (fi, file) in files.iter().enumerate() {
            let src = file.text.as_str();
            walk(file.tree_root(), &mut |n| {
                if !matches!(n.kind(), "field_declaration" | "constant_declaration") {
                    return;
                }
                let in_interface = n.parent().and_then(|b| b.parent()).is_some_and(|d| d.kind() == "interface_declaration");
                let mods = named_children(n).into_iter().find(|c| c.kind() == "modifiers").map(|m| text(m, src)).unwrap_or("");
                if !(in_interface || n.kind() == "constant_declaration" || (mods.contains("static") && mods.contains("final"))) {
                    return;
                }
                if n.child_by_field_name("type").is_none_or(|t| text(t, src) != "String") {
                    return;
                }
                let chain = classes_of(n, src);
                if chain.is_empty() {
                    return;
                }
                let class = chain.join(".");
                for d in named_children(n).into_iter().filter(|d| d.kind() == "variable_declarator") {
                    if let (Some(name), Some(value)) = (d.child_by_field_name("name"), d.child_by_field_name("value")) {
                        by_class.entry(class.clone()).or_default().entry(text(name, src).into()).or_default().push((fi, value));
                    }
                }
            });
        }
        Constants { files, by_class }
    }

    pub fn source(&self, fi: usize) -> &'t str {
        self.files[fi].text.as_str()
    }

    /// The string `n` (in file `fi`) always is, if it can be known.
    pub fn value(&self, fi: usize, n: Node) -> Option<String> {
        self.eval(fi, n, 0)
    }

    fn eval(&self, fi: usize, n: Node, depth: usize) -> Option<String> {
        if depth > 8 {
            return None;
        }
        let src = self.files[fi].text.as_str();
        match n.kind() {
            "string_literal" => Some(text(n, src).trim_matches('"').to_string()),
            "parenthesized_expression" => named_children(n).first().and_then(|c| self.eval(fi, *c, depth + 1)),
            "binary_expression" if n.child_by_field_name("operator").is_some_and(|o| text(o, src) == "+") => {
                let l = self.eval(fi, n.child_by_field_name("left")?, depth + 1)?;
                let r = self.eval(fi, n.child_by_field_name("right")?, depth + 1)?;
                Some(l + &r)
            }
            "identifier" => {
                let name = text(n, src);
                // Its own class, then the classes around it, then a static import.
                let chain = classes_of(n, src);
                for i in (1..=chain.len()).rev() {
                    if let Some(v) = self.exact(&chain[..i].join("."), name, Some(fi), depth) {
                        return Some(v);
                    }
                }
                for imp in named_children(self.files[fi].tree_root()).into_iter().filter(|i| i.kind() == "import_declaration") {
                    let t = text(imp, src);
                    if !t.contains("static") {
                        continue;
                    }
                    let path = t.trim_start_matches("import").trim().trim_start_matches("static").trim().trim_end_matches(';').trim();
                    let mut parts = path.rsplit('.');
                    let (last, class) = (parts.next()?, parts.next()?);
                    if (last == name || last == "*")
                        && let Some(v) = self.lookup(class, name, depth)
                    {
                        return Some(v);
                    }
                }
                None
            }
            // `Paths.ORDERS`, `DataDictionary.Table.Order.Column.STATUS`
            "field_access" => {
                let object = n.child_by_field_name("object")?;
                let class: String = text(object, src).split_whitespace().collect();
                self.lookup(&class, text(n.child_by_field_name("field")?, src), depth)
            }
            _ => None,
        }
    }

    /// A constant of the class `class` names: written in full, or as the end
    /// of its chain (`Column` for `Table.Order.Column`). A package prefix
    /// (`com.shop.Paths`) is dropped. Chains that fit but disagree are unknown.
    fn lookup(&self, class: &str, name: &str, depth: usize) -> Option<String> {
        let class: Vec<&str> = class.split('.').skip_while(|s| s.starts_with(|c: char| c.is_ascii_lowercase())).collect();
        let class = class.join(".");
        let fits = |chain: &str| chain == class || chain.ends_with(&format!(".{class}"));
        let mut values: Vec<String> = self.by_class.keys().filter(|c| fits(c)).filter_map(|c| self.exact(c, name, None, depth)).collect();
        values.sort();
        values.dedup();
        match values.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        }
    }

    /// A constant of the class with this chain. `own` is the file of code inside
    /// the class: another class of that name elsewhere is not the one it means.
    fn exact(&self, class: &str, name: &str, own: Option<usize>, depth: usize) -> Option<String> {
        let found = self.by_class.get(class)?.get(name)?;
        let here = own.filter(|fi| found.iter().any(|(f, _)| f == fi));
        let mut values: Vec<String> =
            found.iter().filter(|(f, _)| here.is_none_or(|fi| fi == *f)).filter_map(|(f, v)| self.eval(*f, *v, depth + 1)).collect();
        values.sort();
        values.dedup();
        match values.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        }
    }
}
