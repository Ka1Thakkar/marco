# marco

**See every piece of state in a codebase: what it can be, what changes it, and why.**

[![Quality](https://github.com/Ka1Thakkar/marco/actions/workflows/quality.yml/badge.svg)](https://github.com/Ka1Thakkar/marco/actions/workflows/quality.yml)
[![Release](https://img.shields.io/github/v/release/Ka1Thakkar/marco?include_prereleases&sort=semver)](https://github.com/Ka1Thakkar/marco/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue)](#license)

marco reads a codebase, or a folder of services, and draws the state machines
hidden in it: an order's `status`, a job's lifecycle, a form's `saving` flag. For
each one it shows the states, the code that moves between them, the guards on
each move, and the route, button, job or event that starts it. It runs fully
offline and never executes your code.

![marco reading its own source: the store's actions as a state machine, with the follow transition selected and its code below](docs/images/explore.png)

*marco, pointed at its own source. The store's `Action.type` is a state machine; `follow`, the code that opens Compare when an agent edits your project, is selected.*

Named after Marco Polo, who mapped the unknown. Call "Marco!" into a codebase and
every service answers "Polo!".

## Why

State bugs hide in the gaps between files. A status is declared in a schema, set
in an API handler, tested in a UI component and changed again by a cron job, and
no single file shows the whole lifecycle. That gets worse when much of the code is
written by agents, faster than anyone can read it.

marco puts the lifecycle back in one picture. Ask it which states exist, which
transitions are possible, where each one is written, and what a change to the
code did to them.

## Features

- **State machines from source.** States come from enums, string unions, `as
  const` arrays, Zod enums, database enum types and `CHECK` lists. Transitions
  come from the writes that change them, with prior states taken from the guards
  around each write.
- **Explore.** Pick a machine to see its diagram. Click a transition to read the
  exact lines that make it, with the guard and the confidence of each match.
  Selecting something lights its path and fades the rest; nothing is hidden.
- **Flow.** Follow a button, route, job or event through its calls to the writes
  it causes, across files and across the client–server boundary.
- **System map.** Services from docker-compose, Helm, Kubernetes manifests,
  Dockerfiles and package manifests, and the calls between them: HTTP requests matched to the endpoint
  another service serves, or whose URL at least names that service, paths an
  nginx or Apache configuration forwards, or a Kubernetes Ingress or Istio
  gateway lets in, services a Zuul gateway finds in its
  registry, gRPC calls through the `.proto` files, and events through their
  topic. Where none is found, a compose
  `links` entry between two services stands in. Pick an arrow to see each
  call's client code, handler and the config that filled in its URL. Passwords
  and tokens in a URL are masked in names, snippets and exports, and so are those
  written in a snippet's code. The code pane shows your files as they are.
  Databases (a compose, Helm or Kubernetes service running Postgres, MySQL, Redis, Mongo
  and the like) are drawn too, linked from the services whose settings name
  their host, with passwords masked. Turn on Infrastructure to add the config
  servers, service registries, message brokers and monitoring services run on. A
  folder with services but no state machines opens on its map.
- **Compare.** Diff the machines on any two Git refs, or a ref and your working
  tree. Added, removed and changed states and transitions are marked in place.
- **Data shapes.** The fields of the record that holds each state.
- **Export.** Markdown, Mermaid or JSON from the command line, for docs, reviews
  and CI.
- **Live.** The app watches the folder and updates as files change, so you can
  follow what an agent is doing to your state machines while it works.
- **Offline and fast.** A Rust engine built on tree-sitter that indexes files in
  parallel. Nothing leaves your machine.

| Flow: every path into `Action.type`, through `follow` | Compare: `main` against the working tree, where `refresh` is new |
| --- | --- |
| ![Flow view lighting the path from App through follow and reindex to Action.type](docs/images/flow.png) | ![Compare view with the new refresh action marked as added](docs/images/compare.png) |

## Install

Desktop installers for macOS, Windows and Linux, and CLI archives, are on
[GitHub Releases](https://github.com/Ka1Thakkar/marco/releases). See the
[installation guide](docs/install.md) for beta and stable channels and checksum
verification. The macOS app is ad-hoc signed but not notarized, and the Windows
installer is unsigned, so your OS may ask you to confirm the first launch.

From source (Rust stable, Node 24 and npm):

```sh
cargo install --path crates/marco-cli   # the `marco` command
```

## Quick start

The repository ships a small demo, [`examples/shop`](examples/shop): a Prisma
schema, an Express API that moves orders between states behind guards, and a
React page that calls it.

```sh
# Print every state machine as Markdown
marco export examples/shop

# Or as a Mermaid diagram
marco export examples/shop --format mermaid
```

```mermaid
stateDiagram-v2
    [*] --> pending: POST /api/orders
    pending --> paid: POST /api/orders/{id}/pay
    paid --> shipped: POST /api/orders/{id}/ship
    shipped --> delivered: POST /api/orders/{id}/deliver
    pending --> cancelled: POST /api/orders/{id}/cancel
    paid --> cancelled: POST /api/orders/{id}/cancel
    delivered --> refunded: POST /api/orders/{id}/refund
```

It also finds the page's own `saving` state (`idle → saving → idle | failed`).

To open it in the desktop app, build the UI once and run:

```sh
npm --prefix ui ci && npm --prefix ui run build
cargo run -p marco-app -- examples/shop
```

## Supported languages

| Language | States | Writes and guards | Entry points |
| --- | --- | --- | --- |
| TypeScript / JavaScript | string unions, enums, `as const`, Zod, React state, Convex, Prisma, TypeORM, Redux, Zustand, XState | assignments, ORM updates, setters, reducers | Express, Next.js, Remix, tRPC, Convex, Electron IPC, Tauri, client `fetch`, axios and Angular `HttpClient` calls, gRPC services and calls |
| Java | enums, `String` fields written from a closed set | assignments, repository `@Query` updates; JPA, Liquibase and Flyway defaults | Spring routes, event and message listeners, schedules, `RestTemplate`/`WebClient`/`RestClient`/Feign/Retrofit/OkHttp/`HttpRequest` client calls, Spring Data REST repositories, Elide models, Spring Cloud Gateway and Zuul routes, gRPC services and calls |
| Kotlin | enum classes, sealed types named as a state (`UiState`) | assignments, `copy(status = …)`, constructor calls, `MutableStateFlow`/`LiveData`/Compose state; `when`, `if`, `require`/`check`, early exits, and the same in functions that throw, return a `Left` or answer yes or no | Spring routes, Ktor routes (including `fun Route.x()` helpers, with the prefixes of the blocks that call them), `RestTemplate`/`WebClient`/Feign/Retrofit/OkHttp/`HttpRequest`/Ktor client calls |
| Python | enums, Django `TextChoices` and `choices`, `str` fields written from a closed set, LangGraph `StateGraph` | assignments, `objects.create`, queryset `.update()`, `if` and early-exit guards | FastAPI, Flask, Django, Celery tasks and schedules, `requests`/`httpx`/`aiohttp` client calls, gRPC services and calls, Kafka topics, Redis streams and pub/sub, SQS queues |
| Rust | enums and the fields they type | assignments, struct literals, `match`/`matches!`, early exits, Diesel filters, `sqlx::query!` | Rocket, Actix, Axum, cron |
| Go | named types with typed constants | assignments, composite literals, `if`/`switch`, early exits | gin, echo, chi, net/http, robfig/cron, gRPC services and calls |
| Zig | enums and the struct fields they type, file structs and generics included | assignments, struct initializers, `if`/`switch`, early exits, `assert` | http.zig, tokamak, zap; calls across `@import` |
| SQL (any language, and `.sql` files) | enum types, `CHECK` lists, defaults | `UPDATE … SET` and `INSERT` with their `WHERE` tests, including SQL built from strings, constants and helpers | the code that runs each statement |

More languages are planned before 1.0. Each language besides TypeScript
is one module implementing the `Language` trait in
[`crates/marco-engine/src/lang.rs`](crates/marco-engine/src/lang.rs).

## How it works

1. **Parse.** Every source file is parsed with tree-sitter. Nothing is compiled
   or run.
2. **Find state.** Each adapter finds state types (enums, unions, literal sets)
   and the fields they type.
3. **Find writes and guards.** Assignments, ORM calls and SQL statements that
   set those fields are resolved to a machine. Values are followed through
   locals, branches and callers; the conditions around each write give the
   state it leaves.
4. **Link triggers.** Routes, handlers, jobs and UI events are linked to the
   writes through resolved calls, including client HTTP calls to server
   routes.
5. **Link services.** docker-compose files, Helm charts, Kubernetes manifests, Dockerfiles
   and package manifests say what the services are and which folder each one's
   code is in. A compose service that only names an image joins the folder the
   image is built from, and a Kubernetes workload the service it deploys.
   A client URL read from the environment (`process.env.API_URL`,
   `os.getenv("API_URL")`, a pydantic settings field, a Spring
   `@Value("${orders.url}")` or `@ConfigurationProperties` getter) takes the
   value the calling service's compose `environment`, Helm values, Kubernetes
   `env` or ConfigMap, `.env` file
   or Spring `application.yml` sets (its own, or the one a Spring Cloud Config
   server in the repository hands it), and its host says which service is
   called. Spring properties follow Spring's own rules: an environment
   variable (`ORDERS_URL`) overrides the property, `${VAR:default}` inside a
   property is filled in, and `spring.application.name` is a host name, so a
   Feign client or `lb://` URL finds the service it names. A client injected
   from a `@Bean` method takes the base URL that method builds it with. A
   Spring Cloud Gateway or Zuul route is a route of the gateway that forwards
   to the service it names. The call is then matched only
   to that service's routes, and the link records where the value was set.
   A route several services declare (`GET /health`) is one endpoint per
   service.
6. **Build the graph.** The result is one graph of machines, states,
   transitions, data shapes and `writes`, `reads` and `calls` edges. Every
   inferred fact carries a confidence and the reason it was inferred.

Indexing is offline by default. `--types` (or `MARCO_TYPES=1`) also attributes
TypeScript writes with the compiler's own types: it runs
`@sourcegraph/scip-typescript` 0.4.0 through npx, which downloads it on first
use, and caches the result under `$TMPDIR/marco-scip`, keyed by Git HEAD, source
contents and configuration. A first run takes minutes on a mid-sized repo; cached
runs cost nothing extra. If the indexer fails or times out (300 seconds), marco
prints one line and falls back to syntax attribution.

## Command line

```sh
marco index [FOLDER] -o graph.json                 # the full graph as JSON
marco export [FOLDER] --format markdown|mermaid|json
marco export --graph graph.json --only OrderStatus # from a saved graph, one machine
marco export [FOLDER] --all                        # include value kinds, not just lifecycles
marco eval ...                                     # score against a golden, see docs/evaluation.md
marco schema                                       # JSON schema of the graph
```

Run `marco <command> --help` for every option.

## Desktop app

Open the app, or run `cargo run -p marco-app -- FOLDER` from source. Without a folder the app reopens the one it showed last. The project name in the
toolbar opens a switcher: folders indexed this session switch instantly, and
recent ones are listed below them.

The app watches the folder it shows and updates itself when a file it reads
changes, so edits by you or an agent appear without a click. It waits for edits
to pause for a second, keeps updates at least five seconds apart, and still
updates every ten seconds during edits that never pause. The view and selection
stay as they were.

With **Follow changes** on (Settings, on by default), an update that changes a
state machine opens Compare between the folder before the edits and now, and
goes to the newest change. Later updates add to the same comparison, so you see
everything an agent has changed since it started; switching back to Explore
starts afresh. The button beside the project name indexes again right away,
ahead of any waiting update.

| Shortcut | Action |
| --- | --- |
| `Mod+1` / `Mod+2` | Explore / Compare |
| `/` | Go to a machine or state |
| `Mod+O` | Open a folder |
| `Mod+Alt+O` | Switch project |
| `Mod+Alt+R` | Index the project again |
| `[` / `]` | Previous / next step or change |
| `Space` | Start, play or pause a flow |
| `Mod+B` / `Mod+J` | Show or hide the explorer / source |
| `F` | Hide or bring back every panel |
| `0` / `Shift+0` | Fit this machine / fit everything |
| `Shift+/` | All shortcuts |

`Mod` is Cmd on macOS and Ctrl elsewhere. Every shortcut can be rebound in
Settings (`Mod+,`). The recent list and shortcut changes live in
`config.json`: `$MARCO_CONFIG_FILE` if set, else
`$XDG_CONFIG_HOME/marco/config.json` or `~/.config/marco/config.json`, and
`%APPDATA%\marco\config.json` on Windows.

## Accuracy

marco is early. It is measured against hand-written goldens on private and public
repositories, scoring states, initial states, transitions and triggers for
precision and recall. The method, every baseline and the known gaps are in
[docs/evaluation.md](docs/evaluation.md). Every inferred transition in the app
shows its confidence and the reason behind it, so you can judge each one.

## Development

```sh
# Desktop app: build the bundled UI first.
npm --prefix ui ci
npm --prefix ui run build
cargo run -p marco-app -- FOLDER

# Command line
cargo run -p marco -- index FOLDER -o graph.json
cargo run -p marco -- export FOLDER --format mermaid
```

For live UI development, install the Tauri CLI and run from the app directory:

```sh
cargo install tauri-cli --version '=2.13.0' --locked
cd crates/marco-app
cargo tauri dev
```

Tauri starts Vite on port 1420. `npm --prefix ui run dev` also opens the UI alone,
which needs a stub Tauri bridge for workspace data.

Checks, as CI runs them:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
npm --prefix ui run typecheck && npm --prefix ui run lint && npm --prefix ui test
```

The built-page Chrome smoke test uses a fixture indexed by the Rust CLI:

```sh
cargo run -p marco -- index crates/marco-engine/tests/fixtures/convex-books -o /tmp/marco-fixture.json
npm --prefix ui exec playwright install chromium
npm --prefix ui run smoke -- /tmp/marco-fixture.json
```

Direct `cargo build -p marco-app` embeds the last `ui/dist` build, so rebuild the
UI first after changing it. `cargo tauri build` does that automatically. To build
an installable app locally:

```sh
cd crates/marco-app && cargo tauri build --bundles app
# target/release/bundle/macos/marco.app
```

Releases are described in [docs/releasing.md](docs/releasing.md).

## Contributing

Issues and pull requests are welcome. Good places to start:

- **A new language.** Implement `Language` in
  [`lang.rs`](crates/marco-engine/src/lang.rs) and register it in `LANGUAGES`;
  the core needs no changes. The Rust and Go adapters are compact examples.
- **A missed or wrong transition.** A small fixture under
  `crates/marco-engine/tests/fixtures` with the expected machine is the most
  useful bug report.
- **A golden for a public repository.** See
  [docs/evaluation.md](docs/evaluation.md#adding-or-updating-a-repository).

Please run the checks above before opening a pull request.

## Research basis and references

- **State-machine inference background:** [Mining Specifications](https://www.cs.purdue.edu/homes/xyzhang/spring07/Papers/p4-ammons.pdf) (Ammons, Bodik and Larus, POPL 2002) learns API protocol state machines from execution traces. Specification mining and the related idea of typestate inform marco's approach to recovering state-dependent behaviour. The current engine instead uses static analysis of state values, writes and guards; it does not implement the paper's trace-learning algorithm.
- **System-map evaluation:** [Comparison of Static Analysis Architecture Recovery Tools for Microservice Applications](https://arxiv.org/abs/2412.08352) (Schneider et al., 2024) compares recovered architecture against ground truth. marco's service, connection and endpoint recovery is scored on its dataset; see [the results](docs/evaluation.md#architecture-recovery-dataset-2026-12-22).

## Project windows

Use **File → New Window** (`Cmd/Ctrl+N`) for a fresh project picker, or **Open in New Window** beside a project in the switcher. Every window can switch projects independently. Windows on the same project share indexing and a file watcher; selections, diagrams, zoom and comparisons stay local to each window.

**Reopen closed window** (`Cmd/Ctrl+Shift+N`) restores its project in a fresh view. Enable **Restore windows at startup** to reopen project windows next time; this restores projects, not selections or window positions. Missing folders show an error and can be replaced through the folder picker. Index status shows the last successful refresh; errors offer retry.

The inspector's **Copy Mermaid with sources** copies Markdown for issues and reviews. Historical GitHub comparisons use commit-pinned source links; working-tree and non-GitHub sources use local VS Code links, which require the same checkout on the reader's machine.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in marco by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
