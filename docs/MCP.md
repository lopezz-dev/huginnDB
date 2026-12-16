# HuginnDB MCP connector

`huginndb-mcp` is a headless [Model Context Protocol](https://modelcontextprotocol.io)
server that exposes the databases HuginnDB already knows about — the profiles in
`profiles.json`, with passwords read from the OS keychain — to an MCP client such
as Claude Code, Claude Desktop, Cursor, Antigravity, or Codex. The assistant can
then inspect the *actual* state of your databases (schema, sample rows, row
counts, server version, privileges) instead of guessing.

Because it's a standard stdio MCP server with no client-specific code, **any**
spec-compliant MCP client can drive it — the sections below cover the ones
with their own config quirks worth documenting; anything else that speaks MCP
(an editor's built-in agent, a custom harness, …) works the same way once you
point it at the binary.

It is a **separate process**. By default it opens its own pools lazily, on
demand, and only for the connections you explicitly expose — it does not share
the running desktop app's. It *can*, if you turn on **Settings → Connections →
Share pools with the MCP connector**, which gives the whole machine a single
connection budget per server; see [Sharing the app's
pools](#sharing-the-apps-pools). Each exposed connection has a **write
policy** — `read-only` (the default), `data`, or `full` — set per connection in
**Settings → MCP**; reads always work, and writes only succeed when that
connection's policy allows them. See [Security](#security).

See [`MCP_CONNECTOR_ROADMAP.md`](MCP_CONNECTOR_ROADMAP.md) for the design
rationale.

## Quick start

Four steps, once. Nothing here needs a terminal unless you want one.

**1. Install HuginnDB.** The connector ships inside the installer as a sidecar
binary — there is nothing extra to download and nothing to build.

**2. Choose what the assistant may reach.** Open **Settings → MCP** and tick
the connections you want it to see. **Nothing is reachable until you tick
it**, and that is the whole access decision: the AI client's configuration
never names a connection.

**3. Choose what it may do.** Each ticked connection has a write policy in the
same panel:

| Level | What it allows |
| --- | --- |
| `read-only` *(default)* | Reads only. Every write tool is refused. |
| `data` | Adds `INSERT` / `UPDATE` / `DELETE`. No schema changes. |
| `full` | Adds `CREATE` / `DROP` / `ALTER`, views and indexes. |

Leave everything at `read-only` until you have a reason not to. Both this and
step 2 are re-read on **every call**, so you can change your mind later
without restarting anything. So is the connection itself: edit one in
HuginnDB (another database, host or user) and the connector's next call uses
the new settings. If that connection is open in the app while the
[bridge](#sharing-the-apps-pools) is on, the connector asks you to reconnect it
there first, rather than closing it out from under your tabs.

**4. Point your client at it.**

- **Claude Code** — click **Add to Claude Code** in Settings → MCP. That is the
  whole step. (It runs `claude mcp add` for you; see
  [Claude Code (CLI)](#claude-code-cli) to do it by hand.)
- **Claude Desktop** — download the `.mcpb` from the
  [latest release](https://github.com/lopezz-dev/huginnDB/releases) and drop it
  into **Settings → Extensions**. See
  [Claude Desktop (one-click extension)](#claude-desktop-one-click-extension).
- **Anything else** — copy the JSON snippet from Settings → MCP into your
  client's config. It contains a path and nothing else, so it is the same on
  every machine and you paste it once.

**Check it worked.** Ask the assistant: *"with huginndb, list my connections,
then list the tables in \<name\> and show me 5 rows of the first one."* If it
answers with real table names, you are done.

### Coming from a setup made before 1.21

Your existing configuration keeps working exactly as it is — no action
required. But it is worth knowing what changed, because the old way is no
longer the good way.

The exposed connections used to live in the client's own config as
`--connections <uuid>,<uuid>`, which is why adding a connection meant editing
that file (per client) and restarting it. That list now lives in the app, in
step 2 above.

**A client launched with `--connections` is pinned to that list** and ignores
the checkboxes, deliberately: an argument you typed outranks a checkbox, in
both directions. To switch a client over to the checkboxes, remove the flag
from its config — the command becomes a bare path — and tick what you want in
Settings → MCP. To keep one client deliberately narrower than the rest, leave
the flag; see [Pinning one client to a fixed
set](#pinning-one-client-to-a-fixed-set).

One behaviour change to know about: `run_query` no longer accepts statements
that write. Those go to `run_write`, and the refusal says so.

## Getting the binary

**Packaged installs (the normal case):** `huginndb-mcp` ships as a Tauri
sidecar, installed right next to the main executable — nothing to build.
Open **Settings → MCP** in the app: it shows the resolved path, lets you pick
which saved connections to expose, and generates ready-to-paste config for
Claude Code / Claude Desktop / other clients. The rest of this doc is the
reference for what that panel gives you, plus clients it doesn't generate a
snippet for (Codex).

**Linux AppImage.** An AppImage runs from a temporary mount
(`/tmp/.mount_Huginn…`) that is renamed on every launch and removed when the
app closes, so the sidecar inside it has no path a client could keep. From an
AppImage, Settings → MCP therefore gives the `.AppImage` file itself plus a
`--mcp` argument, which starts the connector inside the image:

```bash
claude mcp add huginndb -s user -- /path/to/HuginnDB.AppImage --mcp
```

```json
{ "mcpServers": { "huginndb": { "command": "/path/to/HuginnDB.AppImage", "args": ["--mcp"] } } }
```

That path survives restarts and in-app updates (which replace the file in
place). Moving or renaming the `.AppImage` breaks it, as it would any path;
Settings → MCP then shows the registration as out of date and offers
**Update registration** (see [Claude Code](#claude-code-cli)). Anything else you pass (`--connections`, `--read-only`, …)
goes after `--mcp`.

**Staying up to date without opening the app.** On Windows, HuginnDB installs
new versions in the background: a scheduled task checks at sign-in and another
once a day, and installs quietly with the same signed feed the app uses. The
connector updates with it — including the one inside the Claude Desktop
extension, which hands its sessions to this copy. It waits while HuginnDB is
open, and the daily check also waits while an AI client has the connector
running; the sign-in check installs regardless, so if a client loses the
connector afterwards, restart the client. Settings → About → **Background
updates** turns it off and shows which mechanism is in force on the machine;
where a domain administrator forbids scheduled tasks it falls back to a
startup entry, and where that is forbidden too it says so and leaves updates
to the in-app button. If an update has been waiting for more than a day, the
connector's instructions say so and the AI tool passes it on; the connector
learns that from what the app recorded, and never contacts the update feed
itself. `huginndb.exe --update` runs the same check by hand.

**Building from source (development only):** the connector lives in its own
workspace crate (`src-tauri/mcp-server/`), kept out of the desktop app's own
`Cargo.toml` so a normal `pnpm tauri:build` never compiles or bundles it on
its own (see the tauri-bundler multi-`[[bin]]` gotcha in `CLAUDE.md` for why;
the release workflow stages it separately as the sidecar). Build it
explicitly:

```bash
cd src-tauri
cargo build --release -p huginndb-mcp
# binary at: src-tauri/target/release/huginndb-mcp[.exe]
```

## Configuring a client

Every client points at the connector's **absolute path** — get it from
Settings → MCP in a packaged install, or see [Getting the
binary](#getting-the-binary) for a source build (on Windows,
`…\target\release\huginndb-mcp.exe`).

**Which connections it can reach is picked in the app**, not in the client
config: open **Settings → MCP** and tick them. The connector re-reads that
choice from `profiles.json` on every call, so exposing one more connection is a
checkbox — no config to edit, no client to restart. Nothing is exposed until you
tick it.

That is why none of the snippets below carry a connection id: they are the same
on every machine, and you paste them once. (Before 1.21 the exposed set lived
here as `--connections <uuid>,<uuid>`; those configs keep working — see
[Pinning one client to a fixed set](#pinning-one-client-to-a-fixed-set).)

**Addressing a connection in a prompt.** Every tool takes the connection's
**name** as shown in HuginnDB — *"with huginndb, list the tables in Producción
MySQL"* — or its profile id. `list_connections` reports both. Names are matched
case-insensitively; if two exposed connections share one, the connector says so
and asks for the id instead of guessing.

### Claude Code (CLI)

**Settings → MCP has an "Add to Claude Code" button** that runs exactly this
for you, when the `claude` CLI is on your `PATH`. Clicking it twice is
harmless — it reports that the server is already registered rather than
failing. Undo it with `claude mcp remove huginndb`.

The panel also reads what Claude Code has registered as `huginndb` (from
`~/.claude.json`, or `$CLAUDE_CONFIG_DIR/.claude.json`; it never runs the CLI
just to look). When that registration is this connector at a command this
install no longer uses — an AppImage registered by an earlier version, which pointed
into a temporary mount, or an install that moved — it says so and offers
**Update registration**. That runs `claude mcp remove huginndb -s user` and
then the `add` above, keeping any arguments you had added (`--connections`,
`--read-only`, …); if the `add` fails, the old entry is put back. A different
server that happens to be called `huginndb` is shown and left alone.

The same thing by hand:

```bash
claude mcp add huginndb -s user -- /absolute/path/to/huginndb-mcp
```

- The `--` separates the server's command+args from `claude`'s own flags.
- `-s user` makes it available in every project; use `-s local` (the default)
  for just the current repo.
- Check it with `/mcp` inside a session, then try *"with huginndb, list the
  tables in `<name>` and show me 5 rows of the first one"*.

Equivalent hand-written config (`~/.claude.json`, or a project `.mcp.json`):

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/absolute/path/to/huginndb-mcp",
      "args": []
    }
  }
}
```

### Claude Desktop (one-click extension)

Each release attaches an **MCP Bundle** — `huginndb-mcp-<version>-win32.mcpb`
(and a `-linux` one) on the
[releases page](https://github.com/lopezz-dev/huginnDB/releases). Download it and
open Claude Desktop's **Settings → Extensions**, then drag the file in or use
*Install extension*. No path to copy and no JSON to edit.

The bundle carries its own copy of the connector, but it is not standalone:
**HuginnDB must be installed on the same machine**, because that is where the
connection profiles and their keychain entries live. Which connections it may
reach is still Settings → MCP in the app, and still re-read per call — the
extension has no settings of its own, which is the point.

**Install the extension once; updates arrive with the app.** On Windows the
bundle's copy hands the session to the connector installed next to
`huginndb.exe` (found through the installer's uninstall key, then
`%LOCALAPPDATA%\HuginnDB\`), so updating HuginnDB updates what Claude Desktop
runs, down to the managed policy that connector enforces. The bundle's own copy
serves the session only when no installed one is found. `HUGINNDB_MCP_PATH`
names a different installed copy, or, set but empty, turns the hand-over off.

Prefer the manual route below if you want one client pinned to a subset of
connections with `--connections`, which the bundle does not pass.

### Claude Desktop (manual)

Settings → Developer → **Edit Config** opens `claude_desktop_config.json`
(`%APPDATA%\Claude\` on Windows, `~/Library/Application Support/Claude/` on
macOS). Add the server and **restart the app**:

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "C:\\path\\to\\huginndb-mcp.exe",
      "args": []
    }
  }
}
```

On Windows, double the backslashes in the JSON path (`\\`).

### Cursor

Cursor reads MCP servers from a `mcp.json` with the same `mcpServers` shape as
Claude Desktop — either `.cursor/mcp.json` in a project root (scoped to that
project) or `~/.cursor/mcp.json` (global, every project):

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/absolute/path/to/huginndb-mcp",
      "args": []
    }
  }
}
```

You can also add it from Cursor's Settings → MCP UI ("Add new global MCP
server") if you'd rather not hand-edit the file. Either way, the JSON snippet
Settings → MCP generates in the app pastes in as-is.

### Antigravity (Google)

Antigravity — Google's Gemini-powered agentic IDE — uses the same
`mcpServers`/`command`/`args` shape. Rather than hunting for the config file
(its location has moved between Antigravity releases), add the server from
the UI: **Agent panel → "…" menu → MCP Servers → Manage MCP Servers → View
raw config**, then paste:

```json
{
  "mcpServers": {
    "huginndb": {
      "command": "/absolute/path/to/huginndb-mcp",
      "args": []
    }
  }
}
```

Save and hit refresh in the Installed MCP Servers list. (Antigravity's one
real divergence from Cursor/Claude Desktop is remote HTTP servers, which use
`serverUrl` instead of `command`/`args` — doesn't apply here, since
`huginndb-mcp` is a local stdio process.)

### Codex CLI

Codex reads MCP servers from `~/.codex/config.toml` (TOML — not Claude's JSON).
Add a `[mcp_servers.<name>]` table:

```toml
[mcp_servers.huginndb]
command = "C:\\path\\to\\huginndb-mcp.exe"
args = []
# optional: startup_timeout_sec = 20
```

Or add it from the CLI (stdio servers take a `--`-separated command):

```bash
codex mcp add huginndb -- /absolute/path/to/huginndb-mcp
```

The tools then show up under the `huginndb` server inside Codex.

## Command-line flags

| Flag | Default | Meaning |
| --- | --- | --- |
| `--connections <a,b,c>` | *(none)* | Pin this client to exactly these profile ids, ignoring the Settings → MCP checkboxes. Without the flag the server defers to those checkboxes and re-reads them per call, which is the normal setup. `--connections ""` pins an empty set — an explicit "expose nothing". |
| `--max-rows <n>` | *(none)* | Replace the **default** row limit (Settings → MCP → *Rows per call*, 200) for this client only. A connection with its own limit keeps it. See [Row limit](#row-limit). |
| `--read-timeout-secs <n>` | `180` | Time one call's reads may take in all, under the connection's MCP timeout. Set it below your client's own limit; it cannot exceed 300. See [Reads](#reads-the-same-timeout-and-a-client-that-gives-up-stops-them). |
| `--max-connections <n>` | `2` | Budget per **server**, within this process. See [Connection footprint](#connection-footprint) — the default is deliberately well below the desktop app's. A connection that pins its own limit in HuginnDB still wins when it is the stricter of the two. |
| `--read-only[=true\|false]` | `false` | Global kill-switch: force **every** connection to read-only regardless of its saved write policy, and take the eight write tools off `tools/list` entirely — they could only refuse, and a tool the model never sees is a turn it never wastes. A quick way to expose the connector in a guaranteed-safe mode without touching any profile. |
| `--allow-writes` | — | **Deprecated and ignored.** Writes are now governed per connection by the write policy set in Settings → MCP (see [Security](#security)); this flag no longer grants anything and only prints a one-time deprecation notice. |

Flags accept both `--flag value` and `--flag=value`.

### Pinning one client to a fixed set

`--connections id1,id2` overrides the Settings → MCP checkboxes for that client
only, for the life of the process. Use it when one client should see a narrower
set than the rest — a scratch agent restricted to a staging database, say — or
to keep a pre-1.21 config working unchanged.

The pin is absolute in both directions: ticking a connection in the app will not
widen a pinned client, and unticking one will not narrow it. An argument the
user typed outranks a checkbox, so the only way to change what a pinned client
sees is to edit its config and restart it — which is exactly the friction the
checkboxes exist to remove, so prefer them unless you specifically want one
client held to a different set.

Find a profile id in Settings → MCP, or in `profiles.json` in your platform
config dir (`%APPDATA%\HuginnDB` on Windows, `~/.config/HuginnDB` on Linux,
`~/Library/Application Support/HuginnDB` on macOS) — it's the `id` field, not
the display `name`.

## Connection footprint

The connector is a **separate process** from the HuginnDB desktop app, with its
own connection pools. It does not share the app's. That has a consequence worth
knowing before you point it at a database somebody else is also using:

- Every MCP client that has `huginndb-mcp` configured spawns **its own copy**.
  Claude Code and Claude Desktop configured against the same profile means two
  processes, each with its own pool.
- Those pools are additional to the desktop app's, to your IDE's data source,
  and to any application backend pointing at the same server. They all count
  against the same server-side `max_connections`.

Two defaults keep that bounded:

- **`--max-connections` defaults to `2`** per exposed connection, rather than
  the desktop app's `5`. MCP is request/response over stdio and tools are
  dispatched one at a time, so a bigger pool buys nothing here. It is also a
  *per-server* budget within this process: two exposed connections pointing at
  the same host share it rather than getting one each.
- **Idle connections are closed after 5 minutes** with no tool call. The
  connector is long-lived but its work is bursty; a connection opened for one
  question is not held for the rest of the week. It reopens transparently on
  the next call. This holds in both modes — when the connector owns the pool
  and when the app does on its behalf (see below); before 1.21 the second case
  never released anything.

### Sharing the app's pools

If the desktop app is running, it can serve the connector's queries out of its
*own* pools instead — turn on **Settings → Connections → Share pools with the
MCP connector**. Then:

- The whole machine has one budget per server. The app owns every connection;
  the connector (and every other connector, one per MCP client) opens none.
- The connector's activity shows up in the app's **Console** live — every
  browse, query and write, as it happens — instead of only in `mcp-audit.log`
  after the fact. Writes are still audited to that file too.
- The write policy is re-checked by the app, independently of the connector's
  own check.
- A connection the connector asks for is **not** treated as one you opened. It
  takes the smaller, database-view-sized share of the server's budget rather
  than a full desktop connection's, gets no keepalive heartbeat, and is closed
  once it has been idle for **Settings → Connections → Close idle connector
  connections after** (5 minutes by default, matching what the connector does
  to its own). If you later connect to that same connection yourself, the app
  adopts it: it becomes an ordinary connection of yours, heartbeat included, and
  stops being closed automatically.
- **Settings → Connections shows how many of the app's connections the
  connector opened**, next to the bridge toggle. Worth knowing about, because no
  window lists them in the connection tree — a window only shows connections it
  opened itself.

It is **off by default**, because it opens a listener (loopback only,
token-protected) that fronts every database you have saved. When the app isn't
running — or the setting is off — the connector opens its own pools exactly as
described above, and says so on stderr if it loses the app mid-session.

If a server is still tight, set a per-connection ceiling in HuginnDB
(Settings → Connections, or the connection's own **Max connections** field).
It is stored in `profiles.json`, which this connector reads, so it applies to
the sidecar with no extra configuration. Settings → Connections also shows how
many pools the desktop app is holding right now, and **Release idle pools**
closes both the per-database ones and every connection opened for the
connector — leaving only the connections you opened yourself.

## Tools

| Tool | What it does |
| --- | --- |
| `list_connections` | Which databases this server is allowed to reach, with each one's write policy, row limit and, under a managed policy that narrows them, `policy_limits` (see [below](#what-the-managed-policy-allows-told-up-front)). |
| `list_databases` | Databases / schemas / catalogs on a connection. |
| `list_tables` | Tables and views, with approximate row counts and sizes. |
| `describe_table` | Full structure: columns, types, nullability, PK, FKs, indexes. Works on a view too, and adds a `view` object with the view's definition when the relation is one — `query` (the SELECT body) on SQL, `viewOn` + `pipeline` on MongoDB. Under a managed policy that narrows what the AI may do on the relation, adds `policy_limits` (`can`, `writable_columns`). |
| `list_indexes` | Indexes on a table and the columns each covers. On MongoDB each entry also carries a `mongo` object with the full definition — per-key direction and type, `sparse`, TTL, partial filter, collation, weights, size and usage. Read it before recreating an index: the column list alone cannot tell `{createdAt: -1}` from `{createdAt: 1}`. |
| `run_query` | Run a single **read-only** statement (SQL for Postgres/MySQL/SQLite/SQL Server, mongosh-style for MongoDB). Anything that writes is refused here whatever the policy says. |
| `run_write` *(write)* | Run a single statement that **changes** the database. DML needs `data`, DDL needs `full`. A read is refused here too — it belongs in `run_query`, which needs no write permission. |
| `run_queries` | Run several **read-only** statements in one call, each as `run_query` would. One that fails is reported in its own slot and the rest still run. Rows share one budget: the connection's [row limit](#row-limit). |
| `running_queries` | The AI's reads in flight on a connection — from any MCP client and the AI panel — oldest first: `query_id`, `state` (`queued` or `running`), `elapsed_ms` and the start of the SQL. Never other sessions on the server. |
| `cancel_query` | Stop one of those reads by its `query_id`. Its session is closed and the server told to stop the statement; its own call ends saying it was stopped. Reaches only AI reads on that connection, so it works on read-only connections too. Answers `stopped` or `not_found`. |
| `run_writes` *(write)* | Apply several row writes (`INSERT`/`UPDATE`/`DELETE`) in **one transaction** — all land or none do. Each write can carry `expect_rows`; `verify` reads run after the commit and come back in the same reply. Requires `data` or `full`. See [Batching](#batching-fewer-calls-fewer-tokens). |
| `run_script` *(write)* | Run a whole SQL script — a migration, a `.sql` file — on **one pinned session**, in order, so temporary tables and `SET`s carry to the end of the script. SQL Server runs it `GO` batch by `GO` batch, so a `DECLARE`d variable lives for its batch, as in SSMS. One transaction by default. Pass it inline as `sql` or as a local file `path`. Requires `data`; any DDL, temporary tables included, requires `full`. Not MongoDB. See [Scripts](#scripts-temporary-tables-and-migrations). |
| `browse_table` | Browse one page of rows without writing SQL. |
| `server_version` | The connected engine and version. |
| `list_users` / `list_privileges` | Server-side users/roles and their grants. |
| `pulse_health` | Live vital signs — queries/s, connection pressure, cache hit rate — normalised to one metric catalogue regardless of engine. MySQL and MongoDB only. |
| `pulse_metrics` | One metric's stored history from Pulse's on-disk sampler, oldest first. Empty unless the connection has Pulse's history sampler turned on in Settings. |
| `pulse_top_queries` | Statements the server has spent the most time on, each carrying a runnable `sample` when one is available. |
| `pulse_explain` | How the server executes one read-only statement — your own, or a `pulse_top_queries` row's `sample`. By default the plan, without running it. On MongoDB, pass the statement without `.explain()` (`run_query` refuses that form and points here); `verbosity: "executionStats"` runs it and reports what each stage examined and how long it took, bounded by the connection's operation timeout. MySQL returns the plan only. SQL Server returns its **estimated** plan, summarised — statement cost, the operators as a tree with estimated rows, the biggest scans with rows read and table size, missing indexes and warnings — read on a session that is closed afterwards; it needs the `SHOWPLAN` permission. Estimated costs leave out per-row work in scalar functions such as `DECOMPRESS`, so weigh that by the rows a scan reads. Call it before a read that may be heavy: it costs milliseconds. Refuses anything that isn't read-only, single-statement, and not itself `EXPLAIN`/`ANALYZE`. |
| `pulse_storage` | The connection's biggest relations, largest first, split into data / index / free space. |
| `pulse_sessions` | Every session or operation currently open on the server, with a best-effort blocking chain on MySQL. |
| `pulse_index_usage` | Index usage across the biggest relations, least-read first — the fastest way to spot an index nobody reads. |
| `insert_row` *(write)* | Insert one row (values as text; database defaults for omitted columns). Requires `data` or `full`. |
| `update_cell` *(write)* | Update one column of the single row addressed by its full primary key. Requires `data` or `full`. |
| `delete_rows` *(write)* | Delete one or more rows, each addressed by its full primary key. Requires `data` or `full`. |
| `save_view` *(write)* | Create a view, redefine an existing one, or rename one. Pass just `name` and `query` — it reads the current definition itself to work out which. `preview: true` returns the statements without running them, and is a read. Requires `full`. |
| `drop_view` *(write)* | Drop a view. Refuses anything that isn't one. Requires `full`. |
| `create_index` *(write)* | **MongoDB only.** Create one index. `keys` is source text (`{createdAt: -1}`, `{location: "2dsphere"}`), plus the usual options — unique, sparse, hidden, TTL, partial filter, collation, text weights, and an `extraOptions` escape hatch. Requires `full`. |
| `drop_index` *(write)* | **MongoDB only.** Drop one index by name. `_id_` is refused. Requires `full`. |

`list_connections` reports each connection's effective write policy so the
assistant knows up front what it may do.

Every tool also carries a **title** and MCP **annotations** — `readOnlyHint`
for the eighteen that only read, and `destructiveHint` / `idempotentHint` on
the ten that write (`insert_row` and `create_index` are marked additive
rather than destructive). Clients use these to decide how much friction a call
deserves, so a `list_tables` no longer looks as risky as a `delete_rows`.

Reading and writing are **two tools** — `run_query` and `run_write` — rather
than one that spans both. A client's permission rules key on the tool name, so
a single statement runner made "let the SELECTs through, ask me about the rest"
impossible to express, and forced the annotation to describe the more dangerous
of the two tiers. Split, both are honest constants that no policy change can
make stale: `run_query` is `readOnlyHint`, `run_write` is `destructiveHint`.
Each refuses the other's traffic and names the tool to use instead.

### Row limit

Every result an assistant gets is bounded, so one call cannot pour a whole
table into the model's context: `run_query`, `run_write`, `browse_table`, and a
whole `run_queries` or `verify` list together. The limit is resolved per call,
so a change applies to the next call without restarting the client:

1. the connection's own limit — the number next to it in **Settings → MCP**
   (blank follows the default);
2. otherwise `--max-rows`, if the client's command line has it;
3. otherwise the default in **Settings → MCP → Limits → Rows per call**: **200**.

It is clamped to 1–10,000, and a managed policy's `mcpMaxRows` (see
`POLICY.md`) can lower it but never raise it. `list_connections` reports each
connection's limit as `max_rows`, so an assistant can size a query before it
runs one.

**Why 200, and not the 1000 of earlier versions.** The limit exists to keep a
result inside the model's context, and 1000 did not: Claude Code turns down an
MCP tool result over 25,000 tokens by default, and a thousand rows of an
ordinary ten-column table are several times that — so the old default produced
a result the client discarded rather than a shorter one the model could use.
Two hundred such rows are roughly 10–15,000 tokens. Raise it for a connection
whose rows are narrow, lower it for one with wide JSON or text columns.

**What a cut result says.** Besides `"truncated": true`, it carries the limit
and a sentence naming the setting that chose it and what to do instead:

```json
{"columns":[…],"rows":[…],"truncated":true,"row_limit":200,
 "notice":"Only the first 200 rows are shown: the MCP row limit is 200, set by the default limit in HuginnDB → Settings → MCP. Do not treat this as the complete result — aggregate (COUNT/GROUP BY), filter, or page with LIMIT/OFFSET (.skip()/.limit() on MongoDB)."}
```

`browse_table` pages instead of cutting: a page the limit bounded says so and
gives the `offset` of the next one. A result that was not cut has neither field.

### What the managed policy allows, told up front

`write_policy` says what the connection's own MCP setting allows. Under a
managed policy (see `POLICY.md`) the AI's role can allow less: fewer
operations, no free-form queries under a rule that names databases or tables,
no Pulse or session tools without `monitor`, only some columns for a write.
Without being told, a model finds that out by trying, and each refused call
is a turn the person pays for. So the two tools a model calls before acting
say it:

- **`list_connections`** adds `policy_limits` to a connection the policy
  narrows:
  - `can`: the operations left once the policy and `write_policy` are both
    applied, when that is less than `write_policy` alone allows. It is an
    upper bound for the connection's own database, and one table may allow
    less.
  - `free_queries`: `"none"` when only the table tools work (list, describe,
    browse and the row writes the rule allows), or `"mongo_reads"` when a
    MongoDB read still runs, judged by the collections it names.
  - `monitor: false`: the Pulse tools, `running_queries`, `list_users` and
    `list_privileges` are refused.
- **`describe_table`** adds `policy_limits` for that relation:
  - `can`: as above, for this relation.
  - `writable_columns`: `insert` and `update`, the columns `insert_row` may
    give a value to and `update_cell` may change, when that is fewer than all
    of them.

```json
{"id":"…","name":"ERP","write_policy":"full","max_rows":200,
 "policy_limits":{"can":["select","insert"],"free_queries":"none","monitor":false}}
```

Nothing is added when the policy narrows nothing, so a machine without one
pays no tokens for it. The fields are advice. Every request is still checked
on its own, by the write policy and by the managed policy, whatever they say.
Each answer is taken from the same check that judges the request: a
relation's verbs and columns are asked of it verb by verb and column by
column. Nothing names a rule's patterns, its `deny` list or a table the role
hides: a relation's writable columns are its own column names, resolved
against the policy.

### Batching: fewer calls, fewer tokens

Every tool call is a model turn, and every turn pays again for the whole
conversation so far — so on a subscription plan, the number of calls weighs
more than what each one returns. An agent that changes a few settings rows one
`run_write` at a time, and then re-reads each one to check it landed, spends
most of its budget on the round trips. Two tools do the same work in one call
each:

- **`run_queries`** takes a list of reads and returns one result per read, in
  order. A read that fails comes back as `{"error": "…"}` in its slot without
  stopping the others; a statement that writes is refused in its slot and not
  run.
- **`run_writes`** takes a list of row writes and runs them in **one
  transaction** on one session: either every write is applied or none is, so
  there is never a half-applied list to go and inspect.
  - `expect_rows` on a write states how many rows it must touch. An `UPDATE`
    whose `WHERE` matches nothing — a mistyped key, the usual reason to re-read
    — rolls the whole batch back with a message naming the write and the count.
  - `verify` is a list of reads run **after the commit** and returned in the
    same reply, so checking the result costs no extra call. They run exactly as
    `run_query` would, read-only transaction included, and one that fails never
    turns the reply into an error — the writes did land.
  - Refused, with the reason: more than 50 writes, an entry holding more than
    one statement, `BEGIN`/`COMMIT`/`SET`/`USE` and the like (the tool owns the
    transaction), a read (it goes in `verify`), a schema change (MySQL commits
    around every DDL statement, so it could not be atomic — use `run_write`), and
    an `UPDATE`/`DELETE` with no predicate.
  - **MongoDB** runs the writes in order with no transaction and stops at the
    first failure; the reply says `"atomic": false` and an error says which
    writes had already been applied. On **MySQL** the atomicity is as real as
    the table's storage engine: InnoDB honours it, MyISAM does not.

A reply from `run_writes` looks like this:

```json
{"atomic":true,"rows_affected":[1,1],"total_affected":2,"verify":[{"columns":[{"name":"v","data_type":"TEXT"}],"rows":[["on"]],"rows_affected":1,"elapsed_ms":0,"total":null,"truncated":false}]}
```

### Scripts: temporary tables and migrations

Every other tool takes whichever pooled session is free, so session state does
not survive from one call to the next: a `CREATE TEMPORARY TABLE` (or T-SQL
`#staging`) made by one `run_write` is usually gone — or on another session —
when the next call looks for it, and a `SET` is lost the same way. That made it
look as if HuginnDB "does not support temporary tables or batches", and an
assistant would rewrite a migration into single statements full of CTEs.

**`run_script`** runs a whole script on **one session**, in order, and answers
in one reply:

- **The script**, as `sql` (statements separated by `;`; a line holding only
  `GO` separates too, so SQL Server scripts run as saved), or as `path` — the
  absolute path of a local `.sql` file, which the connector reads itself so a
  large migration never passes through the conversation. UTF-8, with or without
  a BOM, and UTF-16 with a BOM (what SQL Server Management Studio saves). Up to
  10 000 statements and 16 MB per call.
- **One transaction by default**: `BEGIN` before the first statement, `COMMIT`
  after the last, and a rollback at the first failure, with an error naming the
  statement and its line. `BEGIN`/`COMMIT`/`SAVEPOINT`/`SET autocommit` inside
  the script are refused in this mode. With `"transaction": false` the script
  runs exactly as written — its own transaction control included — and a
  failure reports how many statements before it ran and stay applied.
- **On SQL Server the unit is the `GO` batch**, as in SSMS and `sqlcmd`: each
  batch goes to the server whole, so `DECLARE`d variables, `IF`/`WHILE`/
  `BEGIN … END` and `BEGIN TRY … END CATCH` work inside it, and a variable does
  not reach the next batch. What lives on the session — `#temp` tables, `SET`s,
  the transaction — crosses batches. The checks still read every statement:
  one DDL statement anywhere in a batch (an `EXEC` included, even with no `;`
  before it or inside an `IF`) makes the script need `full`. In transaction
  mode the script runs with `XACT_ABORT ON`, so a `THROW` or any error rolls
  everything back; `COMMIT`/`ROLLBACK` inside an `IF` or `CATCH` is refused, as
  a bare one is. A batch of several statements reports its result sets but not
  its row counts (the plain-batch protocol does not carry them): it is counted
  in `uncounted_batches` and left out of `total_affected`. A failure names the
  batch and the line SQL Server reports, in the script's own numbering.
- **On MySQL**, a persistent schema change (and `LOCK TABLES`) commits
  implicitly, which would split the transaction, so in transaction mode it is
  refused with a pointer to `"transaction": false`. `CREATE/DROP TEMPORARY
  TABLE` does not commit on MySQL and is fine either way.
- **Results**: every `SELECT` in the script returns its rows (all of them share
  one budget: the connection's [row limit](#row-limit); a cut result carries
  `row_limit` and a `notice`), tagged with the statement index and line; writes are
  summed into `total_affected`. Per-statement counts are left out — on a
  migration they are thousands of numbers nobody reads.
- **The session is closed afterwards**, never returned to the pool, so
  temporary tables, `SET`s, a `USE` or a transaction the script left open never
  leak into the next call or into the app's grid.

The tier is the script's: row writes need `data`, and **any DDL needs `full` —
temporary tables included**. That is a decision (ADR #121), not an oversight: a
temporary table cannot change the persistent schema, but the policy stays a
plain reading of the statement and a `data` connection keeps meaning "rows
only". A script that only reads is refused — `run_queries` runs those in the
read-only transaction every AI read gets. Executable comments (`/*!40101 … */`,
common in `mysqldump` output) are checked as MySQL runs them. `DELIMITER` is a
`mysql` client command, not SQL, and is refused: send a routine whose body
holds `;` through `run_write`. **MongoDB** is refused — it has no session
objects to pin; `run_writes` runs a list of MongoDB writes in order.

```json
{"transaction":true,"statements":6,"total_affected":8,"results":[{"statement":4,"line":5,"columns":[{"name":"n","data_type":"INTEGER"}],"rows":[[3]],"rows_affected":1,"elapsed_ms":0,"total":null,"truncated":false}]}
```

### Long scripts: the timeout, and what happens when it runs out

`run_script` and `run_writes` run for at most **300 seconds** unless both of
these say otherwise:

- **the call** asks for more with `timeout_seconds`;
- **the connection** allows it. Its ceiling is the second number next to it in
  HuginnDB → Settings → MCP, in seconds (blank means 300, and at most a day).
  It is local, like the write policy, so a shared origin never raises or
  lowers it.

The call gets the smaller of the two. Raising the ceiling alone lengthens
nothing, so turn it up only on the work copies where a load may take hours.

When the time runs out, HuginnDB **cancels the statement on the server**, rolls
the transaction back, and returns an error that names the statement, the
timeout applied, and what became of the work:

| Situation | What the error says | Certain? |
| --- | --- | --- |
| SQL Server, in `run_script`'s own transaction (the default) or `run_writes` | Nothing was committed. Either the server acknowledged the cancel (a TDS Attention) and the rollback confirmed `@@TRANCOUNT` is 0, or the session was closed, which makes SQL Server abort the request and roll it back. | Yes |
| SQL Server, `transaction: false` | The statement in flight was stopped and undone. What the statements before it changed stays, except inside a transaction the script itself had opened, which is rolled back. | Yes |
| Postgres, MySQL, SQLite, in a transaction | The session was closed with the transaction open, so the server rolls it back and nothing was committed. | Yes |
| Postgres, MySQL, SQLite, `transaction: false` | The session was closed, but the statement in flight **may still complete** on the server. Check before running it again. | No |

The deadline covers the statements, never the `COMMIT`. If every statement
finishes in time, the script is committed however long that takes, so a
timeout can never land between "COMMIT sent" and "reply received". The audit
log opens every script with a `-- timeout 300 s (default)` line, and a cut-off
one ends with `CANCEL (…)` and the verdict.

**Your MCP client has its own limit, and it is usually the tighter one:**

- **Claude Code** waits up to the server's `"timeout"` (in ms, in its
  `.mcp.json` entry; without one, `MCP_TOOL_TIMEOUT`, about 28 hours by
  default). A stdio server that sends no progress is also cut off by the idle
  limit `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT`, 30 minutes by default. HuginnDB
  does not send progress yet, so an hour-long load needs both raised, for
  example `"timeout": 4200000` and `CLAUDE_CODE_MCP_TOOL_IDLE_TIMEOUT=0`. After
  two minutes Claude Code moves the call to the background instead of blocking
  the conversation.
- **Claude Desktop** has been reported to give up after about 60 seconds on a
  local server, and the limit cannot be changed. Long loads do not belong there.

A client that gives up does not stop HuginnDB: the call runs to its own
timeout, commits or rolls back, and the reply goes nowhere. Keep
`timeout_seconds` below the client's limit, and the error that comes back will
be HuginnDB's, with the outcome in it.

An **asynchronous mode** (start a script, get an id back, ask for its status)
would remove the dependence on the client's patience. It is not built yet.

### Reads: the same timeout, and a client that gives up stops them

A read gets **180 seconds** by default: the MCP server's `--read-timeout-secs`,
held under the connection's MCP timeout (300 seconds, or less if the
connection's ceiling is lower). The 180 is there to finish before the client
gives up: one client tried in practice abandons a call after 240 seconds
without cancelling it, and a read that went on to 300 loaded the server for a
minute for nobody. Lower it if your client waits less; it cannot go above 300.
A read takes no `timeout_seconds`. A read that runs this long usually has a
bad plan, and the answer is to make it cheaper, not to give it longer.

The time belongs to the **call**, not to each statement: `run_queries` gives
its whole list one read time, each statement gets what the ones before it
left, and once it is spent the rest come back as `{"skipped": "not run: …"}`
without being sent. Before, each statement had the full limit, so a list of
four slow reads could hold the client four times longer than it would wait.

**Reads at once, per connection.** A model's parallel calls reach the app
side by side, each on a connection of its own. Reads against different
databases do not wait for each other. Against one connection, at most **2**
AI reads run at once — MCP clients and the AI panel together — and the rest
wait their turn. Change the limit per connection in Settings → MCP (the third
number, 1 to 16); keep it low against a production server.

The wait counts against the read's time. A read whose time runs out while it
waits is never sent: it comes back `not_started`, saying how many slots the
connection has. A read that waited says so with `queued_ms`. Send heavy reads
one by one.

**A read can be stopped.** `running_queries` lists the AI's reads on a
connection, queued or running, by `query_id`. `cancel_query` stops one: a
queued read is never sent, and a running one is stopped where it runs, as
when its time runs out (the table below). The call that sent it ends with
`query stopped (not applied): query q-… was stopped by cancel_query`. When a
read comes back `still_running` or `unknown`, stop it this way instead of
sending more work on top of it.

Every read is named. `run_query` and each `run_queries` slot carry a
`query_id`, and when the time runs out the error's `data` (or the slot's
`timeout`) says how it ended:

```json
{
  "query_id": "q-3f9c0a1b2c4d",
  "connection_id": "tiles-bc13",
  "sql_head": "SELECT o.[Object ID] FROM [Object Metadata] o WHERE …",
  "elapsed_ms": 180012,
  "limit_secs": 180,
  "state": "cancelled",
  "verdict": "The session was closed, and SQL Server stops the request …"
}
```

| `state` | Meaning |
| --- | --- |
| `not_started` | No session came free in time; the statement was never sent. Safe to run again later. |
| `cancelled` | The server stopped it (see the table below). |
| `still_running` | It goes on (SQLite waiting on a lock). Do not run it again yet. |
| `unknown` | The stop was sent but not confirmed; the server may run it until it next writes to the client. Do not run it again yet. |

When the time runs out, HuginnDB **stops the statement on the server** and
closes its session, which never goes back to the pool:

| Driver | How it is stopped |
| --- | --- |
| SQL Server | The session is closed (or the server acknowledges a cancel), and SQL Server aborts the request of a client that disconnects. |
| Postgres | `pg_cancel_backend` on the read's own backend, from another connection. |
| MySQL / MariaDB | `KILL QUERY` on the read's own connection id, from another connection. |
| MongoDB | The operation carries a `maxTimeMS`, so the server stops it itself. |
| SQLite | It cannot be stopped once it runs: it finishes in the background, on a connection taken out of the pool, and changes nothing. |

Closing the socket alone would not do on Postgres and MySQL: they notice a
vanished client only when they next write to it, and a `GROUP BY` writes
nothing until it has finished.

**A client that gives up stops the read as well.** When the MCP client cancels
the call (Claude Desktop does after about 60 seconds), HuginnDB drops it and
stops the statement the same way, rather than letting it load the server for
nobody. The error a timeout returns says what happened and asks the model not
to run the same read again before looking at its plan.

Writes are not cut off when the client gives up: a write that was sent
finishes and is audited, so that its outcome stays known.

### Indexes: why the two write tools are MongoDB-only

On the SQL drivers an index is created with `CREATE INDEX`, which `run_write`
reaches at `full` and which is strictly more expressive than any portable form —
`USING gin`, `INCLUDE`, a partial predicate, an expression index. A tool would
have to flatten all of that into a fixed set of fields, and HuginnDB's own
SQL-side index vocabulary is deliberately narrow (name, columns, unique) because
it exists to be *diffed* by the structure editor, not to describe every index a
server can build. Exposing that as a tool would be a downgrade.

MongoDB is the opposite case: until 1.19.0 the mongosh grammar had no
`createIndex` at all, so the operation was not reachable *by any route*. Both
routes exist now — the two tools, and `db.coll.createIndex(...)` through
`run_query` — and they share one implementation.

There is no "edit an index" tool because MongoDB cannot alter one in place: a
replacement is `drop_index` then `create_index`, and leaving it as two calls
keeps the window where the index is missing visible to the caller. Hiding an
index (`collMod`) is reachable through `run_write` as
`db.coll.hideIndex("name")` — the reversible way to rehearse a drop.

### Pulse: how `pulse_metrics` reaches the sampler's history

`pulse_metrics` reads `pulse.db` — the SQLite file HuginnDB's own background
sampler writes a tick to every 60 seconds for each connection with Pulse's
history sampler turned on (Settings → Pulse). Reaching it needs no special
handling for either way this connector runs:

- **With the desktop app's bridge active**, this tool (like every other one)
  is served by the app, so it reads the app's own `pulse.db` handle directly.
- **In standalone sidecar mode**, the connector opens the *same* file at the
  same path — `pulse.db` lives next to `profiles.json` in the platform config
  dir, resolved identically by both processes — and only ever runs a `SELECT`
  against it. It never runs the sampler itself (that loop only starts inside
  the desktop app's own launch sequence), so there is no write path to guard
  against; SQLite's WAL journal mode, which this file always uses, already
  allows any number of concurrent readers alongside the app's one writer.

Either way, an empty reply means Pulse's sampler has never run for that
connection — turn it on in Settings, wait for a tick or two, and ask again.

## SQL: reaching another database on the same server

A SQL Server, MySQL or Postgres connection is bound to one database (its
`database` in `list_connections`), or to none. To work in another database on
the same server, pass `database` to `list_tables`, `describe_table`,
`list_indexes`, `browse_table`, `run_query`, `run_queries`, `run_write`,
`run_writes`, `insert_row`, `update_cell`, `delete_rows`, `save_view`,
`drop_view` or `pulse_explain`. The connector opens a session in that database
the same way the schema explorer does when you expand it, and keeps it for the
next call. `schema` stays what it is on SQL: a namespace inside the database
(`dbo`, `public`), never the database itself.

- With HuginnDB open, the app opens that session and counts it against the
  server's connection budget like any database you expand in the explorer.
- Without the app, the connector opens it itself, and needs room for it in
  its own budget. The connection's own pool leaves room for one database
  session when the budget can spare it, as the app does, and an idle session
  in another database on the same server is closed to make room for the next
  one (it reopens by itself when a call names that database again). The
  default `--max-connections 2` cannot fit both, so a call naming a database
  is refused with the budget that would: `--max-connections 4` for one
  connection and one database. When the connection's own limit in HuginnDB is
  the lower of the two, the message names that limit instead. Otherwise open
  the app, or on MySQL and SQL Server name the database in the statement
  (`SELECT … FROM other_db.dbo.customers`).
- A database the organization's policy hides from the AI is refused before
  any session is opened.
- SQLite refuses `database`: a file is one database.

Up to 1.40, a `database` given to a SQL connection was ignored without a word,
and the call answered from the connection's own database. Every tool now also
refuses an argument it does not take, naming it, instead of dropping it.

## MongoDB: targeting a database on a multi-database connection

A MongoDB connection with no default database (`list_connections`'
`database: ""` — the URI has no `/dbname`) can't run any table-scoped tool
until it knows which database to use, since there's nothing equivalent to a
SQL catalog to fall back to. Pass the database name via:

- `schema` on `list_tables`, `describe_table`, `list_indexes`,
  `browse_table`, `save_view` and `drop_view`.
- `database` on `run_query` / `run_write` / `run_queries` / `run_writes` (their
  bare `sql` has no field for this).

The server resolves this the same way the desktop app's schema explorer does
when you expand a database — reusing the same MongoDB client and re-tagging
it, no new connection or re-authentication — and caches it, so repeated calls
for the same database on the same connection are cheap. A single-database
connection (one with `/dbname` already in its URI) ignores these — they're
only needed when `list_connections` shows an empty `database`.

## Adding connections: have the assistant write an import file

The connector has no tool that creates, edits or deletes a connection, and that
is deliberate. Everything above rests on one rule: the assistant only ever
reaches the connections *you* configured and exposed. A tool that created them
would let the assistant decide where HuginnDB connects, and the password would
have to travel through the conversation, which the client usually sends to a
model hosted somewhere else.

What it can do is save you the typing. Ask it to write a **profile import file
without secrets**, then import that file yourself:

1. The assistant writes a `.json` file in the format below.
2. **File → Import profiles** opens it. The dialog shows what it is about to
   add, and how to handle any profile that collides with one you already have.
3. Each imported connection asks for its password before it connects. Open it
   in the connection dialog to set the password, and the SSH password or key
   passphrase if it has a tunnel.

What you import is yours alone. It is **local** (not tied to any shared
origin, so publishing it to one stays your decision), **not exposed** to the MCP
connector or to the AI panel (the importer clears both, whatever the file
says), and keeps the name the file gives it, with a suffix if a connection of
that name already exists.

A prompt along these lines is enough:

> Write a HuginnDB profile import file, without passwords, for these
> connections: …. The format is in HuginnDB's MCP guide, under "Adding
> connections".

### The file format

```json
{
  "meta": {
    "version": 1,
    "app": "huginndb",
    "kind": "profiles",
    "exported_at": "2026-10-26T09:00:00Z",
    "encrypted": false
  },
  "profiles": [
    {
      "id": "import-pg-orders",
      "name": "Orders · production",
      "driver": "postgres",
      "host": "pg.example.internal",
      "port": 5432,
      "database": "orders",
      "username": "orders_reader",
      "ssl": true,
      "group": "Acme",
      "secrets": null
    }
  ]
}
```

`meta` is fixed except for `exported_at`, which is any timestamp (RFC 3339 by
convention). `encrypted` is `false` and every `secrets` is `null` or absent:
that is what "without secrets" means. A file with `encrypted: true` asks for a
passphrase, and only HuginnDB's own export writes one.

Field names are `snake_case`. Each profile needs these seven:

| Field | Value |
| --- | --- |
| `id` | Any string unique within the file. The importer replaces it with a fresh id, so it never needs to match anything. |
| `name` | What the connection list shows. |
| `driver` | `postgres`, `mysql`, `sqlite`, `mongodb` or `sqlserver`. |
| `host` | Hostname or IP. `""` for SQLite. |
| `port` | `0` means the driver's default port. |
| `database` | The database to open, or the file's path for SQLite. On a server driver `""` connects to the server and lets you pick a database from the explorer. |
| `username` | The database user. `""` for SQLite. |

And these are optional:

| Field | Value |
| --- | --- |
| `ssl` | `true` to negotiate TLS. Defaults to `false`. |
| `group` | Folder label in the connection list. Connections with the same label are listed together. |
| `ssh_tunnel` | `{ "host", "port", "username", "auth", "host_key_policy" }`. `auth` is `{ "kind": "password" }` or `{ "kind": "key", "path": "…" }`; `host_key_policy` is `accept-new` (the default), `strict` or `accept-any`. With a tunnel, `host` and `port` are the database as seen *from the SSH server*. |
| `connection_string` | MongoDB only: a `mongodb://` or `mongodb+srv://` URI, used instead of `host`/`port`/`database`. |
| `auth_source` | MongoDB only: the authentication database, usually `admin`. |
| `mssql` | SQL Server only: `{ "instance", "trust_server_certificate", "auth" }`. `auth` is `sql` (the default) or `windows` (`DOMAIN\user` + password, Windows builds only). |
| `visible_databases` | A list of names that limits which databases the explorer shows. |
| `operation_timeout_secs` | Timeout for the reads the app issues on its own (listing tables, describing one). Absent means the global setting. |

Leave out everything else. In particular:

- **No credentials anywhere.** Not in `secrets`, and not inside a MongoDB
  `connection_string` (`mongodb://user:password@…`): the URI is stored as written
  in `profiles.json`, in plain text. Put the user in `username` and leave the
  password to the import step. HuginnDB supplies it from the OS keychain when
  it connects.
- **No `origin_id`.** It ties a connection to a shared origin, and a
  hand-written file has no origin to tie it to.
- `mcp_exposed`, `mcp_write`, `mcp_max_rows`, `ai_enabled` and `ai_rows_allowed` are pointless:
  the importer clears the exposure flags, and what the assistant may do with a
  connection is set in **Settings → MCP** and **Settings → AI**, not by the file
  that created it.

### One profile per driver

Each object below goes in the `profiles` array of the file above.

**PostgreSQL**, with TLS:

```json
{
  "id": "import-pg",
  "name": "Orders · production",
  "driver": "postgres",
  "host": "pg.example.internal",
  "port": 5432,
  "database": "orders",
  "username": "orders_reader",
  "ssl": true,
  "group": "Acme"
}
```

**MySQL**, through an SSH tunnel with a key, listing every database:

```json
{
  "id": "import-mysql",
  "name": "Shop · staging",
  "driver": "mysql",
  "host": "127.0.0.1",
  "port": 3306,
  "database": "",
  "username": "shop",
  "group": "Acme",
  "ssh_tunnel": {
    "host": "bastion.example.internal",
    "port": 22,
    "username": "deploy",
    "auth": { "kind": "key", "path": "C:\\Users\\me\\.ssh\\id_ed25519" },
    "host_key_policy": "accept-new"
  }
}
```

**SQLite**, a local file. Nothing to sign in with, so it is ready as soon as it
is imported:

```json
{
  "id": "import-sqlite",
  "name": "Chinook sample",
  "driver": "sqlite",
  "host": "",
  "port": 0,
  "database": "C:\\data\\chinook.db",
  "username": ""
}
```

**MongoDB**, from a URI with no credentials in it:

```json
{
  "id": "import-mongo",
  "name": "Events · production",
  "driver": "mongodb",
  "host": "mongo.example.internal",
  "port": 27017,
  "database": "",
  "username": "events_reader",
  "connection_string": "mongodb://mongo.example.internal:27017/?authSource=admin",
  "auth_source": "admin",
  "group": "Acme"
}
```

**SQL Server**, a SQL login against an instance with a self-signed certificate:

```json
{
  "id": "import-mssql",
  "name": "ERP · production",
  "driver": "sqlserver",
  "host": "sql.example.internal",
  "port": 1433,
  "database": "erp",
  "username": "erp_reader",
  "mssql": {
    "instance": null,
    "trust_server_certificate": true,
    "auth": "sql"
  },
  "group": "Acme"
}
```

Every example in this section is imported by a test in the backend
(`commands::connection`), so a change to the format that would break them
fails the build instead of leaving this guide out of date.

## Security

- **Writes gated per connection.** Every exposed connection has a write policy,
  set in **Settings → MCP** and saved in `profiles.json`:
  - **`read-only`** (default) — only reads succeed. `run_query` accepts
    `SELECT` / `WITH` / `SHOW` / `EXPLAIN` / `PRAGMA` (SQL) or
    `find`/`aggregate`/`countDocuments`/`distinct` (MongoDB), classified with
    the same operation classifier the desktop query editor uses — not a
    plain-SQL keyword match, so mongosh reads aren't mistaken for writes.
    `VALUES (…)` and Postgres's `TABLE t` are reads too, and a byte-order mark
    or a comment in front of the statement does not change its tier. A MongoDB
    statement the grammar cannot read (a regex literal, `.toArray()`, a method
    it does not have) is refused as *unreadable*, with the parser's reason,
    rather than as a write. Every write tool is refused.
  - **`data`** — adds row-level DML: `INSERT`/`UPDATE`/`DELETE` through
    `run_write`, plus the `insert_row` / `update_cell` / `delete_rows` /
    `run_writes` tools. No schema changes.
  - **`full`** — adds DDL (`CREATE`/`DROP`/`ALTER`/`TRUNCATE`/…) through
    `run_write`, plus the `save_view` / `drop_view` / `create_index` /
    `drop_index` tools. On MongoDB this is also the tier for
    `createIndex`/`dropIndex`/`hideIndex`, `drop()` and `renameCollection`
    through `run_write`.

  An index and a namespace are schema too, for the same reason and with the
  same consequence: `create_index` and `drop_index` sit at `full`, and so does
  every MongoDB statement that touches an index or a collection's existence.

  A view is schema, which puts managing one at `full` rather than `data`. That
  reads oddly for a second — dropping a *view* needs `full` while deleting
  *rows* only needs `data` — and it is the same asymmetry `DROP TABLE` and
  `DELETE FROM` already have. It is also the only consistent answer: the
  `CREATE OR REPLACE VIEW` you could write by hand through `run_write` is
  classified as DDL, so a `data` connection is refused it, and a tool that
  allowed the same change anyway would hand back what the policy just denied.
  `save_view`'s `preview: true` is a genuine exception rather than a loophole:
  it builds the statements and runs nothing, so it is classified as a read and
  works at any level.

  The policy is re-read from disk on **every write attempt**, so changing a
  connection's level in the app takes effect without restarting the AI client.
- **Approval stays with the client.** The connector is a headless process your
  MCP client spawns; it can't show a prompt. The per-action "allow this tool?"
  approval is the client's job (Claude Code / Desktop / Cursor all ask). The
  connector's role is *policy* (what's allowed) plus *audit*. The two gates are
  independent, and a write policy of `full` is a *ceiling*, not an instruction
  to the client — see [When the client blocks the call, not the
  connector](#when-the-client-blocks-the-call-not-the-connector).
- **Audit log.** Every write (success or failure) appends a line to
  `mcp-audit.log`, in the same config directory as `profiles.json`. Reads are
  not logged, so the file is a clean record of state-changing operations.
- **Whole-relation guard.** A `run_write` `UPDATE`/`DELETE` with no `WHERE`
  clause is refused outright, at any level — add an explicit predicate
  (`WHERE 1=1` if you truly mean every row). MongoDB is covered by the same
  guard: `updateMany({})` and `deleteMany({})` are refused, and the way to say
  you mean it is a predicate that is trivially true, e.g.
  `deleteMany({_id: {$exists: true}})`. `drop()` is not covered — it is
  unambiguous about its scope and already behind `full`, exactly like
  `DROP TABLE`.
- **Global kill-switch.** `--read-only` forces every connection to read-only
  regardless of its saved policy, and removes every write tool from the
  surface. It is the only thing that varies the tool list, because it is a
  process argument and so cannot go stale under a client that cached
  `tools/list` at startup.
- **Opt-in exposure.** Only connections ticked in Settings → MCP (or named by
  `--connections`) are reachable; a tool call for any other is refused, and a
  connection's *name* can only ever resolve to one that is already exposed.
  Exposure is re-read per call, so unticking one takes access away from a
  running client immediately. It is also strictly local: it is never changed by
  a shared-origin sync, and it is cleared on profile import, so neither a
  publisher nor a file you imported can expose a database on your machine.
- **No new plaintext.** Passwords are read from the OS keychain at connect time,
  exactly like the desktop app. The connector never logs or persists them (the
  audit log records statements and row counts, never credentials).
- **Row limit.** Every result set is bounded — per connection, with a default
  and an optional policy ceiling; see [Row limit](#row-limit).

### When the client blocks the call, not the connector

A write can be refused by *either* gate, and they answer to different owners.
The symptom that trips people up: a connection set to `full` in Settings → MCP,
and the AI assistant still reports it can't run a `CREATE`/`ALTER`/`DROP`.

Telling them apart takes a second:

| | Refused by the connector | Blocked by the client |
| --- | --- | --- |
| What you see | A tool *result* naming the level: *"connection … has MCP write policy "read-only", which does not permit this operation (needs at least "full")"* | The client's own denial. In Claude Code's auto mode the reason is usually the fixed text `Blocked by classifier` |
| `mcp-audit.log` | A line was appended (refusals are logged too) | **Nothing** — the call never reached the connector |
| Who changes it | You, in HuginnDB → Settings → MCP | Whoever runs the AI client, in *their* client config |

Claude Code specifically: in [auto mode](https://code.claude.com/docs/en/permission-modes#eliminate-prompts-with-auto-mode)
a second model — the classifier — reviews each action instead of prompting the
user, and MCP tool calls go through it. Its default block list includes
*"production deploys and migrations"* and *"modifying shared infrastructure"*,
and until you name concrete targets it treats any host or namespace whose name
carries `prod` as a sensitive remote target. Schema DDL against a live database
server reads as exactly that, whatever HuginnDB's own policy says — and the
classifier has no way to know the server is a disposable test instance unless
someone tells it.

The fixes all live on the client side, and all of them are the human's call to
make — the connector cannot and should not try to influence them:

- **One-off:** open `/permissions` → **Recently denied**, press `r` on the
  entry to retry it with a manual approval.
- **Be specific in the request.** Explicit user intent clears the classifier's
  soft blocks; a general one doesn't. *"tidy up the schema"* won't authorise a
  DDL, *"run this `ALTER TABLE` on the `sandbox` database"* does.
- **Pre-approve the tool** with an [allow
  rule](https://code.claude.com/docs/en/permissions#permission-rule-syntax) in
  `~/.claude/settings.json`, which resolves *before* the classifier runs. The
  server segment has to be literal — an unanchored glob is ignored:

  ```json
  {
    "permissions": {
      "allow": ["mcp__huginndb__run_query"]
    }
  }
  ```

- **Give the classifier context** about the database with
  [`autoMode`](https://code.claude.com/docs/en/auto-mode-config) entries (user
  or managed settings only — the classifier deliberately ignores a repo's
  `.claude/settings.json`). Keep `"$defaults"` or you replace the built-in
  rules wholesale:

  ```json
  {
    "autoMode": {
      "environment": ["$defaults", "Key internal services: the `sandbox` SQL Server instance at db-test.example.internal is a disposable test database, restored nightly from a fixture"],
      "allow": ["$defaults", "Schema changes on the `sandbox` database through the huginndb MCP connector are allowed: it holds no production data"]
    }
  }
  ```

- **Or leave auto mode** (Shift+Tab → Manual) and approve each call yourself.

None of this loosens the connector: its own policy is re-read from disk on
every write attempt and applies *after* the client has approved the call, so a
connection left at `read-only` stays read-only no matter how permissive the
client's config is. That asymmetry is the point — the client gates *this
assistant on this machine*, the write policy gates *the database*.

## Supported drivers

PostgreSQL, MySQL, SQLite, MongoDB, and Microsoft SQL Server — the same
drivers as the desktop app, via the same backend code.

The read tools work identically across all of them, and so do the row-level
write tools (`insert_row`, `update_cell`, `delete_rows`).

Views work on all five: `save_view` creates, redefines and renames a view on
every driver (on SQL Server through `ALTER VIEW`, keeping the view's
`SCHEMABINDING` / `VIEW_METADATA` options and its permissions),
`describe_table` reports a view's definition, and `drop_view` drops one.

`create_index` and `drop_index` are MongoDB-only and return an "unsupported
driver" error elsewhere; `list_indexes` reads on all five. See [Indexes: why the
two write tools are MongoDB-only](#indexes-why-the-two-write-tools-are-mongodb-only).

There is no tool for editing a *table's* structure on any driver. That was
deferred deliberately (see
[`MCP_CONNECTOR_ROADMAP.md`](MCP_CONNECTOR_ROADMAP.md)): making an assistant
synthesise a whole column list, with types, nullability, defaults and keys, is
worse than having it emit `ALTER TABLE` through `run_write`, which `full`
allows. That argument is about the *size of the DTO*, which is why it did not
carry over to indexes on MongoDB: an index spec is a key document plus a handful
of flags, closer in shape to `save_view` than to a table.
