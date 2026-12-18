---
id: 154
type: adr
status: accepted
date: 2026-12-18
tags: [mongodb, grid, mcp]
triggered_by_external_trap: false
related: [7, 29, 91, 133]
supersedes: []
superseded_by: null
amends: []
---

# ADR #154: A displayed MongoDB `_id` is resolved against the collection, never guessed

A grid row, a list-view card and an MCP client all address a document by the `_id` they were shown, and that display is lossy: an `ObjectId` and a string of the same 24 hex digits look identical, and a UUID used to show only as `Binary(Uuid, 16 bytes)`. The write path guessed (`ObjectId` for any 24-hex string), so a document whose `_id` really was such a string could be neither edited nor deleted. Now `values::id_candidates` returns *every* BSON value that displays as the given `_id`, and `query::resolve_ids` asks the collection which of them exists before a write. If exactly one exists, the write uses it. If none does, nothing matches, as before. If two do, the write is refused. A standard UUID is now displayed in its hyphenated form and typed `uuid`, so its bytes reach the grid at all.

**Decision:** invert the display as a set in one pure function (`id_candidates`), let the server pick the member that exists (`resolve_ids`, one `_id` lookup for all ambiguous values of a call), match the whole set in `_id` equality filters, and show a subtype-4 UUID as its text.

**Alternatives rejected:**

- **Send the `_id`'s BSON type with the write** (from `infer_columns`, or per row from `QueryResult.row_types`). The grid addresses rows by their values, not by an index (ADR #7): `keyOf(row.original)` feeds `getRowKey`, delete, paste, `$unset` and the trimmed-row load. Giving all of them a type means a new parallel member on four commands, the bridge protocol and two MCP tools, and SQL callers would have to fill it with nothing. Even then, an MCP client that read `browse_table` would still send the bare hex string, so the heuristic would have to stay for it, and the bug with it. It also cannot fix the UUID case: its display had already lost the bytes.
- **Extended JSON in the cell** (`{"$oid": "…"}` as the `_id` value). Exact by construction, but it changes what every consumer of a result sees: the grid's `_id` column, `browse_table`'s output, copy-as-JSON/INSERT and the filter chips. The grid would then have to recognise and render EJSON, which means parsing BSON shapes in the frontend. It also does not solve strings, because a string's canonical EJSON *is* a bare string, so bare strings would still need a meaning of their own.
- **Keep guessing `ObjectId` and document the gap** (the 1.1.0 position, roadmap Deferred #3). It fails silently: the edit reports 0 rows and the delete deletes nothing.

## Context

`values::id_to_bson` turned a 24-hex string into an `ObjectId` and anything else through `json_to_bson`. It was used by `update_cell`, `unset_field`, `delete_rows`, `apply_paste` and the `_id` filter. Collections imported from other systems often key documents by a string that happens to be hex (a hash, another store's id), and none of those documents could be written from the grid or the MCP. The same applied to `Date` and `Decimal128` `_id`s, whose display is a string, and to UUID `_id`s, whose display carried no bytes.

## Consequences

- `values::id_candidates` is the one inversion of `bson_to_json` for an `_id`. Its first element is always the old single reading, so `$gt`/`$lt`/range filters behave exactly as before (`id_to_bson` is now "the first candidate", kept only for them). An Extended JSON wrapper (`{"$oid": …}`, `{"$uuid": …}`) is exactly one candidate, which is how a caller that knows the type (the query panel's typed filter, an MCP client) skips the lookup. A `Date` or `Decimal128` is a candidate only when the string is *exactly* how that value displays.
- `query::resolve_ids` costs one indexed `find` on `_id` per write call that carries an ambiguous value. An `ObjectId` `_id` is ambiguous by definition (it is also a possible string), so the common case pays one round trip per edit, delete or paste. Numbers, strings no other type displays as, and Extended JSON pay nothing. `apply_paste` resolves before its transaction starts, so an ambiguous id refuses the whole paste rather than half of it.
- Two documents that display alike (an `ObjectId` and a string with the same hex) are refused for writes, with a message pointing to the query editor and a typed literal. They are also refused by the trimmed-row load (`useTableBrowse`'s `hydrate` asks for two rows and refuses when two come back). The grid cannot tell such rows apart anyway: they share a `getRowKey`.
- `_id` `eq`/`ne`/`in`/`nin` filters match the whole candidate set (`$in`/`$nin`). The query panel's *Result* line and *Explain* show that `$in`, because they are built by the same `build_filter`. A UUID in that line is written as mongosh's `UUID("…")`, and the shell grammar (`shell::parse_keyword_or_ctor`, `BSON_CONSTRUCTORS`) reads it back, so ADR #33's "one grammar, both directions" still holds. Without that, it was a `{"$binary": …}` document that the query editor would have taken literally.
- A `Binary` of subtype 4 and 16 bytes is displayed as a hyphenated UUID and named `uuid` by `bson_type_name`. That is the name the list view's type picker and `string_to_bson`'s hint already used, so such fields became editable inline. Subtype 3 (legacy UUID, whose byte order depends on the driver that wrote it) and every other `Binary` keep the opaque label and stay unaddressable as an `_id`.
- Not covered: a compound `_id` whose fields are typed (`{user: ObjectId(…), day: Date(…)}`), because its nested values are rebuilt as strings. Covering it would mean resolving every combination of nested candidates. Also not covered: `Binary`, `MinKey`/`MaxKey` and `Timestamp` `_id`s.
- `db/mongo/id_live_tests.rs` (`#[ignore]`, `HUGINNDB_TEST_MONGO_URI`) exercises all four id types and the ambiguous pair against a real server.
