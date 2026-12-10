# State machines in tests/fixtures/http-clients

Scanned 1 files with recognizers http, convex, prisma, typeorm, react, zustand, redux-toolkit, xstate, setters. Found 0 state sets: 0 lifecycles (moved between states after they are first set) and 0 value kinds (set when created, or only reclassified).

How to read: `*` as a source means the prior state is unknown; `*` as a target means the written value is dynamic. Kinds: create (new record or initial value), update (changes an existing value), produce (a value built and handed on; listed, not drawn).

## Calls across layers

| Caller | Endpoint | Handled by | Location | Confidence |
|---|---|---|---|---|
| `books` | `GET /api/books` | `(not found)` | `client.ts:5` | high |
| `books` | `PATCH /api/books/{id}` | `(not found)` | `client.ts:6` | medium |
| `books` | `GET {?}` | `(not found)` | `client.ts:7` | low |
| `books` | `POST /api/books` | `(not found)` | `client.ts:8` | high |
| `books` | `GET /api/books` | `(not found)` | `client.ts:9` | high |
| `books` | `POST /api/books` | `(not found)` | `client.ts:10` | high |
| `books` | `PUT /api/books` | `(not found)` | `client.ts:11` | high |
| `books` | `PATCH /api/books` | `(not found)` | `client.ts:12` | high |
| `books` | `DELETE /api/books` | `(not found)` | `client.ts:13` | high |
| `books` | `HEAD /api/books` | `(not found)` | `client.ts:14` | high |
| `books` | `GET https://example.com/v1/books/{id}` | `(not found)` | `client.ts:15` | medium |
| `books` | `POST https://example.com/v1/books` | `(not found)` | `client.ts:16` | high |

