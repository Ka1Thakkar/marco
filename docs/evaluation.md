# Evaluating state-machine inference

The golden files in `eval/golden/` are hand-written expectations from source code,
not snapshots of marco output. They cover a selected set of machines; they do not
claim that every machine in either repository has been reviewed. Unlisted machines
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

* Machine names match exactly. A missing machine has no predicted facts and lowers
  recall. Multiple inferred machines with the same golden name are an error;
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

The TypeScript type tier (`--types`) does not change these scores: the golden machines are attributed correctly without it.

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
