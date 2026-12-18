# MongoDB

MongoDB is a first-class driver, not a bolt-on: the same explorer, grid, tabs
and MCP connector serve it. But it is the one engine with no SQL, so several
surfaces work differently, and a few SQL-only ones don't exist there at all.
This page is what changes.

## Server versions

HuginnDB supports **MongoDB 4.4 and later**. MongoDB 4.2 still connects for
now, but only for a transition: releases published from **1 December 2026**
onwards will not connect to it at all, because the MongoDB driver they ship
requires 4.4. Versions already installed keep working. Connecting to a 4.2 (or
older) server shows a notice saying so; MongoDB 4.2 itself has been out of
support since April 2023, so plan the server's upgrade before updating
HuginnDB.

## Connecting

The connection dialog is field-driven (host, port, database, username, **Auth
source**, **Direct connection**) and builds the `mongodb://` URI live from what
you type. The password is stored in the OS keychain and is *not* embedded in the
URI.

**Direct connection** adds `directConnection=true`. Turn it on when you are
reaching one member of a replica set on purpose — through a jump box, or to read
from a specific secondary. Without it the driver takes the host you gave as a
seed, reads the set's real member addresses from it, and tries to reach *those*
instead; when they are internal names this machine cannot resolve, the connect
fails even though the host you typed was perfectly reachable. Leave it off for a
normal replica-set or standalone connection.

**Edit connection string** unlocks the URI for what the form can't express:
Atlas (`mongodb+srv://…`), replica sets, and any extra URI option. Once you
edit it by hand, that string is what gets used verbatim — the discrete fields
become best-effort conveniences.

Two limits worth knowing up front:

- **SSH tunnelling works for `mongodb://host:port`, not for
  `mongodb+srv://`.** An SRV record resolves to several replica-set hosts and
  one tunnel can only front one of them.
- Leaving the database blank is fine: the connection opens at cluster level and
  the explorer lists the databases. Collections live under each database node.

## Browsing

Databases → collections → fields and indexes, same tree as everywhere else. The
field list is **inferred** from a sample of documents, because a collection has
no declared schema; it is a reading aid, not a contract, and a field only some
documents carry is still shown.

Collection sizes and index sizes/usage come from `$collStats` and `$indexStats`
and are **best-effort**: a role without the privilege leaves the column out
entirely rather than showing zeros that would read as "unused".

**Creating a database asks for its first collection.** MongoDB has no empty
database — the server materialises the namespace when the first collection is
written, and forgets it again when the last one is dropped — so "New database"
on a cluster-level connection takes two names and creates both. That is also
why a cluster with no databases at all is not a broken tree: the explorer says
so and offers the dialog, rather than rendering nothing.

**Dropping a database is offered like anywhere else**, from the database node's
context menu, and asks for confirmation regardless of the "confirm destructive
actions" preference. It runs `dropDatabase` against that database only.

**Large values are left on the server until you use them.** When a
collection opens, a top-level field larger than 64 KB is not downloaded with
the page. Its cell shows only its type and size, in grey italics: `Array ·
1.4 MB`, `Object · 720 KB`, `Binary · 980 KB`. Nothing is wrong with the
document. The field is still there; it just has not been fetched yet. A
collection that stores files or LLM transcripts would otherwise send
megabytes per page that nobody reads in a list.

- The value is loaded the moment you need it. Double-clicking the cell,
  expanding it (to full screen or to the side panel), copying the cell or
  the row, duplicating the row or pasting into it all fetch that one document
  first, and then carry on with the real value. You never edit or copy a
  placeholder.
- The cell preview shows a **Load** button. In the list view, double-clicking
  the field loads it in place.
- Filtering by the value of a field that has not been loaded is disabled
  until it is loaded.
- **Binary fields are never downloaded this way.** The grid has never shown
  the bytes of binary data, only `Binary(Generic, 1004161 bytes)`, which is
  what the label already says. Expanding or double-clicking one explains that
  instead of fetching megabytes to show the same thing. Copying or
  duplicating the row still loads the document.
- A load that takes more than a moment shows a "Loading the whole document…"
  card.
