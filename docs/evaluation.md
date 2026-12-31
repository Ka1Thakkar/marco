# Evaluating state-machine inference

The golden files in `eval/golden/` are hand-written expectations from source code,
not snapshots of marco output. They cover a selected set of machines; they do not
claim that every machine in each repository has been reviewed. Unlisted machines
are outside this benchmark and do not count as false positives.

## Running

These commands need local checkouts of the evaluation repositories:

```sh
cargo run -p marco -- eval eval/golden/leaflogue.yml /path/to/leaflogue
cargo run -p marco -- eval eval/golden/libredex.yml /path/to/libredex --json > scores.json
```

The command only reads the evaluation repository. It verifies HEAD against the
40-character golden commit and rejects tracked edits. For reproducible runs, use
a clean checkout containing no additional source files. Untracked/ignored files
are not covered by the revision check and can affect indexing if the engine reads
them. `--allow-revision-mismatch` permits exploratory runs on other revisions or
tracked edits; JSON still records the actual HEAD and `tracked_dirty` flag.

Default gates apply to the total micro average: state precision and recall 1.0,
transition precision 0.8 and recall 0.7. Override them with
`--min-state-precision`, `--min-state-recall`, `--min-transition-precision`, and
`--min-transition-recall`. Trigger gates default to zero; set
`--min-trigger-precision` and `--min-trigger-recall` to enforce them. Values are
fractions from 0 to 1, inclusive. Threshold failure exits nonzero **after** printing
the complete report. With `--json`, stdout is a JSON report even on threshold
failure; errors go to stderr. A malformed golden, git failure, or indexing failure
also exits nonzero, without a score report.

Normal `cargo test --workspace` never indexes these repositories. The CLI's unit
tests use synthetic graphs and validate the checked-in YAML, so they run in CI
without access to personal repositories. Real-repository evaluation is the explicit
command above, not an automatically running integration test.

## Golden format

```yaml
repo: example
commit: '0123456789012345678901234567890123456789'
notes: Explain the source boundary and unresolved questions.
machines:
  - name: Example.status
    states: [idle, active]
    initial: [idle]
    notes: Defined at src/example.ts:3; initial write at line 8.
    transitions:
      - from: []
        to: [idle]
        trigger: createExample
        write: {file: src/example.ts, line: 8}
      - from: [idle]
        to: [active]
        trigger: startExample
        write: {file: src/example.ts, line: 15}
```

Quote a numeric-only commit SHA to keep it a string. All fields other than `notes`
are required. Unknown fields, duplicate machine names, empty state domains,
unknown state references, and invalid source lines are rejected.

* Machine names match exactly. Where sets share a name, a golden can name the
  machine by its id without the `machine:` prefix (`zig:src.vsr.replica.Status`).
  A missing machine has no predicted facts and lowers recall. Multiple inferred machines with the same golden name are an error;
  silently choosing one could inflate accuracy.
* States score as sets of literal values. Initial states score separately, with
  their own precision/recall; they are diagnostic and have no default gate.
* Transitions score as unique `(from-set, to-set)` pairs **within one machine**.
  Ordering and repeated writes do not change counts. `[]` means no prior holder;
  `["*"]` is a distinct value meaning any/unknown state, never expanded to the
  enumerated domain. Both sides must match exactly; partial overlap gets no credit.
* A dynamic write whose possibilities can be read from a closed contract is
  expected to contain the entire literal set, rather than `"*"`. An engine unable
  to follow that contract therefore receives a miss and an extra.
* Triggers score as unique `(from-set, to-set, trigger)` triples, so an incorrect
  trigger cannot hide behind a correctly inferred transition. Locations are not
  part of either matching key. Trigger labels follow marco's entry/function naming,
  such as `internalMutation:createBook > handler`.
* `write.file` is relative to the evaluated root and `write.line` is one-based.
  They identify source evidence, not an exact-line matching requirement. The
  report retains every missed/extra write location even when scoring deduplicates
  its pair. Trigger misses/extras are also reported separately.
* Precision is matched/predicted, recall is matched/expected. An empty expected set
  has recall 1; no predictions have precision 1 only if no facts were expected,
  otherwise 0. Totals sum counts before division; they do not average percentages.

## Adding or updating a repository

1. Pick a commit and inspect its tracked source in a clean checkout. Read domain
   definitions, creation/default paths, updates, guards, and imported/vendored
   contracts. Do this before looking at predicted transitions.
2. Write one YAML in `eval/golden/`, with the full repository commit and exact
   machine names. List states, possible initial states, and writes with triggers
   and locations. Distinguish persisted transitions from immutable DTO construction.
   Record unclear boundaries in `notes` instead of inventing transitions.
3. Include representative missed behavior, not just syntax marco currently handles.
   Repeated equivalent pairs may retain several locations to document different
   triggers. A small curated set should not silently become a whole-repo claim.
4. Run `marco eval`, inspect missed/extra lists, and update the baseline below.
   Change goldens only when source review establishes a correction. Never accept
   inferred output as the golden simply to improve the score.

## Progress

Totals per engine change, same goldens and pinned commits. P is precision, R is recall.

| Engine change | leaflogue transitions P / R | libredex transitions P / R | leaflogue initial R | libredex initial R |
| --- | --- | --- | --- | --- |
| Baseline (`b60b7fa`) | 43.75% / 35.00% | 45.45% / 38.46% | 26.67% | 28.57% |
| Validated dynamic values list the domain's states | 62.50% / 50.00% | 72.73% / 61.54% | 66.67% | 71.43% |
| Shorthand properties write the `const` they name (2026-12-10) | 70.59% / 60.00% | 76.92% / 76.92% | 80.00% | 85.71% |

| Narrower argument validators, and `args.x ?? "fallback"` (2026-12-10) | 72.22% / 65.00% | 78.57% / 84.62% | 80.00% | 85.71% |
| A patch's table from a `Doc<"t">` parameter (2026-12-10) | 73.68% / 70.00% | 80.00% / 92.31% | 80.00% | 85.71% |
| A returned object literal is built, not moved (2026-12-16) | 84.21% / 80.00% | 85.71% / 92.31% | 93.33% | 85.71% |

The shorthand row comes from `{ role }` in an object written to the database. It names a local, so marco reads it as a write of that field. When the local is a `const` declared earlier in the same function (`const role = args.role ?? "owner"`), its initializer is the written value: the argument's validator plus the fallback. Triggers rise too: leaflogue from 54.55% / 48.00% to 60.00% / 60.00%, and libredex from 71.43% / 52.63% to 76.47% / 68.42%. The other goldens are unchanged.

The validator row has two parts:

* **Narrower validators.** An argument whose validator is a narrower union than the column now writes the validator's values. `noteOrigin: v.optional(v.union(v.literal("reader"), v.literal("import")))` writes `reader` or `import`, not every origin.
* **Fallbacks.** `args.noteOrigin ?? "reader"` adds its literal fallback to those values.

Triggers rise to 64.00% / 64.00% on leaflogue and 82.35% / 73.68% on libredex. The other goldens are unchanged.

**Typed patch targets.** `ctx.db.patch(current._id, ..)` where `current` is a parameter typed `Doc<"notes">` or `DocumentByName<DataModel, "notes">` now patches `notes`, as a `current` loaded by `ctx.db.query("notes")` in the same function already did. This finds `applySyncedNote`'s edit path. Triggers reach 65.38% / 68.00% on leaflogue and 83.33% / 78.95% on libredex.

**Returned object literals.** An object literal that a function returns, directly, from an arrow body or as a ternary branch, or assigns to a local declared in that function (`let change: SyncedChange; change = deleted ? { operation: "tombstone", … } : { operation: "upsert", … }`), is a value being built. It has no earlier value, so its fields are initial states (`[]`), not moves from whatever an earlier guard tested. Before this, leaflogue's `SyncOperation` read about 45 such literals in `resolveSyncedState`, `syncedChangeFromState` and `#resolveOutgoingChange` as `* → upsert` or `tombstone → tombstone`. An object passed to a call is unchanged: the callee may store it over an earlier value, as OpenCode's `SessionStatus.set(id, { type: "busy" })` does, and treating those as built too cut OpenCode's transitions from 66.67% / 80.00% to 20.00% / 20.00%. Leaflogue triggers rise to 73.08% / 76.00%; libredex triggers are unchanged. The two leaflogue extras left on `SyncOperation` are objects passed to `preserveSyncConflict`. libredex's rise is `createBook`'s returned response (`status: "unread" as const`): it was an extra `* → unread` and is now `[] → unread`. The golden excludes response projections, so this is not a correct find; it only collapses into the same pair as the insert just above it, the same trigger, which pairs are scored by. actual, medusa, trigger, opencode, pg-boss, customers-orders, ftgo, multi-framework-microservices, healthchecks, pgqueuer and wagtail are unchanged.

