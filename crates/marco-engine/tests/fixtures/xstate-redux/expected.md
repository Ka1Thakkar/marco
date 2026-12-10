# State machines in tests/fixtures/xstate-redux

Scanned 2 files with recognizers http, redux-toolkit, xstate, setters. Found 2 state sets: 2 lifecycles (moved between states after they are first set) and 0 value kinds (set when created, or only reclassified).

How to read: `*` as a source means the prior state is unknown; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).

## BooksState.status (TypeScript union)

States: idle, loading, ready, failed. Declared at `src/books-slice.ts:4`.

Held by: `BooksState.status` (src/books-slice.ts:4)

Shape of `BooksState` (`src/books-slice.ts:3`):

```json
{
  "status": "idle",
  "items": [
    "text"
  ]
}
```

```mermaid
stateDiagram-v2
    state "idle" as idle
    state "loading" as loading
    state "ready" as ready
    state "failed" as failed
    state "any state" as ANY
    ANY --> failed: fetchBooks.rejected
    ANY --> idle: cleared
    ANY --> loading: fetchBooks.pending
    ANY --> ready: fetchBooks.fulfilled
    [*] --> idle: (module scope)
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | idle | (module scope) |  | `src/books-slice.ts:8` | high |
| update | * | idle | booksSlice > cleared |  | `src/books-slice.ts:17` | high |
| update | * | loading | booksSlice > extraReducers > fetchBooks.pending |  | `src/books-slice.ts:24` | high |
| update | * | ready | booksSlice > extraReducers > fetchBooks.fulfilled |  | `src/books-slice.ts:27` | high |
| update | * | failed | booksSlice > extraReducers > fetchBooks.rejected |  | `src/books-slice.ts:31` | high |

## door (XState machine)

States: closed, opened, locked, broken. Declared at `src/door.ts:3`.

No transition reaches: broken

```mermaid
stateDiagram-v2
    state "closed" as closed
    state "opened" as opened
    state "locked" as locked
    state "broken" as broken
    [*] --> closed: (start)
    closed --> locked: LOCK
    closed --> opened: OPEN
    locked --> closed: UNLOCK
    opened --> closed: CLOSE, after 30000
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | closed | (start) |  | `src/door.ts:5` | high |
| update | closed | opened | on OPEN |  | `src/door.ts:7` | high |
| update | closed | locked | on LOCK |  | `src/door.ts:7` | high |
| update | opened | closed | on CLOSE |  | `src/door.ts:8` | high |
| update | opened | closed | on after 30000 |  | `src/door.ts:8` | high |
| update | locked | closed | on UNLOCK |  | `src/door.ts:9` | high |