- The threshold is in **Settings → Data grid** ("Leave values over this size on
  the server"). 0 turns this off and always downloads whole documents.
- Only the grid's listing does this. Export, the query editor, the MCP
  connector and the AI panel always get whole documents. Servers older than
  MongoDB 4.4 are browsed as before.

## The query editor speaks `mongosh`, in a bounded dialect

The editor takes shell syntax, not SQL:

```js
db.orders.find({ status: "open", total: { $gt: 100 } }).sort({ createdAt: -1 }).limit(50)
```

- **Read methods**: `find`, `findOne`, `aggregate`, `countDocuments` (`count`),
  `distinct`.
- **Write methods**: `insertOne`, `insertMany`, `updateOne`, `updateMany`,
  `replaceOne`, `deleteOne`, `deleteMany`.
- **Schema methods** (since 1.19.0): `createIndex({field: -1}, {unique: true})`,
  `dropIndex("name")`, `hideIndex("name")` / `unhideIndex("name")`, `drop()`,
  and `renameCollection("newName")`. The rename stays **within the current
  database** — the form `mongosh` accepts too; a cross-database *move* is the
  explorer's Rename dialog (see below), deliberately not the grammar's, because
  a collection name may itself contain dots (`system.views`, `logs.2024`) and
  reading `renameCollection("logs.2024")` as "move to the database `logs`"
  would be silently wrong. `renameCollection` never drops an existing
  destination: a collision is an error, and passing `dropTarget: true` is
  refused. Over MCP these need the connection's write policy at `full`; the same
  operations are also available from the index manager and the explorer's
  context menus.
- **Chained modifiers**: `.sort({…})`, `.limit(n)`, `.skip(n)`,
  `.projection({…})`.
- **Relaxed JSON**: unquoted keys, single quotes, trailing commas, `//` and
  `/* */` comments.
- **BSON constructors**: `ObjectId(…)`, `ISODate(…)` / `new Date(…)`,
  `NumberLong/Int/Double/Decimal(…)`, `UUID(…)`.

**Several statements in one script.** As in `mongosh`, the `;` is optional: end a
statement with one, or just start the next call on a new line. Each statement
gets its own result tab (`#1`, `#2`, …), including calls that return a single
value such as three `countDocuments`. A `.sort(…)` / `.limit(…)` that starts a
line continues the statement above it, and a line break inside an open `(`, `[`
or `{` does not end anything. Outside the editor's batch run — MCP `run_query`,
the AI panel — a call takes exactly one statement and refuses trailing text
instead of silently running only the first.

It is deliberately **not** a JavaScript engine. There are no variables, no
expressions, no `for` loops. Anything outside the grammar — an unknown method, a
JS expression — is refused with a clear error rather than half-parsed into
something that runs. Still open on the roadmap: `explain`, `bulkWrite`,
`findAndModify`, change streams, GridFS.

For a script that needs all of that, such as the ones an AI tool writes when
you ask it to check something in MongoDB, use a script tab or the terminal,
both below.

## Scripts: a `.js` file, run once

Right-click a MongoDB database for two items:

- **Open mongosh script file** opens a `.js` or `.mongodb` file in a tab of its
  own.
- **New mongosh script** opens an empty one.

**Run script** (the same key as Run in a query tab) runs the whole script once
in `mongosh`, signed in as the connection on that database. Variables, loops,
`forEach`, `print` and `printjson` work exactly as they do when you run the
file in `mongosh` yourself. What the script prints appears below it, with how
the run ended: finished, failed with an exit code (a thrown error or a syntax
error, with `mongosh`'s message), or stopped.

- **Stop** ends `mongosh`. Anything the script had already written stays
  written.
- **The output is text, not the grid.** `mongosh` gives no structured result
  for a script. A single `find` or `aggregate` that you want as rows belongs in
  a query tab.
- **The file is only read.** Edits stay in the tab, which is kept like a query
  tab, and running it never writes the file back.
- **It needs `mongosh`,** found the same way as for the terminal below.

A script can read and write anything, so it is offered exactly where the
terminal's `mongosh` is. Under a managed policy, that means connections where
you may run free-form queries that read and write anything. The AI panel and
the MCP connector cannot run scripts.

## The terminal: `mongosh` as it is

The **Terminal** icon in the right activity bar (or `` Mod+Shift+` ``) opens a
terminal in the bottom dock, next to the Console. Its **+** menu starts either:

- **`mongosh` on the current connection** — the MongoDB connection the
  workspace is on, opened on the database of the tab you were looking at. It is
  the real `mongosh`, so variables, loops, `printjson`, `use other_db` and
  multi-line scripts pasted from an AI tool run exactly as written.
- **Your shell** — PowerShell 7 if installed, else Windows PowerShell, on
  Windows; your `$SHELL`, else `bash`, elsewhere.

Each session is a tab; switching tabs or collapsing the dock keeps them
running, and closing a tab ends it. Disconnecting a connection closes the
`mongosh` sessions signed in to it.

**`mongosh` is not bundled.** HuginnDB uses the one you installed (from
<https://www.mongodb.com/try/download/shell>), found on `PATH` or where the
official installers put it; Settings → **Terminal** shows which one it found
and its version, and takes a path if it guessed wrong.

**No `mongosh` installed? Download it.** When none is found, the Terminal's empty
state, its **+** menu and Settings → **Terminal** offer **Download mongosh**. It
fetches the latest stable official build for your system from MongoDB's download
site, verifies it against the SHA-256 MongoDB publishes for that file, and
unpacks it into HuginnDB's own data folder (`%LOCALAPPDATA%HuginnDBmongosh` on
Windows; nothing is installed system-wide and no administrator rights are
needed). Progress is shown and the download can be cancelled. One you installed
yourself is always preferred; when HuginnDB's own copy is in use, Settings offers
**Update to X** when a newer release exists. Linux needs a glibc distribution
(the official build is not built for musl, e.g. Alpine). Under a managed policy
the download is offered only to roles with `allowToolDownloads` (see `POLICY.md`).

**How it signs in.** With the connection's own credentials — the same user,
password and SSH tunnel its pool uses, a personal database user included — so
the connection has to be open first. The password is handed to `mongosh` in
its environment, never on its command line, where other users of the machine
could read it, and it is removed from `process.env` before the prompt appears.

**Keys.** With the focus in a terminal, the keyboard belongs to it: `Ctrl+R`,
`Ctrl+K` or `Ctrl+B` do what they do in a shell. The command palette,
Preferences and the Console / Terminal toggles still work. Copy and paste with
`Ctrl+Shift+C` / `Ctrl+Shift+V`, since `Ctrl+C` interrupts.

Under a managed policy, `mongosh` is offered only on connections where you may
run free-form queries that read and write anything; see `POLICY.md`. To hide
the terminal altogether, turn it off in Settings → **Terminal**.

## Editing documents

The grid's **List view** turns into a document editor for MongoDB: nested values
fold, each field edits in place, and there are affordances a SQL row doesn't
need — add a field (`$set`), delete a field (`$unset`), and a **BSON type
picker**.

Three things about it are deliberate:

- **A field is addressed by its path** (`customData.format`, `tags.2`), not by
  its position in the display. Filtering or sorting the view can't misdirect a
  write.
- **Edits keep the server's type.** The display is lossy on purpose — `Int32`,
  `Int64` and `Double` all arrive as plain JSON numbers, `ObjectId`, `Date` and
  `Decimal128` all as strings — so the type is carried alongside each value
  rather than guessed from it. Fixing a typo in a `NumberLong` writes a
  `NumberLong` back, not an `Int32` that happens to fit. Use the type picker
  when you actually *want* to change a field's type.
- **Values whose display form can't be parsed back are not editable inline**:
  `Binary`, `DbPointer`, `MinKey`, `MaxKey`. The grid shows
  `Binary(Generic, 12 bytes)`, and committing that text is not a thing anyone
  wants. The type picker is their escape hatch — it writes a fresh value of the
  chosen type. A standard UUID is the exception: it shows as its hyphenated
  text, is typed `UUID`, and edits like any other value.

**A document is found by the `_id` you see, whatever its type.** An `ObjectId`
and a string of the same 24 hex digits look identical in the grid, so an edit,
a delete or a paste asks the collection which of the two exists and writes to
that one. The same goes for a UUID, a date or a decimal `_id` shown as text. If
a collection holds *both* (an `ObjectId` and a string with the same digits), the
grid cannot tell those two rows apart, and it refuses rather than pick one: edit
them from the query editor with `ObjectId("…")` or a quoted string.

**Unfolding is one gesture, not one per level.** Every document card carries a
chevron beside its field count that opens (or folds) every nested object in that
document at once, at any depth — the case the per-line chevrons handled badly was
a value three levels down, which took three clicks to reach and three more in the
next document. The grid footer has the same pair for *every* document on the
page, next to the row-height zoom, and the aggregation preview carries it
floated over its documents. Both are one-off gestures: neither writes the
**Expand nested values by default** preference (Settings → Appearance), which is
what decides how a document opens in the first place.

**Sorting works without column headers.** The list view has none, so the sort
lives in two other places, in both view modes. The **Sort** button (⇅) in the
toolbar builds a multi-level sort from the fields on the page, nested paths
included, and the active sort shows as chips beside the filter chips: click one
to reverse it, ✕ to drop it. Right-click any field for **Sort ascending /
descending by …** (which replaces the sort, like a plain header click) and
**Filter by this value**. Inside an array the index is dropped: filtering on an
element of `tags` asks for documents whose `tags` *contains* that value, and
sorting on `items.0.sku` sorts on `items.sku`, since `sort()` does not read a
positional index.

**A Unix timestamp reads as a date.** When a field holds one (a `long` or `int`
whose digit count reads as seconds, milliseconds, microseconds or nanoseconds,
between 1980 and 2100), its menu offers **View as date**, with the date beside
it. Choosing it opens the **Dates** panel in the right dock: local time, UTC,
another zone, ISO 8601 and the `$toDate` expression for the field, each ready
to copy.

**Projection returns only the fields you ask for.** The query panel's
*Projection* row includes or excludes fields (nested paths too), and the
browse sends it as `find()`'s projection document, so a large sub-document
stops travelling with every page. `_id` always comes back — the list view
addresses every edit by it — and a **Fields** chip under the toolbar names the
projection while it is on. *Export query results* writes the projected
documents, in the grid's order.

**Anything the conditions cannot say goes in the expression.** Below the
conditions, *JSON expression* takes a filter document in the query tab's own
syntax — `{ qty: { $gt: 3 }, code: /^IMPCR/ }` — ANDed with the conditions and
the search. The panel's *Result* row shows the whole `db.<collection>.find(…)`
the draft would run, projection, sort and page included, and **Open in editor**
hands it to a query tab that runs it as written.

**Collation and index hint live under *Advanced*.** A collation document
(`{ locale: 'es', strength: 1 }`) changes how strings compare in the filter and
the sort alike — the footer's count included — and the hint forces an index by
name. Both appear in the *Result* line as `.collation(…)` / `.hint(…)`, which
the query tab also accepts. **Explain**, beside them, reads the plan the
draft would use (`queryPlanner` verbosity, so nothing runs).

One limit: **a field's key cannot be renamed in place**. A rename is a `$set` of
the new key plus an `$unset` of the old one, and doing that safely needs one
atomic document-level update rather than the per-field writes this view uses.

## Aggregation pipelines and views

A MongoDB view *is* a stored aggregation pipeline, so there is no separate view
editor: **New aggregation** on a collection and **Edit pipeline** on a view
open the same surface.

- **Stages** mode gives one card per stage: pick the operator, write the body,
  drag to reorder, and toggle a stage off without deleting it. **Text** mode is
  the whole pipeline as one array. Switching modes requires the pipeline to
  parse, and text mode has nowhere to keep a disabled stage — you get told
  before it's dropped.
- The **preview** runs as you type, on a debounce, over a bounded sample (the
  **Sample** control), and each stage card shows what *its* prefix of the
  pipeline emitted. So you see where a stage stopped matching, not just the
  final output. **Output per stage** shows or hides those per-card outputs.
- A card is as tall as whichever half needs more room — its body or the
  documents it emitted. Drag the handle under a card to resize it;
  double-click the handle to go back to the automatic height.
- **Result** opens a panel under the stages with the whole pipeline's output:
  the output of the last *enabled* stage, which the header names. Like the
  query editor's results, it can be resized against the stage list. Text mode
  shows the same panel beside the editor.
- **`$out` and `$merge` are refused**, in previews and in saved views alike. The
  preview runs while you type; a write stage would overwrite a real collection
  mid-edit.
- **Save as view** stores the pipeline as a view (`create`), and re-saving an
  open view updates it (`collMod`). Preview output is read-only — a computed
  document has no `_id` to write back through.
- Pipeline text is parsed by the same parser the query editor uses, so
  `ObjectId(…)` in a `$match` stays an `ObjectId` on the round trip. Opening a
  view and saving it unchanged does not quietly stop it matching anything.
  Types with no constructor in the grammar (`Binary`, `Timestamp`, `MinKey`,
  `MaxKey`) fall back to Extended JSON — the documented lossy edge.

## Indexes

**Indexes** on a collection opens a dedicated index manager. MongoDB is the
only driver with one, and not because the others lack indexes: theirs live
inside the structure editor, diffed into `CREATE INDEX` / `DROP INDEX` along
with the rest of the table. MongoDB has no DDL to diff.

- The list is read from the raw `listIndexes` reply, so **everything survives a
  round trip**: per-key direction (`1` / `-1`) and type (`text`, `2dsphere`,
  `hashed`), `unique`, `sparse`, TTL (`expireAfterSeconds`),
  `partialFilterExpression`, `collation`, `weights`, `hidden` — and anything not
  modelled explicitly is kept as source text. Rebuilding `{ createdAt: -1 }`
  from a list of field names would recreate it *ascending*: invisible in
  testing, permanent in the data.
- An index whose keys the picker can't express opens in **raw** mode instead of
  being flattened into something it can show.
- **Edit is drop + create.** MongoDB can't alter an index in place, so the new
  spec is parsed and validated *before* the old one is dropped, and the
  confirmation says the collection runs without that index while the new one
  builds.
- **Hide** is the reversible rehearsal for **Drop**: a hidden index is kept up
  to date but ignored by the planner, so you can measure what dropping it would
  cost and undo it instantly. That is why it sits next to Drop in the menu.
- `_id_` can't be edited, hidden or dropped — the server owns it, and the
  backend refuses it rather than only greying out the button.
- **Size** and **Uses** are best-effort, as above.
- Index writes are **not** exposed over the MCP connector.

## Renaming and moving a collection

**Rename** works on collections (`renameCollection` on the `admin` database),
which is also how a collection *moves*: rename it to `otherDb.name` and the
documents are copied server-side. That takes as long as the collection is big
and needs privileges on both databases, so the dialog says so. Renaming onto an
existing collection errors rather than dropping it.

A cross-database move **closes the collection's open tabs** instead of
retitling them: the destination sits behind a different connection node, and a
retitled tab would keep querying the database the collection just left.

A **view** can't be renamed — recreate it under the new name.

## What isn't there (and why)

| Surface | State |
| --- | --- |
| Structure editor (`ALTER TABLE`-style) | Not applicable. There is no schema to alter; fields are created by writing them. Structure is read-only, indexes have their own manager. |
| `.sql` export / import | Not applicable. A collection exports and imports as **JSON** instead (**Export collection (JSON)** in its context menu). |
| `$jsonSchema` validator editor | Open on the roadmap. Read/write a collection's validator via `collMod`. |
| Multi-document transactions | Open. Needs an explicit `ClientSession` threaded through the CRUD helpers; a replica set is required server-side. |
| `explain` | Open. The aggregation editor previews output but shows no query plan. |
| `mongodb+srv://` through an SSH tunnel | Open. See "Connecting" above. |

`docs/MONGODB_ROADMAP.md` tracks the full done/deferred split with the
implementation hooks for each.

## Over MCP

Every read tool works against MongoDB: `list_databases`, `list_tables`
(collections), `describe_table`, `list_indexes`, `browse_table`, and `run_query`
with the same `mongosh` grammar (reads are `find` / `aggregate` /
`countDocuments` / `distinct`). The write tools work too, gated by the same
per-connection write policy as the SQL drivers. On a connection with no
database bound, pass `schema` — the database name — or the collection list comes
back empty. See [`MCP.md`](MCP.md).

`create_index` and `drop_index` are MongoDB-only tools — on the SQL drivers an
index is created with `CREATE INDEX` through `run_write`, which is more
expressive than any portable form. Read the existing indexes with
`list_indexes` first: on MongoDB each entry carries a `mongo` object with the
real definition, and the column list alone cannot tell `{createdAt: -1}` from
`{createdAt: 1}`.
