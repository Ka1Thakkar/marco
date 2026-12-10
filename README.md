# marco

An open-source tool that maps any codebase, or a folder of microservices, into state machines, data shapes and system diagrams, then lets you dive into the code that produces each piece of state.

Named after Marco Polo, who mapped the unknown. Call "Marco!" into a codebase and every service answers "Polo!".

Status: early. The engine indexes TypeScript (Convex, Prisma, React, Redux, Zustand, XState; states declared as string unions, enums, `as const` arrays, Zod enums and objects, or React state variables) and Java (enums, the fields they type, `String` status fields written from a closed set of literals or constants, guarded writes and repository `@Query` UPDATEs, the data shape of the classes that hold them, initial states from JPA, Liquibase and Flyway; Spring routes, event and message listeners and schedules, linked through resolved calls to the writes), and infers state machines. Python (enums including Django `TextChoices`, Django fields with literal `choices`, `str` status fields written from a closed set, the fields that hold them, and their writes: assignments, dict entries, constructor and `objects.create` keywords, queryset `.update()`, `*Update` payloads; prior states from `if` and early-exit guards; the data shape of the classes that hold them; FastAPI, Flask and Django routes, Celery tasks and schedules, linked through resolved calls to the writes) is the second adapter. State machines kept only in raw SQL are read in every language and in `.sql` files: the SQL in strings is rendered back to text through interpolation, constants, helpers and callers, then `UPDATE … SET` and `INSERT` statements, their `WHERE` state tests and the CTEs that pick their rows give the transitions, and enum types, `CHECK` lists and defaults give the states; bind parameters take the literals and constants that the calls running each statement pass. Rust is the third adapter. It reads enums and the struct fields they type or are cast into (`as i32`), and their writes: assignments and struct literals. Values are followed through `let`, `if`/`match` arms and callers. Prior states come from `if`, `match`, `matches!`, early exits (`return`, `err!`, `bail!`) and Diesel filters. It also reads SQL in Rust strings and `sqlx::query!` macros, binding enum variants as sqlx stores them. Rocket, Actix and Axum routes and cron jobs are linked through resolved calls to the writes. Go is the fourth adapter. It reads named types with typed constants, the struct fields declared with them, and their writes: assignments and composite literals. Values are followed through locals and callers. Prior states come from `if`, `switch`, early exits, and the checks at call sites. gin, echo, chi and net/http routes and robfig/cron jobs are linked through resolved calls to the writes. Every popular language comes before 1.0. Each language besides TypeScript is an adapter: one module implementing `Language` in `crates/marco-engine/src/lang.rs`, registered in `LANGUAGES`.

## Download

Desktop installers and CLI archives are available on [GitHub Releases](https://github.com/Ka1Thakkar/marco/releases). See [installation instructions](docs/install.md) for platform downloads, beta and stable channels, and checksum verification.

## Running

```sh
# Desktop app: build the bundled UI first (Node 24 and npm required).
npm --prefix ui ci
npm --prefix ui run build
cargo run -p marco-app -- FOLDER

# Command line: index a folder, or export Markdown, Mermaid or JSON.
cargo run -p marco -- index FOLDER -o graph.json
cargo run -p marco -- export FOLDER --format mermaid
```

Without `FOLDER` the app reopens the folder it showed last. The project name in
the toolbar opens a switcher (`Mod+Alt+O`): folders indexed this session switch
instantly, and recent ones are listed below them. The button beside it
(`Mod+Alt+R`) indexes the project again to pick up edits. Both the recent list and
shortcut changes live in `~/.config/marco/config.json` (or
`$MARCO_CONFIG_FILE`).

Indexing is offline by default. `--types` (or `MARCO_TYPES=1`) also attributes
writes using TypeScript's own types: it runs `@sourcegraph/scip-typescript`
0.4.0 through npx, which downloads it on first use, and caches the result under
`$TMPDIR/marco-scip`, keyed by Git HEAD, source contents and configuration. A
first run takes minutes on a mid-sized repo; cached runs cost nothing extra. If
the indexer fails or times out (300 seconds), marco prints one line and falls
back to syntax attribution.

Besides the machines, the graph records how state moves through the code:
`writes` edges from the functions that change a state, `reads` edges from the
functions that test it (`x.status === "paid"`, `switch`, `[...].includes`), and
`calls` edges on any call path that leads to one of those. Reads are matched to
a machine the same way writes are, and carry the same confidence and reason.

For live UI development, install the Tauri CLI and run from the app directory:

```sh
cargo install tauri-cli --version '=2.13.0' --locked
cd crates/marco-app
cargo tauri dev
```

Tauri starts Vite on port 1420. `npm --prefix ui run dev` also opens the UI alone,
which needs a stub Tauri bridge for workspace data. UI checks are
`npm --prefix ui run typecheck`, `npm --prefix ui run lint`, and `npm --prefix ui test`.
The built-page Chrome smoke test uses a fixture indexed by the Rust CLI:

```sh
cargo run -p marco -- index crates/marco-engine/tests/fixtures/convex-books -o /tmp/marco-fixture.json
npm --prefix ui exec playwright install chromium
npm --prefix ui run smoke -- /tmp/marco-fixture.json
```

Direct `cargo build -p marco-app` embeds the last `ui/dist` build, so rebuild the UI
first after changing it. `cargo tauri build` does that automatically.

To build an installable app locally, install the Tauri CLI once and bundle:

```sh
cargo install tauri-cli --version '=2.13.0' --locked
cd crates/marco-app && cargo tauri build --bundles app
# target/release/bundle/macos/marco.app
```

To put the CLI on your PATH from source: `cargo install --path crates/marco-cli`.

## Research basis and references

- **State-machine inference background:** [Mining Specifications](https://www.cs.purdue.edu/homes/xyzhang/spring07/Papers/p4-ammons.pdf) (Ammons, Bodik and Larus, POPL 2002) learns API protocol state machines from execution traces. Specification mining and the related idea of typestate inform marco's approach to recovering state-dependent behaviour. The current engine instead uses static analysis of TypeScript state values, writes and guards; it does not implement the paper's trace-learning algorithm.
- **Planned system-map evaluation:** [Comparison of Static Analysis Architecture Recovery Tools for Microservice Applications](https://arxiv.org/abs/2412.08352) (Schneider et al., 2024) compares recovered architecture against ground truth. Its method and dataset are proposed benchmarks for marco's service and connection recovery; marco has not yet been evaluated on that dataset.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in marco by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
