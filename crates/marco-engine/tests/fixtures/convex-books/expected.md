# State machines in tests/fixtures/convex-books

Scanned 2 files with recognizers http, convex, setters. Found 2 state sets: 1 lifecycles (moved between states after they are first set) and 1 value kinds (set when created, or only reclassified).

How to read: `*` as a source means the prior state is unknown; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).

## loanStatus (Convex validator)

States: requested, approved, returned, declined, lost. Declared at `convex/schema.ts:4`.

Held by: `loans.status` (convex/schema.ts:10)

Shape of `loans` (`convex/schema.ts:7`):

```json
{
  "bookId": "<books id>",
  "borrower": "text",
  "status": "requested",
  "dueAt": 0
}
```

Optional fields: dueAt.

No write found for: lost

```mermaid
stateDiagram-v2
    state "requested" as requested
    state "approved" as approved
    state "returned" as returned
    state "declined" as declined
    state "lost" as lost
    [*] --> requested: request
    approved --> returned: giveBack
    requested --> approved: decide
    requested --> declined: decide
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | requested | mutation:request > handler |  | `convex/loans.ts:7` | high |
| update | requested | approved, declined | mutation:decide > handler | not (!loan \|\| loan.status !== "requested") | `convex/loans.ts:16` | high |
| update | approved | returned | mutation:giveBack > handler | loan?.status === "approved" | `convex/loans.ts:25` | high |

## books.kind (Convex validator)

States: paper, ebook. Declared at `convex/schema.ts:15`.

Held by: `books.kind` (convex/schema.ts:15)

Shape of `books` (`convex/schema.ts:13`):

```json
{
  "title": "text",
  "kind": "paper"
}
```

No write found for: ebook

```mermaid
stateDiagram-v2
    state "paper" as paper
    state "ebook" as ebook
    [*] --> paper: addBook
```

| Kind | From | To | Trigger | State guards | Write | Confidence |
|---|---|---|---|---|---|---|
| create | (initial) | paper | mutation:addBook > handler |  | `convex/loans.ts:32` | high |

