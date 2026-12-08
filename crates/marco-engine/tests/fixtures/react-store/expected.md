# State machines in tests/fixtures/react-store

Scanned 2 files with recognizers react, zustand, setters. Found 2 state sets: 2 lifecycles (changed after they are first set) and 0 value kinds (only set when a record or value is created).

How to read: `*` as a source means the prior state is unknown; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).

## Search.status (TypeScript union)

States: empty, searching, found, failed. Declared at `src/Search.tsx:4`.

Held by: `Search.status` (src/Search.tsx:5)

Shape of `Search` (`src/Search.tsx:5`):

When `empty`:

```json
{
  "status": "empty"
}
```

When `searching`:

```json
{
  "status": "searching",
  "query": "text"
}
```

When `found`:

```json
{
  "status": "found",
  "query": "text",
  "results": [
    {
      "id": "text",
      "title": "text"
    }
  ]
}
```

When `failed`:

```json
{
  "status": "failed",
  "query": "text",
  "message": "text"
}
```

```mermaid
stateDiagram-v2
    state "empty" as empty
    state "searching" as searching
    state "found" as found
    state "failed" as failed
    state "any state" as ANY
    ANY --> empty: SearchBox
    ANY --> searching: SearchBox
    [*] --> empty: SearchBox
    searching --> failed: SearchBox
    searching --> found: SearchBox
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | empty | SearchBox |  | `src/Search.tsx:11` | high |
| update | * | empty | SearchBox | +1 other condition | `src/Search.tsx:14` | medium |
| update | * | searching | SearchBox | +1 other condition | `src/Search.tsx:17` | medium |
| update | searching (earlier write) | found | SearchBox |  | `src/Search.tsx:19` | medium |
| update | searching (earlier write) | failed | SearchBox |  | `src/Search.tsx:20` | medium |

## UploadState.phase (TypeScript union)

States: idle, uploading, done, failed. Declared at `src/upload.ts:4`.

Held by: `UploadState.phase` (src/upload.ts:4)

Shape of `UploadState` (`src/upload.ts:3`):

```json
{
  "phase": "idle",
  "progress": 0,
  "error": "text"
}
```

Optional fields: error.

```mermaid
stateDiagram-v2
    state "idle" as idle
    state "uploading" as uploading
    state "done" as done
    state "failed" as failed
    state "any state" as ANY
    ANY --> idle: reset
    ANY --> uploading: start
    [*] --> idle: useUpload
    uploading --> done: start
    uploading --> failed: start
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | idle | useUpload |  | `src/upload.ts:10` | high |
| update | * | uploading | useUpload > start |  | `src/upload.ts:13` | medium |
| update | uploading (earlier write) | done | useUpload > start |  | `src/upload.ts:16` | medium |
| update | uploading (earlier write) | failed | useUpload > start |  | `src/upload.ts:18` | medium |
| update | * | idle | useUpload > reset |  | `src/upload.ts:21` | medium |

