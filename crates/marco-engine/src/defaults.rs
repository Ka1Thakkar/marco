//! Column defaults as initial states. A field with a default (`@default(DRAFT)`,
//! `@Column({ default: "open" })`) starts in that state whenever a record is
//! created without it, so a create that leaves the field out is a transition
//! into the default.

use marco_graph::{Confidence, FromSource, WriteKind};

use crate::model::{Domain, Transition};
use crate::recognize::Facts;
use crate::source::SourceFile;
use crate::syntax::{loc, named_children, one_line, property_name, text, unwrap_expr};
use crate::writes::{context_table, trigger_name};

pub(crate) fn apply(files: &[SourceFile], facts: &Facts, domains: &mut [Domain]) {
    for d in domains.iter_mut() {
        let defaults: Vec<String> = d.holders.iter().filter_map(|h| h.default.clone()).filter(|v| d.values.contains(v)).collect();
        for v in defaults {
            if !d.initial.contains(&v) {
                d.initial.push(v);
            }
        }
    }

    // Only domains with a column default can gain a create transition.
    let with_default: Vec<usize> =
        (0..domains.len()).filter(|&i| !domains[i].explicit && domains[i].holders.iter().any(|h| h.default.is_some())).collect();
    if with_default.is_empty() {
        return;
    }
    let mut creates: Vec<_> = facts.writes().filter(|(_, _, ctx)| ctx.kind == WriteKind::Create).collect();
    creates.sort_by_key(|(file, range, _)| (*file, *range));
    for (fi, (a, b), ctx) in creates {
        let file = &files[fi];
        let src = file.text.as_str();
        let Some(table) = context_table(ctx, file, files) else { continue };
        let Some(doc) = file.tree_root().descendant_for_byte_range(a, b).map(unwrap_expr) else { continue };
        // Only an object literal shows every field it sets; a spread may set any.
        if doc.kind() != "object" {
            continue;
        }
        let members = named_children(doc);
        // A spread or a computed key may set any field.
        let computed = |m: &tree_sitter::Node| m.child_by_field_name("key").is_some_and(|k| k.kind() == "computed_property_name");
        if members.iter().any(|m| m.kind() == "spread_element" || computed(m)) {
            continue;
        }
        let fields: Vec<String> = members
            .iter()
            .filter_map(|m| match m.kind() {
                "pair" => m.child_by_field_name("key").map(|k| property_name(k, src)),
                "shorthand_property_identifier" => Some(text(*m, src).to_string()),
                _ => None,
            })
            .collect();
        // The whole create call, for the trigger and the code shown.
        let call = doc.parent().and_then(|args| args.parent()).filter(|c| c.kind() == "call_expression").unwrap_or(doc);
        // `const draft = repo.create({...})` names the record, not a wrapper
        // function: the trigger is the function around the declaration.
        let anchor = call.parent().filter(|p| p.kind() == "variable_declarator").and_then(|p| p.parent()).unwrap_or(call);
        for &di in &with_default {
            let d = &mut domains[di];
            let Some((field, value)) = d
                .holders
                .iter()
                .filter(|h| h.owner.eq_ignore_ascii_case(&table) && !fields.contains(&h.field))
                .find_map(|h| h.default.clone().filter(|v| d.values.contains(v)).map(|v| (h.field.clone(), v)))
            else {
                continue;
            };
            d.transitions.push(Transition {
                from: vec![],
                to: vec![value.clone()],
                initial: true,
                trigger: trigger_name(anchor, src, &facts.entries_for(fi)),
                owner: crate::syntax::owner_type(anchor, src),
                kind: WriteKind::Create,
                from_source: FromSource::None,
                guards: vec![],
                excludes_self_loop: false,
                event: None,
                write: loc(file, call),
                code: one_line(text(call, src), 100),
                confidence: Confidence::High,
                reason: Some(format!("creates a {table} without `{field}`, so the column default {value} applies")),
                rule: Some(ctx.rule.clone()),
            });
        }
    }
}
