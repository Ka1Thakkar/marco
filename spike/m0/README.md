# M0 spike: state machines from TypeScript

Throwaway code that tests marco's core idea before the real engine is built. It runs fully offline: tree-sitter parsing only, no language servers, no network, no AI.

```sh
cargo run --release -- <repo-root>            # Markdown with Mermaid diagrams
cargo run --release -- <repo-root> --all      # also show value kinds
cargo run --release -- <repo-root> --json     # machine-readable
cargo test
```

## What it does

1. **Finds closed value sets:** Convex `v.union(v.literal(...))` validators (named or inline in `defineTable`), TypeScript string-literal unions (`type X = "a" | "b"`, `state: "a" | "b"`), and discriminated unions (`{ status: "a" } | { status: "b"; ... }`).
2. **Finds holders:** table fields and type properties that use them.
3. **Collects writes:** object-literal fields and `x.field = ...` assignments whose value is a literal of the set, a ternary of literals, or a call to a local function that returns literals. Dynamic values count only inside Convex `ctx.db.insert/patch/replace`, tied to the domain by the target table (`insert("t")`, `ctx.db.get(args.id)` with `v.id("t")`, `ctx.db.query("t")`) or by the `args` validator.
4. **Classifies writes:** create (insert, initializer, `useState(...)`), update (patch, assignment, `{ ...same, field }`, `setX(...)`, `set({...})`) or produce (a value returned or passed on).
5. **Finds the prior state:** enclosing `if`/ternary conditions and earlier `if (...) return/throw` statements in the same function that compare the field with a literal; `x.f === args.f` before a dynamic write means no self loop.
6. **Shows the state's structure:** for each holder, the shape of the value that holds the state (the Convex table's document, or the TS interface/type, following `extends`, `&` and referenced types) as example JSON in Markdown and as JSON Schema in `--json`. For discriminated unions it gives one example per state, because each state carries different fields (`open` has `libraryId`, `failed` has `error`). Nested fields that can take several shapes (`lastResult` in `SyncStatus`) list every shape, told apart by their discriminator, with the fields all shapes share printed once. Named types expand until they repeat, so only recursive types (`<Node, recursive>`) and library types stay unexpanded.
7. **Separates lifecycles from value kinds:** a set is a lifecycle if at least one update writes it; otherwise it is a kind or discriminator and is listed, not drawn.

## Results on the evaluation repos

About 2 seconds per repo (229 and 235 files), release build.

Checked by hand against the code:

| Repo | Machine | Spike output | Correct? |
|---|---|---|---|
| leaflogue | `importConflicts.status` | initial `pending` (importAnnotations); `pending -> accepted, kept` (resolveConflict), guard `conflict.status !== "pending"` throws | Yes, exact |
| leaflogue | `readingStatus` (books) | initial `unread` (createBook); `* -> *` with no self loop (setBookReadingStatus, guard `book.status === args.status` returns); sync and merge inserts | Yes; misses the update in `applySyncedBook` (patch target not resolvable without types) |
| leaflogue | `SyncStatus.state` (desktop) | initial `idle`/`off`; `* -> syncing` (run, guard `not inFlight`); `* -> idle/off` (run completion, configurationChanged) | Yes, but completion is really `syncing -> idle/off`; see "sequential writes" below |
| leaflogue | `Opening.state` (web) | initial `opening`; `* -> open`, `* -> failed` | Yes; again really `opening -> open/failed` |
| leaflogue | `libraryMembers.role` | initial `owner`; `editor, viewer -> owner` (provisionHostOwner, guard `role !== "owner"`) | Yes |
| libredex | `LibraryState.status` | four states from the discriminated union; initial `signed-out` (useState, context default); updates to all four | Yes |

Lifecycles found: 9 in leaflogue and 7 in libredex. The rest of the 94 and 105 value sets were correctly treated as kinds (entity types, providers, origins, roles). Remaining doubtful ones: `notes.origin` becomes `reader` when a note is edited, which is a real change, so it's reasonably listed.

Extra finding: `syncConflicts.status` declares `resolved` and `publicationReports.status` declares `reviewed`, but no code writes either value.

## What the spike taught us (input for M1)

- **Value kinds vs lifecycles is the first filter.** Without it, discriminators like `entityType` drown the real machines. "Is it ever updated after creation?" works well.
- **Types are needed for attribution.** Without types, a write of `{ state: "failed" }` matches every union that contains `failed` (`Opening.state` and `UpdateStatus.state`). The spike prefers a domain declared in the same file; M1 must use SCIP/tsserver types.
- **Sequential writes give the prior state.** Many TS machines set a state and later, in the same function or its promise callbacks, set the next one (`set(syncing)` then `set(idle)`). Treating the earlier write as the prior state of the later one would turn several `* -> x` edges into real transitions.
- **Patch targets need data flow.** `ctx.db.patch(existing._id, ...)` where `existing` comes from a helper function is invisible without following that helper; SCIP-based go-to-definition is enough for most cases.
- **Discriminated unions are a common state form** in React code and must be first-class.
- **"No write found" is useful but noisy:** values written through variables (`phase`) show up as unused. Only report it for sets with no dynamic writes, and say it is a hint.
- **State and data shapes belong together.** Showing the holder's structure next to the machine (and per-state fields for discriminated unions) answers "what does this look like in each state" without a separate view; M1's state machine view should embed the data shape.
- **Mocks and preview data** (leaflogue's preview bridge) add produce-only noise; M1 should let users mark such paths, and treat produce writes as secondary.
