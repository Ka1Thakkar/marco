//! Expected output for small example apps in `tests/fixtures/`. Each fixture has
//! `expected.md` (the Markdown export with every machine) next to its code.
//! After an intended change, regenerate with `UPDATE_EXPECT=1 cargo test`.

use std::path::Path;

fn check(name: &str) {
    // Written with `/`, so the root the export prints is the same on Windows.
    let root = format!("tests/fixtures/{name}");
    let root = Path::new(&root);
    let graph = marco_engine::index_with_options(root, &marco_engine::IndexOptions { types: false }).unwrap();
    let actual = marco_engine::export::markdown(&graph, true);
    let path = root.join("expected.md");
    if std::env::var_os("UPDATE_EXPECT").is_some() {
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_default();
    if actual != expected {
        let first = actual.lines().zip(expected.lines()).position(|(a, e)| a != e).unwrap_or(0);
        panic!(
            "{name}: output differs from {} at line {} (run with UPDATE_EXPECT=1 to accept)\nexpected: {:?}\n  actual: {:?}",
            path.display(),
            first + 1,
            expected.lines().nth(first),
            actual.lines().nth(first)
        );
    }
}

#[test]
fn convex_books() {
    check("convex-books");
}

#[test]
fn react_store() {
    check("react-store");
}

#[test]
fn xstate_redux() {
    check("xstate-redux");
}

#[test]
fn http_clients() {
    check("http-clients");
}
