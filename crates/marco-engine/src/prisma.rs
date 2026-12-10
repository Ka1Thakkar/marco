//! Prisma schemas (`*.prisma`): enums are state domains, and model fields
//! typed with an enum hold them. Prisma's schema language is line-based, so a
//! small reader is enough: block headers, one member or field per line.

use std::collections::HashMap;

use marco_graph::Location;

use crate::model::{Domain, Holder, Realm};

/// A schema file, kept as text; it is not TypeScript.
pub(crate) type SchemaFile = crate::source::TextFile;

struct Block<'a> {
    kind: &'a str,
    name: &'a str,
    line: usize,
    column: usize,
    /// Body lines with their 1-based line numbers, comments and attributes removed.
    body: Vec<(usize, usize, &'a str)>,
}

fn blocks(text: &str) -> Vec<Block<'_>> {
    let mut out = Vec::new();
    let mut current: Option<Block> = None;
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(block) = current.as_mut() {
            if line.starts_with('}') {
                out.push(current.take().unwrap());
            } else if !line.starts_with("@@") {
                let column = raw.len() - raw.trim_start().len() + 1;
                block.body.push((i + 1, column, line));
            }
            continue;
        }
        let mut words = line.split_whitespace();
        if let (Some(kind @ ("enum" | "model" | "view" | "type")), Some(name)) = (words.next(), words.next()) {
            let column = raw.len() - raw.trim_start().len() + 1;
            current = Some(Block { kind, name: name.trim_end_matches('{'), line: i + 1, column, body: Vec::new() });
        }
    }
    out
}

/// Enum members by enum name. Prisma Client exposes members under their own
/// names (`Status.PAID` is `"PAID"`), so the member is the value.
pub(crate) fn enums(schemas: &[SchemaFile]) -> HashMap<String, HashMap<String, String>> {
    let mut out = HashMap::new();
    for s in schemas {
        for b in blocks(&s.text).into_iter().filter(|b| b.kind == "enum") {
            let members = b.body.iter().filter_map(|(_, _, l)| l.split_whitespace().next()).map(|m| (m.to_string(), m.to_string())).collect();
            out.insert(b.name.to_string(), members);
        }
    }
    out
}

/// One domain per enum used by a model, holding every model field of that type.
pub(crate) fn domains(schemas: &[SchemaFile]) -> Vec<Domain> {
    let mut domains: Vec<Domain> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    let parsed: Vec<(&SchemaFile, Vec<Block>)> = schemas.iter().map(|s| (s, blocks(&s.text))).collect();
    for (s, blocks) in &parsed {
        for b in blocks.iter().filter(|b| b.kind == "enum") {
            let values: Vec<String> = b.body.iter().filter_map(|(_, _, l)| l.split_whitespace().next()).map(String::from).collect();
            if values.len() < 2 {
                continue;
            }
            let location = Location { file: s.rel.clone(), line: b.line, column: b.column };
            by_name.insert(b.name.to_string(), domains.len());
            domains.push(crate::domains::new_domain(b.name, Realm::Prisma, values, location));
        }
    }
    for (s, blocks) in &parsed {
        for b in blocks.iter().filter(|b| b.kind == "model" || b.kind == "type") {
            for (line, column, l) in &b.body {
                let mut words = l.split_whitespace();
                let (Some(field), Some(ty)) = (words.next(), words.next()) else { continue };
                // A list of states is not one state.
                if ty.ends_with("[]") {
                    continue;
                }
                if let Some(&idx) = by_name.get(ty.trim_end_matches('?')) {
                    // `status Status @default(DRAFT)`
                    let default = l.split("@default(").nth(1).and_then(|r| r.split(')').next()).map(|v| v.trim().to_string());
                    domains[idx].holders.push(Holder {
                        owner: b.name.to_string(),
                        field: field.to_string(),
                        location: Location { file: s.rel.clone(), line: *line, column: *column },
                        default,
                        local: false,
                    });
                }
            }
        }
    }
    domains.retain(|d| !d.holders.is_empty());
    domains
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enums_and_holders() {
        let text = r#"
            enum DocumentStatus {
              DRAFT
              PENDING // waiting for signers
              COMPLETED
              @@map("document_status")
            }
            model Document {
              id     Int            @id
              status DocumentStatus @default(DRAFT)
              past   DocumentStatus[]
            }
        "#;
        let schemas = [SchemaFile { rel: "prisma/schema.prisma".into(), text: text.into() }];
        let d = domains(&schemas);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].values, ["DRAFT", "PENDING", "COMPLETED"]);
        assert_eq!(d[0].holders.len(), 1);
        assert_eq!((d[0].holders[0].owner.as_str(), d[0].holders[0].field.as_str(), d[0].holders[0].location.line), ("Document", "status", 10));
        assert_eq!(enums(&schemas)["DocumentStatus"]["PENDING"], "PENDING");
        assert_eq!(d[0].holders[0].default.as_deref(), Some("DRAFT"));
    }
}
