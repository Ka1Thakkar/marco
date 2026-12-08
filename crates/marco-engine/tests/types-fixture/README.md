Offline attribution fixture. `index.scip` was generated with:

```
npx --yes @sourcegraph/scip-typescript@0.4.0 index --cwd crates/marco-engine/tests/types-fixture --output index.scip --no-progress-bar
```

The index contains property references resolved by TypeScript, including renamed
imports, an alias, parameter shadowing, nested properties, contextual object
literals and UTF-16 columns after a non-BMP character. Job and Book share a
written value but have different domains. `any` intentionally retains syntax
attribution. Tests never invoke npm unless the ignored real-indexer test is run.
