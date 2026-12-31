//! gRPC in Java: classes that extend the base generated from a `.proto` file
//! (`class Cart extends CartServiceGrpc.CartServiceImplBase`), and calls
//! through a variable or field of one of its stub types
//! (`CartServiceGrpc.CartServiceBlockingStub`).

use std::collections::{BTreeSet, HashMap};

use tree_sitter::Node;

use super::domains::package_of;
use super::flow::{Class, DECLS, caller, fn_id, type_of};
use crate::grpc::{Protos, Service};
use crate::lang::Flow;
use crate::source::SourceFile;
use crate::syntax::{loc, one_line, text, walk};

/// The generated stub types, the longest ending first.
const STUBS: [&str; 5] = ["BlockingV2Stub", "BlockingStub", "FutureStub", "AsyncStub", "Stub"];

/// The service called `name`, by the package its `{name}Grpc` is of: the one the file imports it
/// from or writes before it, else its own or one it imports all of. Another product's generated
/// code can have the same name.
fn service<'p>(protos: &'p Protos, file: &SourceFile, name: &str) -> Option<&'p Service> {
    let outer = format!("{name}Grpc");
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let imports = file.text.lines().filter_map(|l| Some(l.strip_prefix("import ")?.trim_start().trim_start_matches("static ").trim()));
    let mut packages = BTreeSet::new();
    for (i, _) in file.text.match_indices(&outer).filter(|(i, _)| !file.text[i + outer.len()..].starts_with(word)) {
        let before = &file.text[..i];
        let start = before.rfind(|c: char| !word(c) && c != '.').map_or(0, |n| n + before[n..].chars().next().map_or(1, char::len_utf8));
        if let Some(package) = before[start..].strip_suffix('.').filter(|p| !p.is_empty()) {
            packages.insert(package.to_string());
        }
    }
    if packages.is_empty() {
        packages.insert(package_of(file));
        packages.extend(imports.filter_map(|l| l.trim_end_matches(';').trim_end().strip_suffix(".*")).map(String::from));
    }
    let mut found = packages.iter().filter_map(|p| protos.find_java(name, p));
    let first = found.next()?;
    found.all(|s| s.full() == first.full()).then_some(first)
}

pub(super) fn grpc(files: &[SourceFile], classes: &[Class], protos: &Protos, flow: &mut Flow) {
    if protos.is_empty() {
        return;
    }
    let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, c) in classes.iter().enumerate() {
        by_name.entry(c.name.as_str()).or_default().push(i);
    }
    for class in classes.iter().filter(|c| !c.interface && !c.name.ends_with("ImplBase")) {
        // The class, then the project's classes it extends.
        let mut family = vec![class];
        let mut i = 0;
        while i < family.len() && family.len() < 16 {
            for s in &family[i].supers {
                if let Some([one]) = by_name.get(s.as_str()).map(Vec::as_slice)
                    && !family.iter().any(|c| std::ptr::eq(*c, &classes[*one]))
                {
                    family.push(&classes[*one]);
                }
            }
            i += 1;
        }
        let bases = family.iter().flat_map(|c| c.supers.iter().map(|s| (c.file, s)));
        let services = bases.filter_map(|(file, s)| service(protos, &files[file], s.strip_suffix("ImplBase")?));
        // gRPC's own method takes an observer for the answers, or is one of a reactive
        // generator's; a helper can have its name.
        let answers = |m: &&Node, file: usize| {
            let end = m.child_by_field_name("body").map_or(m.end_byte(), |b| b.start_byte());
            let head = &files[file].text[m.start_byte()..end];
            ["StreamObserver", "Mono<", "Flux<", "Uni<", "Multi<", "Future<", "Promise<", "Single<", "Maybe<", "Flowable<"]
                .iter()
                .any(|t| head.contains(t))
        };
        for service in services.collect::<Vec<_>>() {
            for rpc in &service.rpcs {
                // The nearest class of the family that has the method.
                let found = family.iter().find_map(|c| {
                    let named = c.methods.iter().filter(|(name, _)| service.rpc(name).is_some_and(|r| r.name == rpc.name));
                    let mut named: Vec<_> = named.collect();
                    named.sort_by_key(|(name, _)| name.as_str());
                    named.into_iter().flat_map(|(_, m)| m).find(|m| answers(m, c.file)).map(|m| (c.file, *m))
                });
                let Some((file, m)) = found else { continue };
                let (id, name) = fn_id(&files[file], m);
                flow.function(&id, &name, loc(&files[file], m));
                flow.rpc(service, rpc, loc(&files[file], m), &id);
            }
        }
    }
    for (fi, file) in files.iter().enumerate().filter(|(_, f)| f.text.contains("Stub")) {
        let src = file.text.as_str();
        let own: HashMap<&str, usize> = classes.iter().enumerate().filter(|(_, c)| c.file == fi).map(|(i, c)| (c.name.as_str(), i)).collect();
        // The service a stub expression is of.
        let stub = |n: Node| -> Option<&Service> {
            let mut n = n;
            // `stub.withDeadlineAfter(..)` and the like give the stub again.
            while n.kind() == "method_invocation" {
                let name = text(n.child_by_field_name("name")?, src);
                let object = n.child_by_field_name("object")?;
                if name.starts_with("new") && name.ends_with("Stub") {
                    return service(protos, file, text(object, src).rsplit('.').next()?.strip_suffix("Grpc")?);
                }
                if !name.starts_with("with") {
                    return None;
                }
                n = object;
            }
            let name = match n.kind() {
                "identifier" => text(n, src),
                "field_access" if n.child_by_field_name("object").is_some_and(|o| o.kind() == "this") => text(n.child_by_field_name("field")?, src),
                _ => return None,
            };
            let mut cur = n.parent();
            let mut here = None;
            while let Some(p) = cur {
                if DECLS.contains(&p.kind()) {
                    here = p.child_by_field_name("name").and_then(|v| own.get(text(v, src)).copied());
                    break;
                }
                cur = p.parent();
            }
            let ty = type_of(name, n, src, here.map(|h| &classes[h]), &by_name, classes)?;
            if by_name.contains_key(ty.as_str()) {
                return None;
            }
            service(protos, file, STUBS.iter().find_map(|s| ty.strip_suffix(s))?)
        };
        let mut seen = BTreeSet::new();
        walk(file.tree_root(), &mut |n| {
            if n.kind() == "method_invocation"
                && let (Some(object), Some(method)) = (n.child_by_field_name("object"), n.child_by_field_name("name"))
                && protos.has(text(method, src))
                && let Some(service) = stub(object)
                && let Some(rpc) = service.rpc(text(method, src))
                && seen.insert(n.id())
                && let Some(from) = caller(file, n, flow)
            {
                flow.rpc_call(&from, service, rpc, loc(file, method), one_line(text(n, src), 100));
            }
        });
    }
}
