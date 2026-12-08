# marco

An open-source tool that maps any codebase, or a folder of microservices, into state machines, data shapes and system diagrams, then lets you dive into the code that produces each piece of state.

Named after Marco Polo, who mapped the unknown. Call "Marco!" into a codebase and every service answers "Polo!".

Status: early. The engine indexes TypeScript (Convex, React, Redux, Zustand, XState) and infers state machines; Java and Python come next.

## Download

Desktop installers and CLI archives are available on [GitHub Releases](https://github.com/Ka1Thakkar/marco/releases). See [installation instructions](docs/install.md) for platform downloads, beta and stable channels, and checksum verification.

## Running

```sh
# Desktop app: opens FOLDER, or asks for one.
cargo run -p marco-app -- FOLDER

# Command line: index a folder, or export Markdown, Mermaid or JSON.
cargo run -p marco -- index FOLDER -o graph.json
cargo run -p marco -- export FOLDER --format mermaid
```

TypeScript attribution uses `@sourcegraph/scip-typescript` (pinned to 0.4.0)
when Node and npx are available. The first run may download the indexer into
npm's cache; marco never installs workspace dependencies. SCIP output is cached
under `$TMPDIR/marco-scip` using the root, Git HEAD, source contents and JSON
configuration. Installed dependency and ignored generated file contents are not
fingerprinted; clear the cache after changing those without a manifest or
source change. Indexer failures or a 300-second timeout print one line and fall
back to syntax attribution. Use `marco index FOLDER --no-types` or
`MARCO_NO_TYPES=1` for syntax-only, fully offline indexing. In-memory indexing
and fixture snapshot tests always run offline.

Compiler property symbols are matched to holder declaration locations, so
imports, renamed imports, type aliases and contextual object literals can be
attributed without owner-name guesses. Missing symbols (including `any` and
untyped setter APIs) retain the syntax tier. Types from dependencies without
local holder declarations cannot identify a machine.

To build an installable app locally, install the Tauri CLI once and bundle:

```sh
cargo install tauri-cli --locked
cd crates/marco-app && cargo tauri build --bundles app
# target/release/bundle/macos/marco.app
```

To put the CLI on your PATH from source: `cargo install --path crates/marco-cli`.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in marco by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