Public corpus baseline at `dc1ab60` (2026-12-09); details, pins and reproduction
commands are in [Public corpus baseline](#public-corpus-baseline-2026-12-09).

| Repository | Machines found / expected | Machines P / R | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- | --- | --- |
| actual | 1 / 2 | 100.00% / 50.00% | 100.00% / 50.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |
| medusa | 0 / 2 | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |
| trigger | 0 / 2 | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |
| opencode | 0 / 2 | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |

All six repositories after general detection (TS enums, `as const`, Zod objects and unions, Prisma schemas and Client writes, Prisma `where` filters as prior states, React state variables, seed files excluded, namespace-qualified names, value-only matches limited to code that can see the machine):

| Repository | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| leaflogue | 100.00% / 100.00% | 100.00% / 66.67% | 66.67% / 50.00% | 54.55% / 48.00% |
| libredex | 100.00% / 100.00% | 100.00% / 71.43% | 72.73% / 61.54% | 71.43% / 52.63% |
| actual | 100.00% / 100.00% | 100.00% / 100.00% | 85.71% / 75.00% | 33.33% / 75.00% |
| medusa | 100.00% / 100.00% | 100.00% / 50.00% | 100.00% / 60.00% | 100.00% / 60.00% |
| trigger | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 90.00% |
| opencode | 100.00% / 100.00% | 100.00% / 100.00% | 66.67% / 80.00% | 66.67% / 85.71% |

After column defaults become initial states (Prisma `@default`, decorator `default:` options such as TypeORM `@Column`, and creates that leave the field out), plus TypeORM repository writes (`orderRepo.create`, `orderRepo.update`), only medusa changes; the other five are identical:

| Repository | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| medusa | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 80.00% | 100.00% / 80.00% |

Flow slice 2 (links across layers) also changed trigger naming: a `const x = call(...)` names a function only when the call is given one (`mutation({ handler })`), and anonymous route handlers are named by their route (`POST /login`). Named that way, Actual's sync-server response bodies (`res.send({ status: "error" })`) showed up as separate false triggers on a component's `useState`, so a component's local state now changes only through its own setter. Actual's triggers go from 33.33% to 85.71% precision; the other five repositories are unchanged.

Java support (enums with two or more constants, the fields typed by them, and writes guarded by `switch`, `if` or an earlier early-exit) leaves the six TypeScript repositories unchanged. Two Java goldens were added, both scored at 100% on every metric:

| Repository | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| ftgo (`558dfc5`) | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |
| customers-orders (`894f2db`) | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |

These are small, well-structured codebases; they show the Java path works end to end, not that it generalises. Linking Spring routes, listeners and schedules through resolved calls to the writes (flow only) leaves all eight scores unchanged. So do routes and topics named by constants, routes kept apart per service in multi-module repositories, and initial states from Liquibase and Flyway column defaults. On Terrakube (`25af7600`, not a golden) the changelogs add one initial state, `Step.logStatus` = `UNKNOWN`, which source review confirms: the field has no initializer and the `log_status` column defaults to `UNKNOWN`. Migrations run in the order the database runs them: a Liquibase master changelog's includes as written, then other files by version, so a later default or `dropDefaultValue` wins. Java holders now carry a data shape (fields, superclass fields, record components); scores are unchanged.

A third Java golden, Terrakube (`25af7600`), covers three outbox state machines in a large Spring app (run trigger events, repo webhook deliveries, notification outbox). It was written from source review before marco's output was read. Its moves are what real Spring code does: creates via `setStatus` on a new entity, and every later move through Spring Data `@Modifying @Query` UPDATEs whose expected and new states are call arguments.

| Engine | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| before | 100.00% / 100.00% | 100.00% / 100.00% | 0.00% / 0.00% (0 of 18) | 0.00% / 0.00% (0 of 19) |
| after | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |

Two changes closed the gap. A setter's constant names its enum (`RepoWebhookDeliveryStatus.PENDING`), which picks one domain among several with a `status` field, and a set on an object the method just made is a create. Repository UPDATEs are read: the JPQL or SQL `SET field = :param` and `WHERE field = :param` (or `IN :list`) are bound to each call's arguments by `@Param` name or position; an argument that is a parameter of the calling method is followed to the callers of that method, matched by the receiver's declared type, so `recordResult(newStatus)` gets the three states its callers pass. The other eight goldens are unchanged. These rules were built after the golden showed the gap, so the score is not an independent test of them; the unscored Terrakube machines were reviewed by hand instead (`CliAuthSessionStatus` CODE_ISSUED→EXCHANGED, `JobStatus` queue/running→failed on heartbeat expiry, both confirmed in source). A guard held in a `List` constant (`ACTIVE_STATUSES`) is left as `*`. `JobStatus` and `VcsStatus` are not scored: each name is a Java enum and a TypeScript type, and a golden name must match one machine.

Many Spring services keep states in `String` columns rather than enums. A `String` field named like a state (`status`, `state`, `stage`, `phase`, or ending in one) is now a machine, `Owner.field`, when the code writes it from a closed set: string literals, String constants, `Enum.X.name()`, either side of a ternary, or a repository UPDATE (including `SET status = CASE WHEN … THEN 'A' ELSE 'B' END`) on the entity that owns it. Its states are the values written and tested. It is kept only with two or more values and at least one write that moves an existing object, so a DTO labelled once when built is not a machine. Two such machines were added to the Terrakube golden from source review before the change was built: `Content.status` (`pending` on create, `uploaded` after an early-exit check) and `Workspace.driftStatus` (`clean` or `drifted` through `updateDrift`). Terrakube stays at 100% on every metric (21 transitions) and the other eight goldens are unchanged.

The same change stops TypeScript writes from being matched against Java domains. Adapter domains are now added after TypeScript writes are collected, which removed seventeen `ui/*.tsx` writes on Terrakube that had been pinned to Java enums (`JobStatus`, `Category`, `VcsStatus` and others) because a UI object literal used the same field name and value. None was scored.

Python is the second adapter. Two Python goldens were written from source review before marco read any Python: healthchecks (`08c33eb8`, `Check.status`, a CharField with literal `choices`) and wagtail (`b88adbc6`, the moderation workflow's `WorkflowState.status` and `TaskState.status`, choices built from class constants). Machines from Django `choices` are named `Model.field` and their states are the stored values; enum machines are named after the enum and their states are member names.

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| healthchecks | 100.00% / 100.00% | 100.00% / 100.00% | 83.33% / 100.00% | 83.33% / 83.33% |
| wagtail | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |

The healthchecks gap is one write. `sendalerts` sets `down` with a queryset filtered by `exclude(status="down")`, so marco reports the prior states as `new`, `paused` or `up`. Only `up` reaches the write, because the function returns early unless `get_status()` computes `down`, and that takes reading `get_status`. On the first run, three more extras came from unsaved `Check` objects built only to render sample notifications. A new model instance (a class built on `Model`) now counts as a create only when the function stores it (`.save()`, `return`, or passing it to a call such as `session.add`). That rule was added after the golden showed the gap, so the score is not an independent test of it. The other nine goldens are unchanged.

On Netflix Dispatch (`dd2837e8`, not a golden), resolving classes through `from … import` and skipping Alembic revision snapshots were needed before `CaseStatus` and `IncidentStatus` appeared. Dispatch moves cases through Pydantic payloads; `CaseUpdate(status=...)` is read as an update, not a create, following the FastAPI `XCreate`/`XUpdate` naming convention.

Python `str` fields named like a state (`status`, `job_state`, …; annotated `str`, a `CharField`, or a `Column(String)`) follow the Java rule: a machine `Class.field` whose states are the literals and string constants written, kept only with two or more values and a write that moves an existing object. Because such a field accepts any word, a write reaches it only when the written object's class is known (`self`, a typed parameter, a local made from the class). Both Python goldens are unchanged by it.

Python flow links what starts a function to the writes it reaches: FastAPI and Flask route decorators under `APIRouter(prefix=)` or `Blueprint(url_prefix=)` and their `include_router`/`register_blueprint` mounts; Django `urlpatterns` from each root URLconf down through `include()` of modules and lists, with prefixes held in module-level strings and f-strings; Celery tasks, the `.delay`/`.apply_async`/`send_task` calls that queue them, and beat and APScheduler schedules; and calls resolved through `self`, imports, annotated parameters (`Depends()`, `X | None`), constructors, `X.objects` queries, `get_object_or_404` and background hand-offs such as `background_tasks.add_task`. Scores do not change, since the goldens score states and transitions. On healthchecks the ping routes now reach `Check.ping`, and on Dispatch 290 FastAPI routes resolve with their nested prefixes, six of which reach a state write, mostly through `add_task` hand-offs. Dispatch's own `@scheduler.add` jobs are not read.

Each Python class that holds a state now carries its data shape, as Java classes do: fields from annotations (dataclasses, Pydantic, SQLAlchemy `Mapped`), Django model fields and SQLAlchemy columns, with project base classes' fields first, foreign keys and nested classes expanded two levels, enums as their members and `Literal[...]` as its strings. A field is optional only when it says so (`Optional`, `| None`, `null=True`, `nullable=True`). A state kept in a plain string column shows the machine's states. SQLAlchemy `server_default=` now counts as an initial state when there is no `default=`. Alembic migrations are still not read: on Dispatch every status column has its default on the model, so they would add nothing there. Scores do not change.

When nothing else gives a receiver's class, Python flow falls back on naming: `workflow_state.cancel()` or `self.workflow_state.cancel()` calls `WorkflowState.cancel`, as a medium-confidence call. A local last bound to a literal or a builtin container (`data = {}`) is not named after a class, and an attribute counts only directly on `self` or `cls`. On wagtail this links the admin views to the workflow writes (19 calls).

Wagtail's page routes pick their view from a registry by name at run time: `page_viewset_registry.as_view("workflow_action")`. Three rules now follow such a route:

* A view given as `registry.as_view("key")` is resolved through a class's `{"key": self.key_view}` entry, then through the properties and class attributes that `self.key_view` reads, to a view class (`workflow_action_view_class = WorkflowActionView`). Entries on classes that start the registry's own class name win (`PageViewSet` for `PageViewSetRegistry()`). Only classes with a verb method or `dispatch` count.
* A base named through a module (`class WorkflowActionView(workflow.WorkflowAction)`) resolves through that module's import, so of two `WorkflowAction` classes the right one is chosen. Method lookup walks these resolved ancestors.
* Calling a property's result (`self.action_method()`) calls the methods the property hands back (`return ("submit", self.submit_action)`), through the properties it reads them from, at medium confidence.

On wagtail the page routes rise from 143 to 176. Four of them now reach the workflow writes, up from none: the page edit and create POSTs, through `form_valid`'s action methods, and the workflow action POST, through `Task.on_action`. Scores do not change. A client URL with an unknown base (`{?}/accounts/signup/`) was cut at the `?` of the placeholder when the query was stripped, so it matched no route or the root one; healthchecks' signup script now reaches its Django route. Scores do not change.

Some apps keep their states only in raw SQL. Two goldens cover this, written from source review before marco read any raw SQL: pg-boss (`392a82c0`, `job.state`, a Postgres enum written from TypeScript template strings) and pgqueuer (`1258f60f`, the queue and schedule tables' `status`, written from Python f-strings). Before this change marco found neither machine.

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| pg-boss | 100.00% / 100.00% | 100.00% / 50.00% | 83.33% / 83.33% | 84.62% / 84.62% |
| pgqueuer | 100.00% / 100.00% | 100.00% / 50.00% | 100.00% / 100.00% | 100.00% / 100.00% |

A new module (`sql/`) reads SQL in strings in any language and in `.sql` files.

**Rendering.** Each string is rendered back to SQL text, with a map from each character to where it came from. The renderer follows:

* interpolation and concatenation
* local and module bindings, constant objects (`JOB_STATES.active`) and class attributes
* a parameter's values from the callers in the same file
* same-file helper calls, inlined
* `str.format`, `sql.SQL`, and `.join` over a literal list
* CTE pieces handed side by side to a `*args` helper

What it cannot follow becomes a placeholder name (`{table}`). A table named by a placeholder is the one declared table that has that column.

**Variants.** A condition gives several renderings, at most 16. Each choice of each condition appears in at least one of them, and empty branches come first, so the first variant leaves out every optional clause.

**Reading the SQL.** The reader takes:

* `UPDATE … SET`, and `INSERT` (a creation)
* `DELETE … RETURNING` re-inserted into the same table, read as a move
* the prior state from the statement's `WHERE` (`=`, `IN`, `<>`, `= ANY(ARRAY[…])`, `OR`, and `<`/`>` in enum order)
* the CTEs that pick its rows, skipping aggregate and scalar subqueries

States come from the column's enum type, its `CHECK` list, and the values written and tested. A column counts when it is named like a state, typed by an enum or has a `CHECK` list. It becomes a machine only with two or more states and an update.

**Combining variants.** Priors are unioned across variants. A variant that is unnarrowed only because it reads rows from a source it does not define says nothing about the prior, so it is left out.

**Exclusions.** SQL in test, benchmark, example and tool paths is skipped. A column that a schema or model already declares keeps that machine.

**Golden changes.** pgqueuer's enqueue insert was added as a creation, since other goldens list creations. Source review of the first run's extras added three pg-boss entries:

* `sendScheduledJobs` and `insertRetryJob` creations
* `redriveConflictSet`, an update the golden had missed

**Remaining misses.** Both are values that reach the SQL as parameters or recordset fields from TypeScript callers (`'retry'`/`'failed'` in `manager.ts`, `'completed'` bridge rows), which value-level dataflow will cover. The initial misses are the same: `completed` in pg-boss, and pgqueuer's schedule default, which comes from a schema DSL.

**Other goldens.** The other eleven are unchanged. Leaflogue gains unscored SQL machines from its Postgres and SQLite stores, and its `notes.origin` stays the Convex machine. Indexing time rises by under 0.1 s on each corpus repository.

The TypeScript type tier (`--types`) does not change these scores: the golden machines are attributed correctly without it.

**Parameters.** A statement's bind parameters (`$1`, `?`, `%s`, `:name`, `%(name)s`) now take the values that the calls running it pass. marco follows the statement to those calls through four routes:

* passed as an argument (`executeSql(sql, [...])`)
* the receiver of a method, or the statement a `prepare(sql)` builds (`prepare(sql).run(...)`)
* stored in a variable that a later call uses, until the variable is assigned again
* returned from a function, which leads to that function's callers, up to three levels and 24 callers

A list argument binds `$1…$n` or `?`/`%s` in order. An object or dict binds by key. Other calls bind positional and keyword arguments; after a spread (`...rest`, `*args`) positions are unknown. A `<> $1` test whose callers pass several values excludes none of them.

A value counts when it renders to one word: a literal, or a module, class or enum string constant from anywhere in the project (constants that disagree are dropped). A value that is a parameter of the enclosing function is taken from that function's callers, one level up.

A bound value joins the written states. A `WHERE` test on a parameter becomes a prior state, bound separately for each call. A parameter left unresolved makes the write dynamic. Initial states still come only from literals, since an insert's bound value usually carries an existing record's state over.

pg-boss transitions rise from 83.33% / 83.33% to 91.67% / 91.67%, and triggers from 84.62% to 92.31%. `insertRetryJob` now writes `retry` or `failed`, and `moveJob` moves `active` and `created` to the states its callers pass. The remaining miss is `sendScheduledJobs`'s `completed`, which arrives inside a `json_to_recordset` payload. The other twelve goldens are unchanged. On medusa the SQL pass takes about 0.4 s.

### Rust: SQL in `sqlx` macros

Rust is the third adapter (`crates/marco-engine/src/rust/`). Its first slice reads SQL kept in Rust: string and raw string literals, and `sqlx::query!`-style macros, whose arguments are split at top-level commas. An argument like `TaskState::Failed as TaskState` binds the enum variant under the enum's `#[sqlx(rename_all = ...)]` (or `serde`) rule, through a `use ... as` alias when there is one. `#[cfg(test)]` modules and `#[test]` functions are skipped, as are `tests/`, `benches/`, `examples/` and `target/`.

The golden underway (`f00ebb18`, MIT/Apache-2.0) was written from source review before marco read any Rust. It has two machines, `task.state` and `activity_call.state`, both Postgres enums written from `sqlx::query!`. Before this change, marco found neither.

Three SQL rules came with it, and they apply to every language:

* A bind parameter in an order test (`state < $3`) binds as `=` and `<>` already did.
* `ALTER TYPE ... ADD VALUE 'x' AFTER 'y'` in a later migration places the value in the enum's order.
* An `INSERT` that leaves a state column out creates the row at the column default. It is located at its `INSERT` keyword, and is skipped when the table name could not be rendered.

| Golden | Transitions P / R | Triggers P / R |
| --- | --- | --- |
| underway | 100.00% / 100.00% | 100.00% / 100.00% |
| pg-boss | 100.00% / 92.31% | 94.12% / 94.12% |

The insert rule found four pg-boss creations the golden lacked, all inserts into `job` that name no state: the dead-letter copy in `failJobsBody`, `insertDeadLetterJob`, and the two redrive inserts. Each was checked in the source and added to the golden. It also matched two inserts that were not creations: a clock-table insert, whose table was a placeholder, and the flow insert, which names the state. Both stopped matching once inserts were located at their own keyword and placeholder tables were skipped. The other goldens are unchanged.

### SQL: recordset fields and tables declared in code

Two remaining misses closed:

* **Recordset fields.** pg-boss's `sendScheduledJobs` runs `insertJobs` with `{ text, values: [JSON.stringify(jobs)] }`, and the statement reads `json_to_recordset($1) AS j (state job_state, ...)`. A column of the recordset now binds to the field the caller's objects set: from an array literal, or pushed onto an array in the same function. A query config object runs the statement it carries, with `values` taken by position. A qualified column takes the recordset of that alias, or of a subquery around it that selects the column through (`(SELECT * FROM json_to_recordset(..) AS x (..)) j`). An unqualified one binds only when exactly one recordset declares it. Pushes count when they come before the serialization, including those in callbacks, unless the callback itself (not a function nested in it) declares its own array of that name. A field the objects never set keeps the statement's own fallback (`COALESCE(j.state, 'created')`). Values the caller sets on the records it builds also count as initial states. A plain parameter bound on insert still does not count, since it usually carries an existing record's state over.
* **Tables declared in code.** pgqueuer declares its tables with a schema DSL, `Table(name=TableName(settings.schedules_table), columns=(column("status", status, default=f"'queued'::{status}"), ...))`. A `Table(..)` call (this DSL, SQLAlchemy Core) now declares its columns and their defaults, under the last part of its name. The call must use a name imported from a module whose path mentions `sqlalchemy` or `schema`, so a UI library's `Table` does not count. A default counts only from the literal part of the string: in `f"'queued'::{status}"` the interpolation is the type, and `f"{pick('queued')}"` gives nothing. Every column counts, not just those with defaults. Otherwise the one table with a defaulted `status` would take every write whose table is a placeholder.

| Golden | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- |
| pg-boss | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |
| pgqueuer | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |

The other goldens are unchanged.

### Rust: enums, fields and writes

The second slice reads Rust code itself (`rust/domains.rs`).

* **Machines.** An enum with two or more variants is a candidate machine, named after the enum.
* **Holders.** A struct field holds the enum when its type names it (`state: State`, `Option<State>`). An integer column holds it when it is written with a variant (`self.status = Status::Done as i32`). The owner comes from `self` in an `impl`, a parameter's type, or the type a `let` builds (`Type { .. }`, `Type::find(..).await?`).
* **Writes.** An assignment to the field is an update. A struct literal that sets the field is a creation.
* **Values.** A written value is followed through:
  * casts, `Some(..)`, `if` and `match` arms
  * the last `let` and any later reassignment
  * a parameter's callers, matched as `Type::name` for an associated function and by name for a method (at most 24 callers)
* **Prior state.** It comes from:
  * the `if` and `match` around the write, read per state as true, false or unknown, with `==`, `!=`, `&&`, `||`, `!` and `matches!`
  * an earlier `if` whose block exits through `return`, `continue`, `break` or a macro that does not return (`err!`, `bail!`, `panic!`)
  * a Diesel `.filter(table::field.eq(x))` in the same function
* **Exclusions.** Test modules and `#[test]` functions are skipped.

The golden vaultwarden (`fa328d04`, AGPL-3.0) covers `EmergencyAccessStatus`, an `i32` column. Its creation value reaches `EmergencyAccess::new` through a parameter. Its guards exit through `err!`. The timeout job's move is bound through `update_access_status_and_save(from, to)` and a Diesel filter.

| Golden | Transitions P / R | Triggers P / R |
| --- | --- | --- |
| vaultwarden | 100.00% / 100.00% | 100.00% / 100.00% |

These rules were built with the golden's patterns in view, so the score is not an independent test of them.

The unscored `MembershipStatus` machine was reviewed by hand against the source:

* accept, reinvite and confirm match their `err!` guards.
* `send_invite` writes `Invited` or `Accepted`. The second value comes from a branch that reassigns `member_status`, which is why reassignments are followed.
* Revoke and restore encode the state by moving the integer by an offset (`status -= 128` when `status > Revoked`). They are now found: an order test (`<`, `<=`, `>`, `>=`) against a variant compares discriminants, unless an unsigned cast reorders negative ones. An offset of a literal or a `const` larger than the discriminants' span is an encoding: it lands on the variants beyond every prior state in its direction. A smaller one moves each prior state to the variant it reaches (`+= 1` from `A` to `B`), and an unknown size or prior gives `*`. So revoke moves `Invited`, `Accepted` and `Confirmed` to `Revoked`, and restore moves `Revoked` back to those three. The rule was written with this case in view. Goldens are unchanged.

Kind fields that are later changed (`TwoFactorType`, `DeviceType`) show as lifecycles, as Java and Python enums do. The other goldens are unchanged. Indexing vaultwarden takes about 2.5 s.

### Rust: routes, jobs and calls

The third slice (`rust/flow.rs`) links what starts a write to the function that makes it.

* **Routes.**
  * Rocket and Actix attribute routes (`#[post("/x/<id>")]`). The query part (`?<q>`) is dropped.
  * Rocket mounts: `.mount(prefix, ..)` gathers the handlers in `routes![..]`, following helper functions such as `api::routes()` and `routes.append(&mut x::routes())`, and `use .. as` re-exports. A prefix built as `[base, "/api"].concat()` keeps only its literal parts.
  * Axum `.route("/x", post(a).get(b))` under `.nest(..)`. This includes a nest around the function that builds the router.
  * Actix `web::scope`, `web::resource(..).route(web::post().to(h))` and `.route("/x", web::get().to(h))`.
* **Tauri commands.** `#[tauri::command]` functions are endpoints, read from the syntax tree, so commands in test code don't count. The TypeScript side links its `invoke` calls to whichever endpoints the adapters declare. Rust files are no longer scanned as text for this.
* **Jobs.** `Job::new(schedule, || ..)` (job_scheduler, tokio-cron-scheduler) is a schedule endpoint for each function its closure calls.
* **Calls.** Calls are resolved in this order:
  * a name in the same file
  * `module::name` by module path
  * `Type::name` and `Self::name` by `impl`
  * a method by its receiver's type (`self`, typed parameters, `let` bindings)
  * otherwise, the only function or method of that name, at medium confidence

  Calls that reach no write are pruned.

  A path that names an `impl` type declared in several modules resolves only when one of them is in the calling file. Re-export aliases are followed at most four deep.
* **Function ids.** A method's id names its type: `fn:{file}:{Type}.{name}`, taken from the enclosing class or `impl` in every language (`syntax::owner_type`, `lang::fn_id`). Two methods of one name in one file are then two nodes. Each exported transition carries its `function` id. Its `trigger`, which the goldens score, stays the bare name.

  Splitting these nodes removed false paths:
  * vaultwarden: `OrganizationApiKey::new` was merged with `Membership::new`, which writes `MembershipStatus`.
  * pgqueuer: several `run` methods were merged into one node, which made a fake cycle.
  * libredex: the private `#x` methods of many classes in a minified bundle were merged.

  The goldens are unchanged.

On vaultwarden, 9 entry points reach the `EmergencyAccessStatus` writes:

* 7 routes under `/api/emergency-access`, through the mount in `main.rs`
* the registration route
* the request-timeout job

The scored goldens are unchanged, since flow does not affect transitions.

### Links through wrappers

Apps rarely call `fetch`, Tauri's `invoke` or `ipcRenderer.invoke` directly. They wrap them, as in `const invoke = (command) => __TAURI__.core.invoke(command)` or ``const api = (path) => fetch(`/api${path}`)``. When the command, channel or URL comes from a parameter of the wrapper, each caller gives its own value, and the link is drawn from the caller.

* **Command and channel names.** These come from the literal each caller passes. Callers are followed through at most three wrappers, as in `load("open_workspace")`, then `invoke(command)`, then `__TAURI__.core.invoke(command)`.
* **URLs.** A URL binds the wrapper's parameter to a caller's value, but only when that value is fully known. The wrapper keeps its own reading for callers whose value is unknown.
* **Shared resolver.** All three go through one resolver, `CallIndex::passed`, so the next bridge only needs to name the argument.

tree-sitter-typescript reads `await f<T>(x)` as a call of `await f`, which hid typed, awaited calls such as `await invoke<Graph>("workspace")` or `await axios.get<T>(url)`. Callees are now read through `syntax::callee`, which looks through the `await`.

| Repository | Effect |
| --- | --- |
| marco | All 7 Tauri commands are linked from the UI, where none were before, and the UI reaches 88 Rust functions. A Tauri command declared inside a Rust test file is no longer counted. |
| trigger | 12 more requests. `GET {?}` and `{baseUrl}{path}` were replaced by per-caller routes such as `GET /resources/orgs/:organizationSlug/billing-usage`. |
| actual, opencode | Small changes of the same kind. |
| libredex | No change. |

The scored goldens are unchanged.

### meilisearch: a Rust golden from source review

meilisearch (`7269adc7`, MIT) is a larger Rust codebase with no hand-written rules behind it. Its golden covers the persisted task lifecycle, `Task.status` in `crates/index-scheduler`. It was written from source review before marco was run on the repository. The golden's notes list what it leaves out and why: the in-memory `Processing` overlay, the dump copy, and a response DTO that shares the enum.

Two features make it hard:

* **Two enums named `Status`.** The second is `network::Status`.
* **Cross-function priors.** Batches are built from the `Enqueued` status bitmap in one function and written in others, so most priors have no local guard.

Baseline:

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| meilisearch | 100.00% / 100.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |

Each creation evaluates to `*`, and most batch writes are not found.

**Grouped imports.** `resolve` picked between enums of one name by searching `use` text for `::Status`. A name inside a group (`use meilisearch_types::tasks::{Details, Status, Task};`) never matched. Use trees are now expanded into full paths and the names they bind, including `self` and `as`. Crate directories match their crate names: `crates/meilisearch-types/src/tasks/mod.rs` is `meilisearch_types::tasks`.

**Golden correction.** Source review of the first run's extras found one creation the golden lacked. Importing a dump (`register_dumped_task`) stores each task with the status it had in the dump. It was added as a creation in any state. The other extras were checked and stay out:

* the `Processing` overlay
* the dump copy
* the compaction response DTO
* the dump crate's in-memory format conversions

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| meilisearch | 100.00% / 100.00% | 25.00% / 100.00% | 25.00% / 40.00% | 21.05% / 28.57% |

Every write in the scope is now found, with the right target state. The misses are the priors: marco reads `*` where the batch's tasks came from the `Enqueued` bitmap in another function. The other goldens are unchanged.

### Go: typed constants, fields and writes

Go is the fourth adapter (`crates/marco-engine/src/go/`). A domain is a named type over a basic type (`type StatusValue string`, `type State int`) with two or more typed constants, `iota` runs included. String constants give their stored values; other constants give their names. A struct field declared with the type holds it. Writes are assignments to such a field and composite literals that set it (`Step{State: StatusPending}`, a creation). Tests, `vendor/` and `testdata/` are skipped.

* **Values.** A value can be a constant (bare or package-qualified), a conversion (`StatusValue("done")`), or a string literal of the type. It can also be a local: its last binding in a block around the write, plus every conditional binding after that. A parameter takes what each of its callers passes, up to 8 call sites.
* **Owners.** The struct is found from a method receiver, a parameter's type or a local's composite literal. A package qualifier must name the holder's package (`metadata.Pipeline` is not `model.Pipeline`). An unqualified name must be in the holder's directory. A struct of unknown type counts only when its field name is unique to one type and the value is one of that type's states.
* **Creations.** A field set on a value built in the same function, before anything is passed it, is part of building that value.
* **Priors.** A prior comes from the enclosing `if` (`==`, `!=`, `&&`, `||`, `!`), from an early-exit `if` before the write, or from `switch x.F { case A, B: }`. A switch whose `default` returns leaves the states of its cases that fall out. A check counts only when no write to the field comes before it in the function, so a prior is the state the value came in with. When the function has no check, it takes the checks around every call site, on the argument's field (`UpdateToStatusRunning(store, *pipeline)` under `if pipeline.Status == StatusPending`).

### Go: review fixes, routes and calls

Review of the first Go slice found six soundness faults, now fixed:

* **Shadowing.** A local or parameter now shadows a constant of its name.
* **Inner-block declarations.** A declaration in a block that does not enclose the write is another variable.
* **Closure assignments.** A local assigned inside a closure cannot be followed, so it gives `*`.
* **`fallthrough`.** A case that falls through brings its states into the next case.
* **`if` initializers.** A write in an `if` initializer comes before that `if`'s check.
* **Import resolution.** Types, constants, holders and callers are resolved through each file's imports. An aliased import counts as a caller, and a type of the same name in another package no longer hides the right one.

The flow slice (`go/flow.rs`) reads:

* gin and echo routes (`GET`) and chi routes (`Get`, `Method`), under `Group`/`Route` prefixes followed through the variables that hold them
* net/http routes (`HandleFunc`, `Handle`), including Go 1.22 `"POST /items/{id}"` patterns
* robfig/cron `AddFunc` jobs
* calls to functions of the same package, to `pkg.Func` through imports, and to methods of the receiver's type

A second review found five more faults, now fixed:

* **Root-package callers.** Imports resolve through the repository's `go.mod` files: a path under a module path names that module's directory, and any other path is another module. Without `go.mod`, a path ending in a directory names it. A call through an import that only shares the package's name then leaves the callee's callers unknown (`*`).
* **Route prefixes.** Prefixes follow only the binding in scope, so they ignore inner-block declarations and closure assignments. A router that a closure captures takes its prefix from the enclosing function, unless it is reassigned there. A route whose router has no single binding is left out. A non-literal group path, such as a configured root, adds nothing.
* **chi `Route` prefixes.** A `Route` prefix applies only to the closure's own router.
* **echo handlers.** Echo's handler is the argument after the path, and middleware follows it.
* **Local function values.** A local function value is not linked to the declaration of its name.

On woodpecker, 101 routes are found and 18 reach writes. They include pipeline create, restart, approve, decline and cancel. The goldens are unchanged.

### woodpecker: a Go golden from source review

woodpecker (`0ef63294`, Apache-2.0) is the first Go golden. It covers `model.StatusValue`, the one type behind `Pipeline.Status`, `Workflow.State` and `Step.State`. It was written from source review before marco was run on it. A prior state is the stored state of the row when the write runs, or none while the row is being built; the golden's notes list the callers each prior comes from.

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| woodpecker, first run | 100.00% / 100.00% | 100.00% / 33.33% | 23.53% / 16.67% | 12.90% / 13.33% |
| woodpecker | 100.00% / 100.00% | 100.00% / 66.67% | 50.00% / 54.17% | 48.28% / 46.67% |

The first run exposed three faults:

* `metadata.Pipeline{Status: ...}` was matched to `model.Pipeline`.
* `m.Curr.Status = s` in the CLI was matched by field name alone.
* `CalcStepStatus` lost its `switch` prior once a case wrote the field.

The fixes are the package, value and check-order rules above. The second run adds creations built in place, caller checks, caller values, and switches that return by default. The other goldens are unchanged.

The misses left need more:

* **Helper checks.** Workflows are checked by a helper (`checkWorkflowState`) that returns an error.
* **Merged status.** The status merged from children by `MergeStatusValues`.
* **Earlier steps.** Priors that come from earlier steps of `Create` and `Approve`.

`PipelineFilter.Status`, a query filter of the same type, is the one extra outside the three holders.

### Zig: enums, fields, writes, routes and calls

Zig is the fifth adapter (`crates/marco-engine/src/zig/`). A domain is an enum with two or more tags (`enum(u8)` and enums nested in structs included; the non-exhaustive `_` is not a tag). A struct field typed with it holds it, and so does a field at the top of a file, since a Zig file is a struct named after the file. A struct a generic returns (`return struct { const Replica = @This(); .. }`) takes its `@This()` alias as its name. Same-name enums resolve to the one declared in the nearest scope. Tests (`test` blocks, `test/`, `tests/`, `*_test.zig`, `*_tests.zig`) and build output are skipped.

* **Writes.** Field assignments, and struct initializers (`Job{ .. }`, or `.{ .. }` typed by its declaration or return type), which are creations.
* **Values.** A tag (`.done`, `State.done`), either arm of an `if`, the reachable arms of a `switch`, or a local: every binding of it before the write.
* **Owners.** From a parameter's or local's type, including `*Self` and `*@This()`. Otherwise by a field name unique to one enum, when the value is one of its tags.
* **Priors.** The enclosing `if`/`else` (`==`, `!=`, `and`, `or`, `!`), `switch` arms with `else`, early exits (`return`, `unreachable`, `break`, `continue`), and `assert(cond)` before the write. A write earlier in the same block is the prior instead. `f = switch (f) { .a => .b, .c => .d, else => unreachable }` gives one transition per arm that runs. Two structs of one name (`a/Job.zig`, `b/Job.zig`) each keep their own enum, and a receiver typed `*jobs.Job` resolves through the import.
* **Flow.** Routes of http.zig (`router.post("/path", handler, .{})`), tokamak and zap (`handle_func_unbound`), and calls between functions, resolved across files through `@import`.

### tigerbeetle: a Zig golden from source review

tigerbeetle (`3f5893b2`, Apache-2.0) covers the VSR replica's `Status` in `src/vsr/replica.zig`. It was written from source review before marco was run on it. Five `Status` enums share the name, so the golden names the machine by its id, `zig:src.vsr.replica.Status`; `marco eval` now matches a golden name against a machine's id as well.

The first run found only `LogPrefix.status`, a copy of the status into a log line. `Replica` is the anonymous struct `ReplicaType` returns, and every write's prior is an `assert(self.status == ...)`. Both are now read:

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| tigerbeetle | 100.00% / 100.00% | 100.00% / 100.00% | 83.33% / 100.00% | 83.33% / 100.00% |

The one extra is the `LogPrefix` copy, a creation of any state. The other goldens are unchanged.

### multi-framework-microservices: a mixed FastAPI and Express golden

multi-framework-microservices (`12d6e141`) has order and user services in FastAPI with SQLAlchemy, and a product service in Express with Mongoose. They talk over HTTP and RabbitMQ. The repository has no license file, so the golden records only state names, paths and lines. Its one state is the order service's `Order.status`, a plain `String(50)` column. The golden was written from source review before marco ran on it:

* `pending` is the model default and the Alembic `server_default`, but the only code that creates an order, `create_order`, writes `confirmed`. So `pending` is a state but not an initial one.
* `cancel_order` writes `cancelled` with no test of the prior state. It runs from the RabbitMQ consumer when the product service reports `stock_unavailable`.
* `GET /orders/cancel/{order_id}` only reads the order, so despite its name it is not a transition.

The first run found no machine. A `str` field becomes a state only with a write that moves an existing object, and here that object comes from `order = get_order_by_id(...)`, a project function annotated `-> Order`. marco now takes the class of a local from the return annotation of the function that made it: a module-level function in the same file, one imported by name, or one called through an imported module (`crud.get_order_by_id(...)`). The annotation can be the class, a quoted name, `Optional[...]` or `... | None`. A `list[Order]` or a union of two classes names none.

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| multi-framework-microservices | 100.00% / 100.00% | 50.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |

The extra initial state is the declared default `pending`, which no code path writes. healthchecks, pgqueuer and wagtail, the other Python goldens, score the same before and after.

### M1 exit check, 2026-12-16

M1 asks each of five goldens to reach the default gates (states 100%, transitions at least 80% precision and 70% recall). With returned object literals read as built values, all five pass:

| Golden | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| leaflogue | 100.00% / 100.00% | 100.00% / 93.33% | 84.21% / 80.00% | 73.08% / 76.00% |
| libredex | 100.00% / 100.00% | 100.00% / 85.71% | 85.71% / 92.31% | 83.33% / 78.95% |
| customers-orders | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |
| ftgo | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |
| multi-framework-microservices | 100.00% / 100.00% | 50.00% / 100.00% | 100.00% / 100.00% | 100.00% / 100.00% |
| All five, pooled | 100.00% / 100.00% | 96.88% / 91.18% | 91.53% / 91.53% | 86.11% / 86.11% |

Before that change leaflogue failed at 73.68% transition precision, so the rule was built after the golden showed the gap and is not an independent test of it. Leaflogue's misses left are `SyncStatus.state` writes across the desktop IPC boundary and `mapOutboxEntry`'s copy of a stored operation; its extras are two conflict records passed to `preserveSyncConflict`.

### Services and cross-service links through configuration, 2026-12-20

marco now reads docker-compose files, Helm charts (`Chart.yaml` and `values*.yaml`), Dockerfiles, `.env` files and package manifests, and adds a `service` node for each service, with the folder its code is in, the host names it answers to and the ports it publishes. Python `requests`, `httpx` and `aiohttp` calls are new client calls. A URL read from the environment becomes a placeholder (`{env:PRODUCT_URL}`) that the calling service's configuration fills in, and the host in the value picks the service whose routes the call is matched to. A localhost URL is matched by a published port, at Medium confidence.

These goldens score state machines, not links, so the scores are the check that nothing else moved: all 19 goldens give byte-identical reports before and after. The link changes, from indexing every evaluation checkout with both builds:

| Repository | Effect |
| --- | --- |
| multi-framework-microservices | The order service's `validate_product_stock` (Python, `requests.get(f"{PRODUCT_SERVICE_URL}/api/products/{id}")`) now reaches the product service's `GET /api/products/:id` (Express). The host `product_service` is the compose `container_name` of `product_app`. The Express routes were missing before: the router is mounted through CommonJS `require`, and its handlers are a required module's exports, which the call index cannot follow; a route on an Express app or router now stands without a handler. |
| trigger | 5 Remix forms and fetchers that post to a path both a layout and its `_index` route declare are now linked; two declarations of one route had counted as a tie. 2 calls now name the variable their URL comes from (`{env:SUPPORT_ASK_URL}`, `{env:WATCHDOG_API_URL}`) where they showed `{?}` or a parameter. |
| opencode | Nine Hono sub-routers each declare `GET /` (their mount prefixes are not resolved yet); they are now one endpoint in the `opencode` package, apart from `packages/function`'s `GET /`. |
| actual, wagtail, trigger | A URL that is only an unknown value (`fetch(url)` with `url` unknown) no longer matches a root route. These were Low-confidence guesses: 6 in actual, 6 in wagtail, 1 in trigger, and wagtail's two new Python calls to external APIs would have joined them. |
| customers-orders, ftgo | 14 and 36 services from compose files and Dockerfiles; no HTTP clients in these repositories. |
| the rest | No link changes. |

Indexing time is unchanged (trigger, the largest checkout, takes 17.6 to 18.4 seconds with either build). Java HTTP clients (`RestTemplate`, `RestClient`, `WebClient`, Feign) and Spring `application.yml` placeholders are next; the system map view will draw these services and the links between them. Accuracy against the 2024 architecture recovery dataset is measured below.

### Java HTTP clients and Spring configuration, 2026-12-21

Java client calls are now read: `RestTemplate` methods, the fluent `WebClient` and `RestClient` (`client.get().uri(...)`, with the base URL from `WebClient.create(url)`, `builder.baseUrl(url)` or `builder.rootUri(url)`), methods of `@FeignClient` and Retrofit interfaces, OkHttp `Request.Builder` chains, and `java.net.http.HttpRequest` builders. A client injected into a field or constructor parameter takes its base URL from the `@Bean` method that builds it: the only bean of its type, else the one its `@Qualifier`, then its name, names. A Retrofit interface takes the base URL of the `Retrofit` that `create(Api.class)` is called on. A URL may come from literals, `+`, constants, locals, fields set where declared or in a constructor, `String.format`, `UriComponentsBuilder` chains, `@Value("${orders.url}")` on a field or constructor parameter, a getter of a `@ConfigurationProperties` class, `System.getenv` and `environment.getProperty`. Spring `application*.yml` and `application*.properties` (outside test folders) are read as the properties of the service they are in. A property is filled in as Spring does it: an environment variable named by relaxed binding (`ORDER_DESTINATIONS_ORDERSERVICEURL` for `order.destinations.orderServiceUrl`) overrides it, and `${VAR:default}` inside it is filled from the service's environment or its default. `spring.application.name` is a host name of its service, so a Feign client named after it, or an `lb://` URL, finds it. Spring Cloud Gateway routes, from the Java DSL (`r.path("/orders/**").filters(f -> f.stripPrefix(1)).uri(url)`) and from `spring.cloud.gateway.routes` in configuration (shortcut predicates and filters: `Path`, `Method`, `StripPrefix`, `PrefixPath`, `SetPath`, `RewritePath`), are routes of the gateway, each with a request to the URL it forwards to. A route for one path can reach one route of the target service; a `/**` route reaches the service but no single route, since it forwards many paths. Code in the gateway's own service is not matched to the gateway's forwarding routes. A fluent call whose base URL is set somewhere not followed (a helper method, a bean that cannot be picked) keeps an unknown prefix, `{?}/oauth/token`, and so is Low confidence.

All 19 goldens give byte-identical reports before and after. From indexing every evaluation checkout with both builds:

| Repository | Effect |
| --- | --- |
| ftgo | The API gateway's `OrderServiceProxy.findOrderById` (`WebClient`, URL from `OrderDestinations.getOrderServiceUrl()`) now reaches `ftgo-order-service`'s `GET /orders/:orderId`, through `ORDER_DESTINATIONS_ORDERSERVICEURL` in `docker-compose.yml`. Its 7 gateway routes are endpoints of the gateway now, each forwarding to the service its `uri` property names: 3 reach a route (`POST /orders`, `POST /consumers`, `GET /orders` in the order history service), 4 reach their service only (`/orders/**`, or a path the service does not declare for that method). `ftgo-delivery-service` declares `spring.application.name=ftgo-order-service`, a copy of the order service's; a host two services answer to goes to the one whose own name it is. |
| customers-orders | The API gateway's two `WebClient` proxies now reach `GET /customers/:customerId` and `GET /orders/customer/:customerId`, matched by path at Medium confidence: the order URL's property is `http://${DOCKER_HOST_IP:localhost}:8081`, a port no compose service publishes, and the customer URL is a plain constructor parameter. Its 8 gateway routes are endpoints of the gateway; 6 reach a route of the customer or order service, and the two `/**` routes reach no single route. |
| terrakube | 47 new client calls. The executor's `JobVersionPinner` (`HttpRequest`, URL from `@Value("${io.terrakube.api.url}")`) reaches the API's `PUT /version/v1/organization/:organizationId/job/:jobId`. Two GitLab token requests with an unknown base (`{?}/oauth/token`) match the API's own `POST /oauth/token` at Low confidence. The rest call external APIs (the Terraform registry, GitHub, GitLab, Bitbucket, Azure DevOps, Slack, Teams) and stay unlinked. |
| the rest | No link changes. |

Indexing time is unchanged within run-to-run noise (opencode took 4.4 to 6.6 seconds with either build). Since then: gateway routes in the full YAML form (`name: Path` with `args`) are read; `RewritePath` targets are followed for the usual expressions (a literal prefix, then one group that takes the rest, put back by the replacement), and any other expression leaves the forwarded path unknown; and `@ConfigurationProperties` on a `@Bean` method binds the class it returns. None of the evaluation checkouts uses these forms, and every graph is unchanged by them. Kotlin (`.kt`) files are now read for HTTP endpoints and links: Spring and Ktor routes, including routes declared in `fun Route.x()` helpers, which take the prefixes of the `route(...)` blocks that call them, and the same clients as Java plus the Ktor client. There are no Kotlin files in the evaluation corpus. On two public Kotlin checkouts, spring-petclinic-kotlin indexes its 18 Spring routes, and kotlinconf-app's backend gives 19 Ktor routes, up from 1, and all but `/healthz` are declared in `Route` helpers. The linker also stopped matching a client path to a route when only unknown segments line up with the route's literal ones. That removes three wrong links in trigger.dev (for example `/resources{?}/deployments/activity` to `GET /unsubscribe/:userId/:token`), which are now unlinked, and changes no other graph or golden report.

Databases on the system map: a compose or Helm service whose image (or the image its Dockerfile builds `FROM`) is a known database engine is marked as one, and every service whose settings name its host gets a `persistsTo` link that lists those settings, with passwords masked. A compose `depends_on` on a database, with no setting naming it, gives a medium-confidence link. Across the evaluation checkouts this adds 33 links and changes nothing else; no golden report changes. ftgo's services reach `mysql` and `dynamodblocal` through `SPRING_DATASOURCE_URL` and the DynamoDB endpoint; trigger.dev's webapp reaches Postgres, ClickHouse, Redis and MinIO; multi-framework-microservices only names its databases through `depends_on`, so its two links are medium. Compose interpolation now also reads nested defaults (`${URL:-http://${USER:-default}@clickhouse}`), which ended trigger.dev's ClickHouse URL in a stray `}` before.

Python messaging and LangGraph: none of the evaluation checkouts use Kafka, SQS or LangGraph from Python, so none of their graphs or golden reports change. Checked by hand on four public projects instead. In react-agent and open_deep_research, all eight `StateGraph`s are read with the nodes and edges their source declares, `Command(goto=...)` and `Send` fan-outs included. In cosmicpython's code, the Redis channel it consumes and the one it publishes are both found; the publisher is handed in as a parameter, so that link is low confidence. confluent-kafka-python's examples mostly take their topic from the command line, which is not read, and give one topic. Redis streams and SQS are covered by tests only.

### Architecture recovery dataset, 2026-12-22

The system map is now scored on the dataset of Schneider et al., "Comparison of Static Analysis Architecture Recovery Tools for Microservice Applications" ([paper](https://arxiv.org/abs/2412.08352), [dataset](https://github.com/M3SOulu/SARbenchmarks) at 1b89944): 17 Java and Spring applications whose 182 components, 385 connections and 160 endpoints were listed by hand. Precision / recall / F1:

| | marco before | marco after | Code2DFD | MicroDepGraph (10 apps) | RAD (13 apps) |
| --- | --- | --- | --- | --- | --- |
| Components | 0.61 / 0.75 / 0.67 | 0.92 / 0.75 / 0.82 | 0.97 / 0.98 / 0.98 | 1.00 / 0.76 / 0.87 | |
| Connections | 0.93 / 0.06 / 0.12 | 0.96 / 0.11 / 0.20 | 0.95 / 0.83 / 0.89 | 0.98 / 0.51 / 0.67 | none found |
| between application services and databases only | 0.96 / 0.25 / 0.40 | 0.98 / 0.46 / 0.63 | | | |
| Endpoints | 0.98 / 0.77 / 0.86 | 0.87 / 0.84 / 0.85 | 0.87 / 0.54 / 0.66 | | 0.94 / 0.68 / 0.79 |

The other tools' scores are recomputed from the verdicts in the dataset. The paper's authors judged matches by hand; marco's were matched by a script, on names without case and separators plus six pairs set by hand. A service listed twice counts as wrong, a database link counts in either direction, and a gateway's wildcard routes are not scored as endpoints. "Before" is the state these fixes started from. They were chosen by reading this dataset's misses, so the "after" column is not an independent measurement.

What changed:

- A compose service that only names an image joins the folder the image is built from. A shared name alone is not enough (`temporalio/ui` is not built from `ui/`): the publisher's images must be called like two or more folders, or an image and its service both like one. This removes 44 of 47 duplicates.
- A Dockerfile in `docker/` or `src/main/docker/` belongs to the module around it. One at the root of a Maven or Gradle build of several modules is shared by them and is not a service.
- Zuul routes (`zuul.routes`) are routes of the gateway that forward to a service, like Spring Cloud Gateway's.
- Files a Spring Cloud Config server serves from its classpath (`search-locations: classpath:/shared`) are read as the properties of the service each is named after.
- Client URLs are followed through a method of the same class, with its arguments filled in, and through a local set in branches when only one branch gives a known URL. `RestOperations` and `OAuth2RestOperations` count as clients.
- `@RepositoryRestResource(path = "items")` declares the routes Spring Data REST serves.

Endpoint precision fell because of the last one: 18 of the 20 endpoints counted as wrong are item and search routes (`/items/{id}`, `/items/search/findByName`) that Spring Data REST serves and the ground truth does not list. The other two lack the service's context path (`/uaa/users`).

Of the 341 connections still missed, 292 involve a config server, a registry, monitoring, tracing or logs, a message broker, an external site or the "user", which the map does not draw. The other 49 are mostly gateways with no route marco reads (Zuul routing by registry name alone, Apache configuration), token checks against an auth server, and databases that no compose file declares.

All 19 goldens give identical reports before and after. Across the evaluation checkouts, services change in four: terrakube's API, executor, registry and UI and trigger.dev's webapp and supervisor are now one service each instead of two, actual's `docker` folder is no longer a service of its own, and woodpecker's is now the server at the root of the repository, which owns its endpoints.

### Infrastructure on the system map, 2026-12-22

A service that is a config server, a service registry, a message broker or monitoring (tracing, metrics, logs) is marked as one, from its image, its compose name, or a server library in its Maven or Gradle build file. The services that run on it get a `uses` edge. The map draws these only when Infrastructure is turned on. On the same dataset, precision / recall / F1:

| | without infrastructure | with it |
| --- | --- | --- |
| Connections | 0.96 / 0.11 / 0.20 | 0.96 / 0.62 / 0.75 |

Components, endpoints and connections between application services and databases do not change. As above, the rules were chosen by reading this dataset, so this is not an independent measurement, and a `uses` edge counts in either direction (the ground truth draws a config server towards its clients and a registry both ways).

Three kinds of evidence make the 207 edges found:

- A setting names its host (105, high confidence): `eureka.client.serviceUrl.defaultZone`, `KAFKA_BROKERS`, `OTEL_EXPORTER_OTLP_ENDPOINT`. A setting a config server hands to every service is ignored for one whose build file has client libraries marco knows but none for that product, unless marco knows no library for the product (Jaeger).
- The build file has the client library (87, medium): `spring-cloud-starter-config` with exactly one config server in the workspace, and no setting that turns it off. Maven and Gradle only.
- Compose `depends_on` or `links` (15, medium), when neither of the others applies.

Of the 11 edges counted as wrong, 7 are applications with the RabbitMQ bus library that the ground truth does not connect to RabbitMQ. Of the 147 still missed, 39 are between services and 30 involve the "user"; by application, 32 are in one whose compose file is in a `build` folder, which marco skips. Code2DFD still finds more connections (0.95 / 0.83 / 0.89). Also not read: Logback's `<destination>`, Prometheus scrape targets, Docker logging drivers, Hystrix dashboards and Turbine, and libraries inherited from a parent POM.

All 19 goldens give identical reports. In the evaluation checkouts no node or existing edge changes; `uses` edges are added in four: ftgo (Kafka, Zookeeper, Zipkin), multi-framework-microservices (RabbitMQ), terrakube (Jaeger) and trigger.dev (Grafana to Prometheus).

### Reverse proxies and ports on the system map, 2026-12-24

nginx (`proxy_pass`) and Apache (`ProxyPass`, `ProxyPassMatch`) configuration in `*.conf` and `*.conf.template` files is now read, with `upstream` and `balancer://` groups, `set` and `Define` variables, and `${NAME}` filled from the proxy's environment. Each proxy gets a `requests` edge to every service it forwards to, listing the paths.

* **Which service runs the file.** The compose service that mounts it into an nginx or Apache folder and runs that server, else the service around it whose own Dockerfile builds on the server: high confidence. Else the only compose service of the project that runs the server's image and mounts no configuration, or the only service that mounts the file though marco does not know its image: medium. If none does and the file forwards to a service in the workspace, the proxy becomes a service of its own, called `nginx` or `apache`, with medium-confidence links. If several could, nothing is linked. Such a proxy's files share their `upstream`s only within one configuration folder (`nginx.conf` with its `conf.d`, `sites-*` and the like).
* **Which service an address is.** One of the proxy's own compose project first; one of another project is medium confidence. So is a match by port.
* **Not linked.** `localhost` in a proxy that runs in a container without the host's network, which is the container itself; an address with a variable set per request, by a `map` or in an `if`; upstream servers marked `down`; and files under `docs`, `example*` or `sample*` folders that no service runs.
* **Ports.** A client URL whose unknown path follows the port with no slash (`http://localhost:11081{path}`) now keeps its port, so it reaches the service on that port. Before, the path was also taken to be `/`.

On the dataset above, precision / recall / F1:

| | before | after |
| --- | --- | --- |
| Connections | 0.96 / 0.62 / 0.75 | 0.96 / 0.63 / 0.76 |
| between application services and databases only | 0.98 / 0.46 / 0.63 | 0.98 / 0.52 / 0.68 |

Five of the 39 missing links between services are found, four by proxy rules and one by its port, and none is wrong. Three of them need a seventh name pair set by hand: marco calls the server `apache`, the ground truth `apache_server`. Without it they count as wrong. The rules were again chosen by reading this dataset's misses, so this is not an independent measurement.

All 19 goldens and 23 other graphs are identical, so nothing outside the dataset confirms the new links yet. The only other proxy rule in those checkouts, trigger.dev's, forwards to a port that is published in a compose file whose name (`services-compose.yml`) marco does not read, and stays unlinked. Not read: `fastcgi_pass`, `uwsgi_pass` and `grpc_pass`, Apache `RewriteRule ... [P]`, Traefik, Caddy, HAProxy and Kubernetes ingresses. Ingresses are read since 2026-12-31, see below.

### Feign clients that inherit their methods, 2026-12-24

`@FeignClient(name = "card-service") interface CardClient extends CardService {}` keeps the mappings in the interface it extends. A call to an inherited method is now a request to the client's own service, with the path the parent gives, in Java and Kotlin.

* **Which parent.** The interface the name means where it is written: by a full name, a named import, the file's own package, then a wildcard import. Of two copies, the client's module sees its own. An interface that is imported from outside the workspace is not looked for under its simple name.
* **Overrides and prefixes.** A method declared again with a mapping or a body replaces the inherited one, also when the parent's parameter is a type parameter. The path of the nearest `@RequestMapping` counts, the shared interface's before the client's; one interface's prefix is not used for another's methods.
* **Overloads.** Calls to a Feign or Retrofit method are told apart by their number of arguments, and in Kotlin by named and default ones. Before, a call was linked to the path of every method with that name. Types are not compared: of several methods that fit a call, one that takes exactly its arguments is read as the one meant, before one with default values or varargs.
* **Unreadable paths.** A mapping or client `path` that is not known (a constant declared outside the workspace) reaches the service but none of its routes. Before, the path was left out, which made the call look like one to the client's base URL.
* **Constants.** A Java constant used in its own class is read from its own file, also when another module has a class of the same name.

On the dataset above, precision / recall / F1:

| | before | after |
| --- | --- | --- |
| Connections | 0.96 / 0.63 / 0.76 | 0.96 / 0.64 / 0.76 |
| between application services and databases only | 0.98 / 0.52 / 0.68 | 0.98 / 0.54 / 0.70 |

Two more of the missing links between services are found, both in spring-netflix-oss-microservices, and none is wrong. As above, the gap was found by reading this dataset, and none of the other evaluation checkouts uses Feign. Not read: a controller that takes its routes from an interface it implements, which is often the same interface, so such a request reaches the service but no route. All 19 goldens and the 30 other graphs are identical.

### Compose links between services on the system map, 2026-12-25

A compose `links` entry from one application service to another is now a `requests` edge with medium confidence, when marco matches no call, event or proxy rule from the one to the other. `depends_on` between application services still draws nothing: it may only order their start, while a link is there for one container to reach the other. Databases and infrastructure keep the edges they had. A name only means a service whose compose file is in the same folder.

On the dataset above, precision / recall / F1:

| | before | after |
| --- | --- | --- |
| Connections | 0.96 / 0.64 / 0.76 | 0.95 / 0.65 / 0.77 |
| between application services and databases only | 0.98 / 0.54 / 0.70 | 0.93 / 0.58 / 0.72 |

Six more connections are found: four between services, and two from services to a Hystrix dashboard, which marco does not mark as monitoring. Three more count as wrong, all in spring-boot-microservices, where three web services link to the auth server. They are OAuth resource servers whose comments say they check tokens there (`userInfoUri`), so the links are likely right; the ground truth draws them from the auth server to the services, and a `requests` edge is only counted in its own direction.

All 19 goldens and the 30 other graphs are identical: none of those checkouts has a `links` entry, so nothing outside the dataset confirms these links. `links` is a legacy option that newer compose files seldom use. `external_links` are not read.

### Zuul gateways that route by registry on the system map, 2026-12-26

An application with `@EnableZuulProxy` gives every service in its registry a route by name, with nothing written about it. Such a gateway now gets a medium-confidence `requests` edge to each of them, showing the path (`/orders/**`).

* **Which services.** Those that use the same registry as the gateway, by a setting or a client library, have a name to register (`spring.application.name`, or `eureka.instance.appname` before it) and serve at least one HTTP endpoint. Not infrastructure, nor a service that does not register or whose registry client is off, nor one that names only a registry outside the workspace, nor one that sets such things on its command line.
* **Left out.** What `zuul.ignored-services` or `zuul.ignored-patterns` covers, in any profile or the environment. If a placeholder in them has no known value, the gateway is skipped.
* **Which gateways.** Only one whose configuration is all in the workspace, as far as marco can tell. A config server that reads a repository elsewhere, or Consul or another store of settings, may turn these routes off, so their clients are skipped. So is a gateway that gets Zuul settings on its command line, or in its Java options, or whose code, or shared code, uses a `RouteLocator`, `ServiceRouteMapper` or `ZuulProperties`. So is a gateway with routes of its own under `zuul.routes`: the registry's routes work there too, but the written ones say what it is for. In spring-cloud-netflix-example that avoids a link the ground truth does not have; this rule was chosen after seeing it.

On the dataset above, precision / recall / F1:

| | before | after |
| --- | --- | --- |
| Connections | 0.95 / 0.65 / 0.77 | 0.95 / 0.66 / 0.78 |
| between application services and databases only | 0.93 / 0.58 / 0.72 | 0.93 / 0.62 / 0.74 |

Three more links between services are found, all in one application (microservice), and none is wrong. The other gateways that rely on the registry get their configuration from a repository outside the workspace. No other evaluation checkout has a Zuul gateway, so nothing outside the dataset confirms this. Spring Cloud Gateway's `discovery.locator.enabled`, which does the same, is not read. Zuul settings in plain Kubernetes manifests are read since 2026-12-27, see below.

### Calls that name a service on the system map, 2026-12-27

A call whose URL names a service (`http://auth-service/uaa/users`, `lb://vets-service/**`) but fits none of the endpoints found there was only listed under its caller. It is now an arrow to that service, at medium confidence or lower, and the call says that no endpoint fits. Every value its URL can have must lead to that service, by name or by a localhost port that a setting gives: a port written in the code alone is not enough, and `stripe.com` is a site, not a service called `stripe`. A matched call beside it still makes the arrow sure. A compose `links` entry gives way to such a call as it does to a matched one.

* **On the dataset above**, the map draws 55 HTTP arrows instead of 41. The 14 new ones are in 5 of the 17 applications, and a compose link in a sixth is now the call itself. The ground truth has all 15. In piggymetrics none of the calls between services was drawn before, and now 7 are. The scores above do not change, as they already counted these calls.
* **Elsewhere**, in customers-orders, ftgo, multi-framework-microservices, terrakube, leaflogue and libredex, no arrow is new. Four gateway routes in ftgo join arrows that were there.

Most of the calls are gateway routes for every path of a service (`/orders/**`), which no single endpoint fits. In others the endpoint is missing or its path is read differently, so such an arrow may also point at an endpoint marco missed.

### Kubernetes manifests on the system map, 2026-12-27

Plain Kubernetes manifests are now read, next to Helm charts. A Deployment, StatefulSet, DaemonSet, ReplicaSet or Pod is joined to the service it deploys, which gets the environment of its main container and the names of the `Service` objects that select it. One that deploys nothing the workspace shows is a service of its own.

* **Which service.** The one called like the workload or its `Service`, also without an ending such as `-svc`, `-app` or `-service`; or one called like its image, when two or more images of that publisher are called like services here. Of several, the one whose files are nearest. A database or broker joins one of its kind only when it is named after it (`ftgo-mysql`, `mysql`), and never one of another kind or an application with its name.
* **Which project.** A name counts only within the project of the manifest: the folder above the first one that is about deploying (`blog/k8s/base` is of `blog`). So `blog/k8s` does not deploy the `api` of `shop`. An image whose publisher builds here counts across projects. A folder is about deploying when it is called so and nothing else (`ops`, `kubernetes-manifests`, not `infra-api`); under another name, such as `platform/k8s` beside `services/orders`, a workload whose image is called differently stays a service of its own. A host name in a manifest is first one of the same project. One host name in two namespaces is two services.
* **Which names.** A `Service` object that selects workloads with different names counts only when they are versions of it (`reviews-v1` and `reviews-v2` for `reviews`, not `shop-cart` and `shop-users` for `shop`), and only for workloads in the same folder, or in one beside it when both are named after what they hold (`deployments`, `services`).
* **Settings.** `env` values, `$(OTHER)` in them, and keys of a ConfigMap, found by the same rule for folders. The last one that sets a variable wins, and one taken from a secret hides the ConfigMap's value. Secrets are not read.

Twelve of the evaluation checkouts and public projects tried have manifests:

| Repository | Workloads that are new services | Effect |
| --- | --- | --- |
| ftgo | 2 | the CDC service and DynamoDB, with 5 links to databases and brokers; 18 links also show the manifest's setting |
| GoogleCloudPlatform/microservices-demo 097f332 | 2 | Redis, linked from the cart service, and a telemetry collector |
| FudanSELab/train-ticket 313886e | 19 | mostly logging and monitoring, 3 services whose code is not there, a second version of one that is, and 2 that older manifests in `old-docs` repeat; 1 link |
| piggymetrics, spring-petclinic-microservices | 1, 2 | 2 of these 3 are duplicates: Turbine and Eureka have another name in the manifests |
| instana/robot-shop 55292e2, piomin/sample-spring-microservices-kubernetes 4678085 | 1, 1 | no link |
| Springboot-Microservice, microservice, microservices-basics-spring-boot | 0 | only more names for their services |
| Azure-Samples/aks-store-demo 1d61b20, dockersamples/example-voting-app 63e9150 | 0 | no change: compose says the same |

Every name added to a service that was there was checked by hand, and none is wrong. The rules were written while reading these projects, so this is not an independent measurement. No link is lost. The golden reports of ftgo, customers-orders, terrakube and multi-framework-microservices are identical; the other goldens were not rerun. The dataset above gains no link and three services, of which two are the duplicates.

Not read: Helm templates, Ingress and Gateway routes, Jobs and CronJobs, settings that Kustomize generates, and a ConfigMap that holds a whole file such as `application.properties`. Ingress rules are read since 2026-12-31, see below.

### Kotlin: states, writes and guards, 2026-12-22

Kotlin files gave endpoints and HTTP links only. Their enum classes, and sealed types named as a state (`...State`, `...Status`, `...Stage`, `...Phase`), are now state domains.

* **Holders.** A property of a class or of its primary constructor, typed with the enum or shown to hold it by its initializer. `MutableStateFlow`, `MutableLiveData` and Compose's `mutableStateOf` are opened up. Names resolve through enclosing classes, imports with aliases, the package and star imports.
* **Writes.** An assignment, a `copy(status = ...)`, a new value for an observable (`_state.value = ...`, `_state.update { ... }`) and a constructor call, which creates. A value is followed through `if`, `when`, a `val` (also `val (who, next) = when ...`) and a parameter: the calls of its function, at most 24 calls and two functions deep. A method's calls count when the receiver's type is declared and fits. Branches of a `when` that start from different states are separate transitions.
* **Priors.** The `when` or `if` around the write, and `require`, `check` and early exits before it. The test may be a property or function of the class or enum (`if (!order.isOpen) return`), `in setOf(...)`, or in the function that passes the state. It must read the object that is written. A negative test leaves the enum's other states.
* **Changes in between.** The last value a function wrote to the same object replaces the tests before it, so `_state.value = Loading` followed by `_state.value = Failed(e)` is `Loading -> Failed`. A change marco cannot follow (a write in one branch, an unknown value, a call of a function that writes the state) ends the search, and the prior state is unknown. So does a lambda that runs later, such as a click handler or `launch`, and a loop that writes the state.

There is no Kotlin golden yet, so there is no precision or recall figure. Seven public checkouts were run instead:

| Repository | Commit | Lifecycles | Their updates | With a prior state |
| --- | --- | --- | --- | --- |
| navikt/tiltakspenger-saksbehandling-api | 629e85b | 3 | 58 | 45 |
| ministryofjustice/hmpps-approved-premises-api | 86570b9 | 5 | 19 | 3 |
| navikt/familie-ef-sak | 9b4dc31 | 3 | 7 | 2 |
| spinnaker/keel | d839175 | 1 | 8 | 0 |
| android/nowinandroid, kotlinconf-app, spring-petclinic-kotlin | 2982e63 for the first | 0 | 0 | 0 |

The 50 prior states were compared with the source and none was wrong. The rules were written while reading these repositories, so this is not an independent measurement.

Not read yet: `String` fields that hold a state, repository `@Query` updates, column defaults from migrations, an enum declared in Java and used from Kotlin (or the reverse), and a state returned by another function. Guards kept in other functions are read since 2026-12-24, see below.

All 19 goldens and the 19 other evaluation graphs are identical before and after.

### Kotlin: calls between functions, 2026-12-23

Calls between Kotlin functions are now followed, so an endpoint leads to the writes and requests behind it.

* **By the receiver's type.** A call resolves where the code states what it is called on: a declared type, a constructor call, what a function returns, an element of a `List<Order>` or an `Either`, the `it` or `this` of a scope function, or a type check (`when (x) { is Paid -> ... }`, `if (x !is Paid) return`). A class gives its own function or the one it inherits, and for an `open` one its overrides too; an interface gives the classes that implement it. Extension functions count when they are in scope and extend that type, and the one for the nearest type wins. A check, or a cast before the call (`(x as Paid).close()`), stops counting when the variable is given a new value, and a value that comes from several branches is one of the classes they give, or of no known type if one of them is not known. A `var` can hold more than the object it starts with.
* **Without a receiver.** Local functions first, then the objects that are `this` there (also in a lambda a function declares with a receiver, `Order.() -> Unit`), then the imports and the package. A companion or a nested class has no object of the class around it.
* **Also.** Function references (`::pay`, `order::ship`), `invoke`, and constructors and `init` blocks. Overloads are told apart by the number, names and known types of the arguments: a parameter does not take a wider type than its own, and the overload with the narrower one is meant, also when the class it extends has it. When the types leave several possible, all of them are kept as medium. An override counts also where the call leaves out an argument whose default only the overridden function states. Each Ktor route is a handler of its own instead of the function that declares them all.
* **Names.** A function is named with everything it is declared in: nested classes, the function around a local one, and the type an extension function extends (`Order.markPaid`). Two `object : Handler { }` in one function are numbered. Functions of one name in a file no longer share a node, except overloads, and an extension named like a member of a class in the same file. Function names in Kotlin state machines follow; their states and transitions do not change.
* **Confidence.** High when the type or the scope settles it. Medium when one of two or three functions may run, or when an object whose type is not stated, or that extends a class of another library, may have the function itself, or when the only function that fits takes a narrower type than the argument is known to have. A call that more than three functions fit is left out, or for an `open` function kept to the one the type names. Nothing is matched by name alone.

| Repository | Endpoints | Lead to a write, before | after | Lead to a request, after | Calls, high / medium |
| --- | --- | --- | --- | --- | --- |
| hmpps-approved-premises-api | 215 | 7 | 154 | 151 | 1147 / 6 |
| familie-ef-sak | 193 | 1 | 93 | 159 | 1023 / 3 |
| keel | 59 | 0 | 30 | 17 | 416 / 37 |
| tiltakspenger-saksbehandling-api | 5 | 0 | 4 | 0 | 1028 / 92 |
| Total | 472 | 8 | 281 | 327 | 3614 / 138 |

Only calls that lead to a write or a request are kept. In kotlinconf-app 44 calls are found but no endpoint reaches a write, and spring-petclinic-kotlin and nowinandroid have none. Requests are reached so often because most endpoints look up the user or check access through another service.

A sample of 35 calls (25 high, 10 medium), and the 39 that the second round of fixes added, were compared with the source line of each call and none was wrong. Three reviews with small made-up cases did find wrong links in earlier versions, most of them marked high: variables that are reassigned, branches of different types, shadowed names, overloads, `super` in a lambda and functions of one name. Those are fixed and most are covered by tests, and the endpoint counts came out the same. In the repositories, the second round corrected 3 links and found the 39, most of them overrides of a function with a default argument; the third changed no link there. The endpoints that do not lead to a write were not reviewed one by one, so how many calls are missed is not known. As above, the rules were written while reading these repositories.

Not read yet: a call of a function whose name a local value of unknown type also has; what `this` is in a lambda given to another library's function, except the usual ones (`apply`, `with`, `buildList`); a write to a property two or more steps away (`cart.order.status = PAID`), and an `object` whose whole body is on one line, which the grammar does not parse as one. Neither of the last two is used for a state in these repositories.

All 19 golden reports and the graphs of the 23 checkouts in other languages are identical before and after, and repeated runs give the same Kotlin graphs.

### Kotlin: guards in other functions, 2026-12-24

A write often has its check in another function. That function is now read, so the write gets its prior state.

* **Which functions.** One that throws (`validate(order)`), one that returns an Arrow error (`order.canPay(user).onLeft { return it.left() }`, `.getOrElse { throw ... }`, `if (...isLeft()) return`), a project's own `require` (`failIf(order.isPaid) { ... }`, also behind another one), and one that answers yes or no, with or without arguments.
* **How.** The states the object may be in are found at each way out of the function that is not a failure, and put together. One way out that says nothing of the state leaves the prior state unknown. So does a call that may mean two functions of which one says nothing, one that may not run (`validator?.validate(order)`), an error value that is dropped or only logged, and a guard that writes the state itself. The function is found as for the calls between functions, and only a certain one counts. Guards are followed three functions deep.
* **Enum flags.** `enum class Status(val open: Boolean) { NEW(true), DONE(false) }`: `status.open` is read from the entries.
* A property and a function of one name (`failed` and `failed()`) are now two members.

Updates of lifecycles with a prior state, before and after:

| Repository | Updates | Before | After |
| --- | --- | --- | --- |
| navikt/tiltakspenger-saksbehandling-api | 58 | 45 | 52 |
| ministryofjustice/hmpps-approved-premises-api | 19 | 3 | 3 |
| navikt/familie-ef-sak | 7 | 2 | 3 |
| spinnaker/keel | 8 | 0 | 1 |

All changed updates were compared with the source and none was wrong. Three reviews with small made-up files did find wrong prior states, and a crash on functions that ask each other. They are fixed, and the main ones are now tests; the table did not change. As before, the rules were written while reading these repositories. Most of the 33 updates still without a prior state are not checked in the source: they test another property (`resultat`, `confirmation`) or nothing.

The other gaps listed on 2026-12-22 were counted in the four backends first. None has a write two or more steps away (`cart.order.status = PAID`) or a Java enum. Their `String` properties named as a state are in classes that carry data and are never assigned. SQL that sets a state to a literal was already read. These gaps are still open, but closing them would change nothing here.

Known to be wrong: a companion object that extends a class of another library may inherit the function that a call in it names, but one of the project with that name is taken.

Not read yet: a guard whose allowed states depend on its arguments (`canUpdate(whenReady = true)`), one that returns the object it checked (`when (val r = validate(id)) { is Success -> r.value; else -> return r }`), Arrow's `either { ensure(...) }`, `Result`, and rows chosen by a query for their state.

All 19 golden reports and the graphs of the 23 checkouts in other languages are identical before and after, and repeated runs give the same Kotlin graphs.

### Angular HttpClient calls, 2026-12-27

Calls through Angular's `HttpClient` (`this.http.post(...)`) are now read as requests, next to `fetch` and axios.

* **Which calls.** Those whose receiver is typed `HttpClient` from `@angular/common/http`, or is `inject(HttpClient)`: a constructor parameter, a field, a member of a class that is extended, a parameter or a local. `this.cache.get(...)` on a `Map` is not one. `request("GET", url)`, `new HttpRequest(...)` and `jsonp` count too.
* **The URL.** Put together from class members and getters, constants, enums, `environment` files and short functions, through imports and re-exports. An import by an alias (`@env/environment`) is matched to the nearest file whose path ends so, and the call is medium at most. A variable that only gets a query added keeps its path; any other change makes it unknown, and so does a class that extends this one and declares the member again. The method of a service that passes on its parameter (`get(path) { return this.http.get(base + path) }`) is read at its callers.
* **Matching to a route.** This part holds for every language. An unknown value right after the last word is a query (`/books{query}` is `/books`). An unknown base may end with the slash (`{root}api/books`). `/books/{id}` is `/books/:id` sooner than `/books/latest`. An unknown value on a word of the route next to a word on a parameter of it (`/customers/{id}/edges` for `/customers/devices/:name`) is no longer a match, and neither is a part of a word that differs.

| Repository | Requests before | after | Of them Angular | Linked to a declared route |
| --- | --- | --- | --- | --- |
| thingsboard/thingsboard 5b2d31e9 | 740 | 1566 | 826 | 771 |
| jhipster/jhipster-sample-app cd6f935 | 0 | 40 | 40 | 33 |
| spring-petclinic/spring-petclinic-angular ca185ae | 7 | 45 | 38 | 0, the backend is not in the repository |
| gothinkster/angular-realworld-example-app a7a19c5 | 0 | 18 | 18 | 0, the backend is not in the repository |

The links where a fixed word met a route parameter, or an unknown value met a fixed word, were listed and checked, as they are the likeliest to be wrong. That found 4 wrong links in thingsboard, which the rules above now prevent. One doubtful link is left, `/api/tenant/edgeInfos` to `/api/tenant/:tenantId`. The other links were only sampled. The rules were written while reading these repositories, so this is not an independent measurement.

The 55 unmatched calls in thingsboard are mostly to other servers, to files under `/assets`, to paths no controller declares (a security filter serves the login), or have a URL that is built in branches. In a few, a whole part of the path is unknown and several routes fit.

In the dataset above one request is new, from the web application of microservices-sample. It asks the gateway for `'http://' + window.location.hostname + ':8080/' + service`, so neither host nor path is known and it is not linked to the gateway: that link of the ground truth is still missed. The other 16 applications are identical, and so are 18 of the 19 goldens. In trigger 3 forms are now linked to the route they post to. In train-ticket 4 calls are now linked to their route instead of only to the service.

Not read: interceptors that add a prefix to the URL, `httpResource`, and a URL chosen by `if` or `switch`.

### Imported URL constants for fetch and axios, 2026-12-28

The URLs of `fetch` and axios are now read with the same names as Angular's: constants, objects of constants, enums, default exports and short functions of other files, through imports, `import * as`, re-exports and aliases. Before, only names of the same file were known.

* **What stays unknown.** A name that is given another value (also `page++`), a field of an object that any file changes, one of an npm package, and one a parameter or local hides. A file found through an alias (`@/config`) is a guess, so the call is medium at most, and it has to be in the same package. The project's own packages are followed by their name.
* **Next.js.** Code writes the `basePath` of `next.config` in front of the app's own routes, which do not have it. It counts only for the files of that app. It is shown as `{basePath}`, so those calls still find their route.
* **Wrappers.** A caller of a wrapper that passes a partly known value only gets a request of its own when that shows in the URL.

| Repository | What changed |
| --- | --- |
| trigger | 13 more calls are linked, 197 to 210, and calls with an unknown part went from 129 to 118 |
| medusa | 120 calls name the setting of their backend, `{env:MEDUSA_BACKEND_URL=http://localhost:9000}`, instead of `{?}` |
| opencode | 2 calls show their URL |
| terrakube | 1 call is linked |

The other goldens and the dataset applications are identical. The new links of terrakube and trigger were checked against the code. The rules were written while reading these repositories, so this is not an independent measurement.

Not followed: `require` and the `paths` of `tsconfig.json`. An axios client that is imported from another file was not either; see below.

### Axios clients of other files, 2026-12-28

`import http from "@/http"; http.get("/books")` is now a request when the other file makes the client with `axios.create`. Before, only a client of the same file was known.

* **What is followed.** Named and default exports, re-exports, `import * as`, and a client in an object (`clients.books`). The `baseURL` and `method` of the client are read in its own file.
* **What stays unknown.** The base or the method is `{?}` when the settings are not all known, or when something sets `client.defaults.baseURL` later, also through another name. What is set for `axios.defaults` in the same package holds for the clients without a base of their own. All of this also holds for a client of the same file, which was read as having no base before.
* **Calls of the client itself.** `api("/books", { method: "post" })` is read like `api.post("/books")`.
* **A URL with a server of its own.** When the URL starts with something unknown and so does the base, only the URL is shown: axios does not put the base in front of a full URL.

| Repository | What changed |
| --- | --- |
| terrakube | 300 more calls are found, 53 to 353, and 30 more are linked, 4 to 34 |

Most of the 300 have no route to link to: the server makes those routes from its data model (Elide), which is not read. The kinds of links that are new were checked against the code. The rules were written while reading terrakube, so this is not an independent measurement, and it is the only evaluation project that shares its axios clients this way.

Not followed: a client kept in a class (`this.http = axios.create()`), one passed through a function (`withRetry(axios.create())`), and URLs changed by an interceptor.

### Compose files in `build` folders, 2026-12-29

A compose file in a folder named `build` is now read, with the `.env` files in or under its folder and those its `env_file` names. Folders of that name were skipped as build output, and still are for everything else.

* **Copies.** When a compose file of the same name outside `build` folders declares one of its services, the one inside may be a copy a build made, and is left out with the files beside it. A file that git ignores was never read.
* **Images built from a build's output.** `build: ./orders/target` with a `pom.xml` in `orders`, or `./orders/build/libs` with a `build.gradle`, is the service whose code is in `orders`. A folder like `build/nginx`, which Gradle does not write to, stays the service's own. This holds for every compose file.

| Repository | What changed |
| --- | --- |
| microservices-sample | 10 more services, 4 database links and 11 links to a broker, registry or logs |

Its ground truth lists 14 of these 15 links; the other, the gateway's `depends_on` on Logstash, is in the compose file. Of its 34 connections, 13 are with the monitoring tool Scope, which finds the containers by itself and is not linked. The other 48 evaluation projects give the same graphs. The rule was written for this project, the only one with such a file, so this is not an independent measurement. The table of the whole dataset above was not computed again.

### Routes Elide serves, 2026-12-29

Elide makes a JSON:API from annotated Java models: `Organization` with a `@OneToMany List<Workspace> workspace` gives `/organization/{id}/workspace`. Those routes are now endpoints that client calls link to.

* **Which routes.** The list and item routes of every root model are always there. The ones below them have no end, since models refer back to each other, so one is listed when a call seen by then uses it: calls in JavaScript, TypeScript and Java. The relation has to be one the models declare, with the method Elide takes there.
* **Names.** A model goes by the name in `@Include`, else the one in `@Entity`, else its class name. It is a root unless it says not. In Elide 4 it was one only when it said so, which is assumed of an API on `javax.persistence` where some model does.
* **When.** The module's Spring settings must turn the API on and give its path (`elide.json-api.enabled`, `elide.json-api.path`). With `elide.graphql` on, its path is an endpoint too. `/operations`, which takes several changes at once, is one in Elide 7, told by `jakarta.persistence`.
* **An unknown base.** `{?}/organization` can be `/api/v1/organization`: the unknown start of a URL may hold the API's own path. This is only done for Elide's routes. Such a link has medium confidence at most.

| Repository | What changed |
| --- | --- |
| terrakube | 252 more calls are linked, 34 to 286 of 353, and 206 endpoints are added |

The repository has a list of its routes that Elide generated for an older version. 108 of the 206 endpoints are in it, every one with the right method; the others could not be checked that way. Of the 67 calls still not linked, 44 are in the Java code, to other sites or addresses that are not known, and 23 in the UI, most with an address that is not known. The other 48 evaluation projects give the same graphs. The rules were written while reading terrakube, the only one that uses Elide, so this is not an independent measurement.

Not read: models in another module than the settings, of a version of their own (`@ApiVersion`), or in a package with an `@Include` of its own, models in Kotlin, Elide without Spring, and what a model's permissions forbid.

### gRPC, 2026-12-31

The methods that `.proto` files declare are now endpoints, linked to the code that serves them and the code that calls them, in Go, Java, Python, JavaScript and TypeScript.

* **Servers.** Go types that embed `Unimplemented…Server` or are given to `Register…Server`, Java classes that extend `…ImplBase`, Python classes that extend `…Servicer`, and what `addService` gets in Node. A service that is registered in Go or Node, but whose code is not found, is still served there.
* **Clients.** Calls on what the generated code makes (`NewCartServiceClient`, `newBlockingStub`, `CartServiceStub`, `new shop.CartService(..)`), also when kept in a variable or field, or, except in Node, taken as a parameter of its type.
* **Same names elsewhere.** Another product's code can have a service of the same name, so the name is not enough. In Go the import has to be the `go_package`, a package of the project, or generated code with the proto package in its path; in Python the module of the `.proto` file; in Java its package; in Node an object loaded from a `.proto` file, an import that looks generated, or a client given gRPC credentials, and not a class the project wrote.
* **Several services with one method.** Each gets an endpoint, and a call goes to the one the caller's settings name. When none is named the call is shown without a service.
* **Servers in other languages.** The method is shown where the `.proto` declares it. The call goes to a service that is called like it (`cartservice` for `CartService`) when a setting of the caller names that service's host, with medium confidence.

| Repository | What changed |
| --- | --- |
| microservices-demo | 24 calls and 15 methods; 14 more links between services on the system map |
| woodpecker | 12 calls from the agent to the server, and 12 methods |
| thingsboard | 2 calls and 3 methods |
| ftgo | 3 methods; only a test calls them |

The 14 links are the 14 pairs of services that the addresses in the Kubernetes manifests of microservices-demo give for its gRPC services. Its cart service is written in C#, which is not read, so the two links to it come from its name and the settings. The other 45 evaluation projects give the same graphs. The rules were written while reading these projects, so this is not an independent measurement.

Not read: Kotlin and Rust servers and clients, `.proto` files that are not in the repository, a Node client passed as a parameter, and libraries that wrap the generated code, such as Connect or NestJS. Health checks and reflection are left out.

### What a Kubernetes cluster lets in, 2026-12-31

The rules of `Ingress` objects, and of Istio's `VirtualService` objects bound to a gateway, are now on the system map. A project's rules get a service called `ingress`, with a `requests` edge to every service they name, listing the host and path of each rule.

* **Which rules.** Both forms of `Ingress`, with their default backend. A `VirtualService` without gateways, or for `mesh`, is about calls inside the cluster and is left out, as is one for an egress gateway and a version with a weight of 0. So are files under `docs`, `example*` or `sample*` folders.
* **Which service.** The one the name means in the manifest's project. Confidence is high when a plain manifest deploys that service. It is medium when none does, because only compose or a Helm chart declares it, or when the Istio gateway is not in the workspace. A name that only another project declares or deploys, or only another namespace has, is not linked.

| Repository | Rules | New links |
| --- | --- | --- |
| train-ticket | Istio | 38 |
| sample-spring-microservices-kubernetes | Ingress | 3 |
| aks-store-demo | Ingress | 1 |
| microservices-demo, microservices-basics-spring-boot | Istio | 1, 1 |
| robot-shop | Istio | 1, medium: a Helm chart deploys the service |

All were compared with the files. Two names in them are not linked, as no service of the workspace answers to them: `default-http-backend` in sample-spring-microservices-kubernetes and `kafka` in train-ticket. The other 43 evaluation projects give the same graphs, and nothing is removed from these six. The rules were written while reading these projects, so this is not an independent measurement.

Not read: ingresses in Helm templates (trigger.dev has two), the Gateway API (`HTTPRoute`), and the objects of Traefik, Contour and other controllers. Whether an ingress changes the path before it forwards is not shown.

## Baseline, 2026-12-08

Engine revision: `b60b7fa` (foundation). Goldens were reviewed against pinned
commits. Leaflogue's original working directory contained uncommitted changes;
both baselines use temporary clean local clones of the committed trees, leaving
both original evaluation repositories unchanged.

### leaflogue

Commit: `c9c34ba3e9b5d106e0285a61afc640db0bd8f081`.

| Machine | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| readingStatus | 100.00% / 100.00% | 100.00% / 25.00% | 33.33% / 33.33% | 20.00% / 14.29% |
| notes.origin | 100.00% / 100.00% | 0.00% / 0.00% | 50.00% / 25.00% | 33.33% / 20.00% |
| libraryMembers.role | 100.00% / 100.00% | 100.00% / 33.33% | 100.00% / 50.00% | 100.00% / 50.00% |
| SyncStatus.state | 100.00% / 100.00% | 100.00% / 66.67% | 60.00% / 50.00% | 50.00% / 50.00% |
| SyncOperation | 100.00% / 100.00% | 0.00% / 0.00% | 0.00% / 0.00% | 0.00% / 0.00% |
| Total | 100.00% / 100.00% | 100.00% / 26.67% | 43.75% / 35.00% | 29.17% / 28.00% |

Total matched / predicted / expected: states: 15 / 15 / 15; initial: 4 / 4 / 15; transitions: 7 / 16 / 20; triggers: 7 / 24 / 25.

Default gate: **FAIL** (transition targets not reached).

### libredex

Commit: `d14da02e6687227518c067b94e748a4bbaa74131`.

| Machine | States P / R | Initial P / R | Transitions P / R | Triggers P / R |
| --- | --- | --- | --- | --- |
| readingStatus | 100.00% / 100.00% | 100.00% / 25.00% | 33.33% / 33.33% | 20.00% / 14.29% |
| notes.origin | 100.00% / 100.00% | 0.00% / 0.00% | 50.00% / 25.00% | 33.33% / 20.00% |
| libraryMembers.role | 100.00% / 100.00% | 100.00% / 33.33% | 100.00% / 50.00% | 100.00% / 50.00% |
| ReadingStatus | 100.00% / 100.00% | 100.00% / 50.00% | 25.00% / 50.00% | 25.00% / 33.33% |
| Total | 100.00% / 100.00% | 100.00% / 28.57% | 45.45% / 38.46% | 35.71% / 26.32% |

Total matched / predicted / expected: states: 14 / 14 / 14; initial: 4 / 4 / 14; transitions: 5 / 11 / 13; triggers: 5 / 14 / 19.

Default gate: **FAIL** (transition targets not reached).

The state domains are recovered completely in this curated set. Transition misses include closed-contract dynamic values, initial writes, and narrowed prior states. The sync renderer crosses an IPC boundary; its first received value may be any sync state, while the main process initializes to idle/off. The alias-level ReadingStatus domain and the Convex readingStatus validator are scored separately because marco exposes them separately. The goldens note this boundary; their scores must not be read as two independent book lifecycles. Trigger scores are tied to expected transition pairs, so an incorrect pair also loses its trigger match.

## Public corpus baseline, 2026-12-09

Engine revision: `dc1ab60358a086887a337711dd2583a9260ae4f4`. These four
independent public repositories add eight machines on four stacks. The expectations
were written from source before inspecting predictions. Engine code is unchanged.
The Progress table includes the new corpus; existing private baselines
above use their original engine revisions and should not be compared as a single
engine-change experiment.

All four commands produce a complete report and exit 1 because the default gates
fail. Zero precision with expected facts and no predictions is the evaluator's
convention, not an indication of spurious predictions. Machine precision/recall
is derived from `found` flags using the same empty-prediction convention: unlisted
machines are outside the benchmark, so machine precision is 100% if any listed
machine is found, otherwise 0%. The CLI does not itself print machine P/R.

Full JSON reports, including every missed write and trigger, are checked in under
`eval/baseline/public/`. Counts below are matched / predicted / expected; transitions
and triggers use the evaluator's set deduplication, not the number of source lines.

* `actual`: states: 3/3/6; initial: 0/0/4; transitions: 0/0/8; triggers: 0/0/8.
* `medusa`: states: 0/0/6; initial: 0/0/2; transitions: 0/0/5; triggers: 0/0/5.
* `trigger`: states: 0/0/6; initial: 0/0/2; transitions: 0/0/8; triggers: 0/0/10.
* `opencode`: states: 0/0/5; initial: 0/0/2; transitions: 0/0/5; triggers: 0/0/7.

### Repositories and review boundaries

* [Actual Budget](https://github.com/actualbudget/actual), commit
  `5359007d5bbfee60a99d88be3681a3d8fdffd857`, MIT (`LICENSE.txt`, also
  `packages/desktop-client/package.json`). React/Redux Toolkit front end;
  `packages/desktop-client` has 1,203 tracked TS/TSX files. The golden reviews
  `SavedStatus` (custom report local React state) and
  `EnableBankingCallback.status` (bank authorization callback progress), including
  all writes to those holders. The latter needs inline `useState` literal-union
  detection; its name follows `Owner.field`, using the component as owner. The
  existing named alias `SavedStatus` is detected, but its React writes are missed.
  These are real UI lifecycles inside a Redux Toolkit app, not reducer-specific
  coverage. The separate sessionStorage mirror and nullable sync status are excluded.
  Evaluation root is the repository root.
* [Medusa](https://github.com/medusajs/medusa), commit
  `2c444a06e8fe16b749f1c7303ba93d3df36166c8` (tag `v1.20.11`), MIT (`LICENSE`).
  Express/TypeORM backend with TypeScript enums. Evaluation root is
  **`packages/medusa`**, not the entire monorepo; `src` has 1,340 tracked TS/TSX
  files. The golden reviews the draft-order and return model/service pairs:
  `DraftOrderStatus` and `ReturnStatus`. Both need TS enum detection. This release
  keeps the benchmark small and includes a model-default creation, an ORM update,
  a direct enum assignment, guard exclusions and a dynamic two-value write.
  Location paths in this golden are relative to the package evaluation root.
* [Trigger.dev](https://github.com/triggerdotdev/trigger.dev), commit
  `8dda1708b52e35888c244eb0cc536c9f4a374b1c`, Apache-2.0 (`LICENSE`).
  Remix/Prisma backend. The large webapp is deliberately narrowed to four files
  in `apps/webapp/app`: `services/oidc/signingKeyService.server.ts`,
  `v3/webhookEndpointStatus.ts`, `v3/services/createBackgroundWorker.server.ts`
  (`syncDeclarativeWebhooks` only), and `mcp/tools/webhooksEndpointWrite.server.ts`.
  This is a subsystem review, not an inventory of the app folder. It covers every
  production status write found for `OidcSigningKeyStatus` and
  `WebhookEndpointStatus`; shared Prisma definitions live at
  `internal-packages/database/prisma/schema.prisma:868` and `:1176`.
  Both machines need Prisma enum detection. `DELETING` belongs to the enum but
  has no production write at this pin; it is retained in the domain without an
  invented transition. Tests and seed fixtures are excluded. Evaluation root is
  the repository root, preserving imports across packages.
* [OpenCode](https://github.com/anomalyco/opencode), commit
  `ffc000de8e446c63d41a2e352d119d9ff43530d0` (tag `v1.2.0`), MIT (`LICENSE`).
  Bun runtime with Zod validators; `packages/opencode` has 359 tracked TS/TSX
  files. The golden reviews PTY `Info.status` (`z.enum`) and session execution
  `Info.type` (`z.union` of literal-bearing objects). Both need Zod detection.
  These names follow the existing TS `Owner.field` convention using the inferred
  type name `Info`; the different fields distinguish the two owners. Namespaces
  and Zod metadata refs are not additional invented prefixes. Session idle is
  represented by an absent map entry; stateful setter calls are the evidence,
  not extra transitions for event copies. PTY exit changes retained object state
  before deleting its map entry. Unbounded `Todo.status: z.string()` and other
  message/tool/MCP domains are outside this review. Evaluation root is the
  repository root.

Goldens describe these selected holders, not every lifecycle in any repository.
They intentionally include syntax the current engine cannot detect. A zero result
for a missing domain does not independently measure the quality of subsequent
write attribution or guard analysis. Future engine work must keep these pins and
expectations fixed unless source review establishes a correction.

### Reproduce the checkouts and runs

Set `base` to any empty folder (it defaults to `~/marco-evalrepos` below). Clone
without a worktree first, fetch the full commit, and detach at that commit; this
avoids depending on the default branch or on mutable tag names.

```sh
base="${MARCO_EVAL_REPOS:-$HOME/marco-evalrepos}"
mkdir -p "$base"

clone_pinned() {
  git clone --filter=blob:none --no-checkout "$1" "$base/$2"
  git -C "$base/$2" fetch --depth 1 origin "$3"
  git -C "$base/$2" checkout --detach "$3"
  git -C "$base/$2" status --porcelain
}

# Use an empty base, or skip cloning already-existing pinned clean copies.
clone_pinned https://github.com/actualbudget/actual.git actual 5359007d5bbfee60a99d88be3681a3d8fdffd857
clone_pinned https://github.com/medusajs/medusa.git medusa 2c444a06e8fe16b749f1c7303ba93d3df36166c8
clone_pinned https://github.com/triggerdotdev/trigger.dev.git trigger 8dda1708b52e35888c244eb0cc536c9f4a374b1c
clone_pinned https://github.com/anomalyco/opencode.git opencode ffc000de8e446c63d41a2e352d119d9ff43530d0

cargo run --release -p marco -- eval eval/golden/actual.yml "$base/actual"
cargo run --release -p marco -- eval eval/golden/medusa.yml "$base/medusa/packages/medusa"
cargo run --release -p marco -- eval eval/golden/trigger.yml "$base/trigger"
cargo run --release -p marco -- eval eval/golden/opencode.yml "$base/opencode"
```

Append `--json > report.json` to retain a machine-readable report. Expected exit
status is 1 for a threshold failure; malformed YAML, dirty/mismatched revisions,
and indexing errors are different failures and do not yield a complete report.
No dependencies need to be installed in the evaluation repositories.

### Five recurring gaps exposed by this corpus

These are overlapping source patterns behind the misses, ordered by the number
of selected machines they affect; they are not mutually exclusive causal counts.
Missing domain detection blocks downstream transition and trigger evaluation.

1. **ORM entity/default/write association (four machines).** Neither Prisma's
   generated models nor TypeORM decorated properties are associated with a closed
   domain, and ORM `data`/update payloads need state-write semantics. Medusa
   `packages/medusa/src/services/draft-order.ts:434` writes
   `DraftOrderStatus.COMPLETED` through `draftOrderRepo.update`; creation at
   `:297` gets `open` from the model decorator rather than a TS initializer.
   Trigger's `apps/webapp/app/services/oidc/signingKeyService.server.ts:224`
   additionally requires reading the update's `where.status` as a prior-state guard.
2. **TypeScript enum domains (two machines).** Medusa
   `packages/medusa/src/models/return.ts:27-43` declares `ReturnStatus`, whose
   values are later assigned through enum members (`services/return.ts:197`).
   Literal-only alias discovery misses the entire machine, not just that write.
3. **Prisma schema enum domains (two machines).** Trigger.dev
   `internal-packages/database/prisma/schema.prisma:868-872` declares
   `OidcSigningKeyStatus`; the TS client imports its generated types. Looking only
   for TS literal aliases cannot recover this closed contract.
4. **Zod domain and inferred-holder association (two machines).** OpenCode
   `packages/opencode/src/pty/index.ts:57` declares an inline `z.enum`, and
   `session/status.ts:7-26` declares a union of objects with literal discriminants.
   Both export `z.infer` types named `Info`. Neither is recovered. The PTY callback
   assignment at `pty/index.ts:206` is a concrete downstream miss.
5. **React hook domain/holder/setter association (two machines).** Actual
   `packages/desktop-client/src/components/reports/reports/CustomReport.tsx:841`
   calls `setSavedStatus('modified')`. The alias is found but no writes are
   attributed to it. `components/EnableBankingCallback.tsx:21` additionally puts
   its complete domain directly in `useState<...>` rather than a named alias;
   `:69` changes it to success. Trigger chains must retain named callback
   `EnableBankingCallback > handleCallback` without inventing names for effects.
