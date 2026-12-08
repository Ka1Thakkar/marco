# marco

An open-source tool that maps any codebase, or a folder of microservices, into state machines, data shapes and system diagrams, then lets you dive into the code that produces each piece of state.

Named after Marco Polo, who mapped the unknown. Call "Marco!" into a codebase and every service answers "Polo!".

Status: early. The engine indexes TypeScript (Convex, React, Redux, Zustand, XState) and infers state machines; Java, Python and Rust come next, and every popular language before 1.0.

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

Indexing is offline by default. `--types` (or `MARCO_TYPES=1`) also attributes
writes using TypeScript's own types: it runs `@sourcegraph/scip-typescript`
0.4.0 through npx, which downloads it on first use, and caches the result under
`$TMPDIR/marco-scip`, keyed by Git HEAD, source contents and configuration. A
first run takes minutes on a mid-sized repo; cached runs cost nothing extra. If
the indexer fails or times out (300 seconds), marco prints one line and falls
back to syntax attribution.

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
