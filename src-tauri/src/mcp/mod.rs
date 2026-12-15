//! Headless MCP (Model Context Protocol) connector.
//!
//! Exposes the databases HuginnDB already knows about (from `profiles.json` +
//! the OS keychain) to an MCP client — Claude Code, Claude Desktop, Cursor, …
//! — over stdio, so an AI assistant can inspect real schema and data instead
//! of guessing. See `docs/MCP_CONNECTOR_ROADMAP.md`.
//!
//! Design (roadmap Option A — headless stdio twin):
//!
//! * **Reuses the desktop backend wholesale.** Every tool delegates to the
//!   same `_inner` data-path functions the Tauri commands call
//!   ([`crate::commands`]); the MCP surface adds no new SQL. Reads go through a
//!   [`NoopSink`]; writes go through an [`AuditSink`] that appends to
//!   `mcp-audit.log`.
//! * **Writes gated by a per-connection policy.** Each exposed connection
//!   carries a saved [`McpWritePolicy`] (`read-only` / `data` / `full`,
//!   default `read-only`), edited in the app's Settings → MCP and persisted in
//!   `profiles.json`. The sidecar re-reads it **fresh from disk on every write
//!   attempt** ([`Huginn::write_policy`]), so changing a connection's level in
//!   the app takes effect without restarting the MCP client. `run_query`
//!   classifies each statement ([`crate::db::sql::classify`]) and the
//!   structured write tools (`insert_row` / `update_cell` / `delete_rows`)
//!   require at least `data`; DDL requires `full`. A global `--read-only`
//!   kill-switch forces read-only regardless of saved policy. (The old
//!   `--allow-writes` flag is deprecated and inert.)
//! * **Opt-in per profile.** Nothing is reachable until the user ticks a
//!   connection in the app's Settings → MCP, which sets
//!   [`crate::state::ConnectionProfile::mcp_exposed`]; like the write policy,
//!   it is re-read from disk per call, so the choice takes effect without
//!   restarting the MCP client. A `--connections id1,id2` argument still pins
//!   an explicit set for one client, and wins when present.
//! * **Addressed by name.** Every tool takes the connection's *name* or its
//!   profile id ([`Huginn::canonical_connection`]); the uuid is an internal
//!   identity the user never chose and should not have to see.
//! * **Lazy pools.** No database is touched until a tool call names a
//!   connection; the pool is then opened via [`crate::db::pool::open_pool`]
//!   (password from the keychain) and cached in the shared [`AppState`]. It is
//!   a separate process from the running desktop app — it does not share the
//!   GUI's live pools.
//! * **Row cap.** Bounds how many rows a single `run_query` / `run_queries` /
//!   `browse_table` call can return, so a tool call can't dump a whole table
//!   into the model's context. Resolved per call by [`Huginn::row_cap`] — the
//!   connection's own limit, else `--max-rows`, else the global preference
//!   ([`crate::state::DEFAULT_MCP_MAX_ROWS`]), under any managed-policy
//!   ceiling — and a cut result says so in a `notice` naming the cap and the
//!   setting that chose it.

pub mod delegate;
mod permissions;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerInfo};
use rmcp::service::RequestContext;
use rmcp::{tool, tool_handler, tool_router, ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde::Deserialize;

use crate::bridge::protocol::BridgeRequest;
use crate::db::sql::{StmtClass, Verbs};
use crate::error::AppResult;
use crate::log_bus::{LogEntry, LogSink, NoopSink};
use crate::state::{ActivePool, AppState, McpRowCap, McpTimeout, McpWritePolicy};

/// Default pool ceiling per exposed connection, overridable with
/// `--max-connections`.
///
/// Deliberately far below the desktop app's default. This process is one of
/// *several* clients competing for the same server: the user is also running
/// the HuginnDB GUI, very likely a JetBrains data source, quite possibly an
/// application backend with its own pool — and one of these sidecars per MCP
/// client, since each spawns its own. Inheriting the GUI's budget meant a user
/// with Claude Code and Claude Desktop configured silently added two more
/// five-connection budgets that nothing in the product disclosed.
///
/// Two is enough by construction: MCP is request/response over stdio and tools
/// are dispatched one at a time, so the second slot only ever covers an
/// overlapping keepalive-style probe. It is also
/// [`crate::db::pool::MIN_MAX_CONNECTIONS`], the floor below which a pool stops
/// being safely usable.
const DEFAULT_MAX_CONNECTIONS: u32 = 2;

/// How long one call's reads may take in all, unless `--read-timeout-secs`
/// says otherwise (ADR #140).
///
/// The app would give a read 300 s, but the MCP client is the one waiting,
/// and clients give up sooner: one gave up after 240 s without cancelling,
/// so for its last minute the read loaded the server for nobody. 180 s leaves
/// that client a minute's margin for the stop and the reply. Only this side
/// can know its client, so it is this side's to ask; the app still holds the
/// answer under the connection's own MCP timeout.
const DEFAULT_READ_TIMEOUT_SECS: u32 = 180;

/// How long a pool may go untouched before this process closes it.
///
/// The sidecar is long-lived — it lives as long as the MCP client keeps it,
/// which is days — but its *work* is bursty: a few tool calls, then nothing
/// until the user asks the model something else. Before 1.13.0 nothing ever
/// removed a pool once opened, so a single question at 09:00 held a pool for
/// the rest of the week.
///
/// Unlike the desktop app, this reaper closes **top-level** pools too. There is
/// no user watching a connection indicator here and nothing to invalidate;
/// `ensure_connected` transparently reopens on the next call, at the cost of
/// one connect.
///
/// Derived from [`crate::db::pool::MCP_IDLE_TTL`] rather than stated, so that a
/// connector-driven connection is released on the same schedule whichever
/// process is holding it — see ADR #67 for what their divergence cost.
const POOL_IDLE_TTL: Duration = crate::db::pool::MCP_IDLE_TTL;

/// How often the idle-pool sweep runs.
const POOL_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

/// Which of the two statement tools a call arrived through.
///
/// `run_query` and `run_write` share one executor and differ only in the tier
/// they admit — see [`Huginn::run_statement`] for why they are two tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatementKind {
    Read,
    Write,
}

/// Runtime configuration parsed from the process arguments.
struct Config {
    /// Profile ids pinned on the command line with `--connections`, or `None`
    /// when the flag was absent and exposure is therefore the *app's* to
    /// decide (`ConnectionProfile::mcp_exposed`, ticked in Settings → MCP and
    /// re-read fresh on every call).
    ///
    /// Three states, all load-bearing. `None` defers to disk — the normal case
    /// now, and what lets the client's command be a bare `huginndb-mcp` with no
    /// uuids in it. `Some(set)` pins exactly that set for the life of the
    /// process: an argument the user typed outranks a checkbox, and every
    /// pre-1.21 client config keeps behaving exactly as it did. `Some(empty)`
    /// — `--connections ""` — is an explicit "expose nothing", which is *not*
    /// the same as `None` and must not collapse into it.
    ///
    /// Opt-in survives either way: a profile is exposed only if the user ticked
    /// it or named it, and `mcp_exposed` defaults to `false` on every profile
    /// that predates the field.
    pinned: Option<HashSet<String>>,
    /// Global read-only kill-switch (`--read-only`). When set, every
    /// connection is forced to [`McpWritePolicy::ReadOnly`] regardless of its
    /// saved per-connection policy — a way to expose the sidecar in a
    /// guaranteed-safe mode without editing any profile. Default `false`
    /// (the per-connection policy governs).
    read_only: bool,
    /// Row cap from `--max-rows`, or `None` when the flag was absent. It
    /// stands in for the global preference for this one client; a
    /// connection's own limit still wins — see [`crate::state::mcp_max_rows`].
    max_rows: Option<u32>,
    /// Pool ceiling per exposed connection (`--max-connections`). See
    /// [`DEFAULT_MAX_CONNECTIONS`] for why this process defaults lower than
    /// the desktop app. A profile that pins its own
    /// [`crate::state::ConnectionProfile::max_connections`] still wins when it
    /// is the *smaller* of the two — the flag raises the sidecar's own default,
    /// it never overrides a limit the user recorded against the server.
    max_connections: u32,
    /// Seconds one call's reads may take in all (`--read-timeout-secs`,
    /// [`DEFAULT_READ_TIMEOUT_SECS`] when absent). Never more than the app's
    /// own [`crate::state::DEFAULT_MCP_TIMEOUT_SECS`]: it exists to fit the
    /// MCP client's wait, not to lengthen a read past what ADR #134 allows.
    read_timeout_secs: u32,
    /// Whether the deprecated `--allow-writes` flag was seen, so `serve` can
    /// emit a one-time deprecation notice. It no longer grants anything — the
    /// per-connection [`McpWritePolicy`] (Settings → MCP) is the sole authority.
    saw_allow_writes: bool,
}

impl Config {
    /// Whether `profile` is reachable through this server.
    ///
    /// The exposure rule, in one place: a `--connections` list the user typed
    /// wins outright, and otherwise the answer is the profile's own
    /// `mcp_exposed` flag from Settings → MCP. Lives on `Config` rather than on
    /// `Huginn` because [`serve`] has to answer the same question for its
    /// startup banner and the bridge handshake, before any `Huginn` exists.
    fn exposes(&self, profile: &crate::state::ConnectionProfile) -> bool {
        match &self.pinned {
            Some(ids) => ids.contains(&profile.id),
            None => profile.mcp_exposed,
        }
    }

    /// Parse `--connections a,b,c`, `--read-only`, `--max-rows N`,
    /// `--max-connections N`, `--read-timeout-secs N`, and the
    /// deprecated `--allow-writes` from `argv` (program name at index 0).
    /// Accepts both `--flag value` and `--flag=value`, mirroring the desktop
    /// CLI parser.
    fn from_args(argv: &[String]) -> Self {
        let mut pinned: Option<HashSet<String>> = None;
        let mut read_only = false;
        let mut max_rows = None;
        let mut max_connections = DEFAULT_MAX_CONNECTIONS;
        let mut read_timeout_secs = DEFAULT_READ_TIMEOUT_SECS;
        let mut saw_allow_writes = false;

        let args: Vec<String> = argv.iter().skip(1).cloned().collect();
        let mut iter = args.iter().peekable();
        while let Some(raw) = iter.next() {
            let (flag, inline) = match raw.split_once('=') {
                Some((f, v)) => (f, Some(v.to_string())),
                None => (raw.as_str(), None),
            };
            let value =
                |iter: &mut std::iter::Peekable<std::slice::Iter<'_, String>>| -> Option<String> {
                    inline.clone().or_else(|| iter.next().cloned())
                };
            match flag {
                "--connections" | "--connection" => {
                    if let Some(v) = value(&mut iter) {
                        // Seeing the flag at all pins the set, even when the
                        // value is empty: `--connections ""` means "expose
                        // nothing", which has to stay distinguishable from
                        // omitting the flag and deferring to the app.
                        let set = pinned.get_or_insert_with(HashSet::new);
                        for id in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            set.insert(id.to_string());
                        }
                    }
                }
                "--read-only" | "--readonly" => {
                    // Bare `--read-only` means true; `--read-only=false` is
                    // honoured for explicit config files.
                    read_only =
                        !matches!(inline.as_deref(), Some("false") | Some("0") | Some("no"));
                }
                "--allow-writes" => {
                    // Deprecated and inert: writes are now governed per
                    // connection by the saved `McpWritePolicy`. Consume any
                    // attached value so it isn't mis-parsed as a positional.
                    let _ = inline;
                    saw_allow_writes = true;
                }
                "--max-rows" => {
                    if let Some(v) = value(&mut iter).and_then(|v| v.parse::<u32>().ok()) {
                        if v > 0 {
                            max_rows = Some(v);
                        }
                    }
                }
                "--max-connections" => {
                    if let Some(v) = value(&mut iter).and_then(|v| v.parse::<u32>().ok()) {
                        if v > 0 {
                            max_connections = v;
                        }
                    }
                }
                "--read-timeout-secs" => {
                    if let Some(v) = value(&mut iter).and_then(|v| v.parse::<u32>().ok()) {
                        if v > 0 {
                            read_timeout_secs = v.min(crate::state::DEFAULT_MCP_TIMEOUT_SECS);
                        }
                    }
                }
                _ => {}
            }
        }

        Config {
            pinned,
            read_only,
            max_rows,
            max_connections,
            read_timeout_secs,
            saw_allow_writes,
        }
    }
}

/// Deserialize an optional integer that may arrive as a JSON number *or* a
/// numeric string. Some MCP clients serialize `limit`/`offset` arguments as
/// strings despite the tool schema advertising `integer` — accepting either
/// keeps `browse_table` usable instead of hard-rejecting a client's
/// serialization quirk with an opaque deserialization error.
fn lenient_opt_i64<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum NumOrString {
        Num(i64),
        Str(String),
    }
    match Option::<NumOrString>::deserialize(deserializer)? {
        None => Ok(None),
        Some(NumOrString::Num(n)) => Ok(Some(n)),
        Some(NumOrString::Str(s)) => s
            .trim()
            .parse::<i64>()
            .map(Some)
            .map_err(serde::de::Error::custom),
    }
}

/// A client's `timeout_seconds` as the `u32` [`crate::state::mcp_timeout`]
/// takes: a negative or zero ends up at its floor of one second, an absurd one
/// at its day-long ceiling.
fn clamp_secs(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

/// How much of a server's budget a pool this process opens asks for: a
/// connection's own pool takes [`parent_request`], a per-database view only
/// the floor (see `Huginn::open_local_view`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolShare {
    Whole,
    Floor,
}

/// Which of the two limits on a server's budget binds for one connection:
/// `--max-connections`, or the connection's own limit in HuginnDB when that
/// is lower. An exhausted-budget message has to name the one that binds —
/// raising the other changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BudgetLimit {
    /// `--max-connections`, the budget in force.
    Flag(u32),
    /// The connection's own `max_connections` (`own`), below the flag.
    Connection { own: u32, flag: u32 },
}

impl BudgetLimit {
    fn of(profile: &crate::state::ConnectionProfile, flag: u32) -> Self {
        let own = crate::db::pool::endpoint_budget(profile, flag);
        if profile.max_connections.is_some() && own < flag {
            Self::Connection { own, flag }
        } else {
            Self::Flag(own.min(flag))
        }
    }

    /// The budget this process may spend on the connection's server.
    fn budget(self) -> u32 {
        match self {
            Self::Flag(budget) => budget,
            Self::Connection { own, .. } => own,
        }
    }

    /// What to change so the budget reaches `needed`.
    fn remedy(self, needed: u32) -> String {
        const RESTART: &str = "an MCP client passes it when it starts the server, so restart \
                               the client after changing it";
        match self {
            Self::Flag(_) => {
                format!("start the connector with --max-connections {needed} ({RESTART})")
            }
            Self::Connection { own, flag } if flag < needed => format!(
                "raise this connection's own limit in HuginnDB (now {own}) to at least {needed}, \
                 and start the connector with --max-connections {needed} ({RESTART})"
            ),
            Self::Connection { own, .. } => format!(
                "raise this connection's own limit in HuginnDB (now {own}) to at least {needed}"
            ),
        }
    }
}

/// What a connection's own pool asks for out of `budget`: the app's
/// [`crate::db::pool::top_level_request`], leaving one view's worth behind
/// when the budget can spare it. It used to ask for the whole budget, so the
/// first database a call named never fit — at any `--max-connections`, since
/// raising the flag only grew the parent.
fn parent_request(budget: u32) -> u32 {
    crate::db::pool::top_level_request(budget, crate::db::pool::MIN_MAX_CONNECTIONS).min(budget)
}

/// Reserve the floor of `key`'s budget for a per-database view, closing this
/// process's idle views on the same server, least recently used first, until
/// it fits — the reclaim the app's `reserve_top_level` does. A view reopens
/// by itself the next time a call names its database, so it is a cheap thing
/// to lose; the view being opened is not in the map yet, so it is never its
/// own victim.
async fn reserve_view(
    state: &AppState,
    key: &crate::db::endpoint::EndpointKey,
    budget: u32,
) -> Result<crate::db::endpoint::EndpointGrant, crate::db::endpoint::EndpointExhausted> {
    let floor = crate::db::pool::MIN_MAX_CONNECTIONS;
    let mut reclaimable = state.connections.read().views_on_endpoint_by_lru(key);
    loop {
        match state.endpoints.reserve(key, floor, budget, floor) {
            Ok(grant) => return Ok(grant),
            Err(exhausted) => {
                if reclaimable.is_empty() {
                    return Err(exhausted);
                }
                let victim = reclaimable.remove(0);
                let removed = state.connections.write().remove(&victim);
                if let Some(active) = removed {
                    crate::db::pool::close_pool(
                        &active.pool,
                        crate::db::pool::PoolOwnership::BorrowedView,
                        crate::db::pool::CLOSE_TIMEOUT,
                    )
                    .await;
                    // stderr, not stdout: stdout is the JSON-RPC channel.
                    eprintln!(
                        "[huginndb-mcp] closed database pool {victim} to make room on its server"
                    );
                }
            }
        }
    }
}

/// The refusal of a connection's own pool: `parents` top-level pools on the
/// server, this one included, did not fit.
fn parent_exhausted_message(
    e: &crate::db::endpoint::EndpointExhausted,
    limit: BudgetLimit,
    parents: u32,
) -> String {
    let fit =
        match crate::db::pool::budget_for_views(parents, 0, crate::db::pool::MIN_MAX_CONNECTIONS) {
            Some(needed) => format!(
                "{parents} connections to that server need a budget of at least {needed}: {}.",
                limit.remedy(needed)
            ),
            None => format!(
                "No budget this connector accepts (up to {}) fits {parents} connections to that \
             server.",
                crate::db::pool::MAX_MAX_CONNECTIONS
            ),
        };
    format!(
        "this MCP connector's budget for {} is spent ({}/{} in use). {fit}",
        e.label, e.in_use, e.budget
    )
}

/// The refusal of a per-database view, quoting a budget that would really
/// fit it ([`crate::db::pool::budget_for_views`]) rather than `in_use + 2`,
/// which the parent would swallow again on the next start.
fn view_exhausted_message(
    e: &crate::db::endpoint::EndpointExhausted,
    profile: &crate::state::ConnectionProfile,
    limit: BudgetLimit,
    parents: u32,
) -> String {
    let fit =
        match crate::db::pool::budget_for_views(parents, 1, crate::db::pool::MIN_MAX_CONNECTIONS) {
            Some(needed) => format!(
                "A connection and one database pool need a budget of at least {needed}: {}.",
                limit.remedy(needed)
            ),
            None => format!(
                "No budget this connector accepts (up to {}) fits one more pool on that server.",
                crate::db::pool::MAX_MAX_CONNECTIONS
            ),
        };
    // Only where a query can address another database on the same session.
    let cross = match profile.driver {
        crate::state::Driver::Mysql => {
            ", or name the database in the query itself (database.table)"
        }
        crate::state::Driver::MsSql => {
            ", or name the database in the query itself (database.schema.table)"
        }
        _ => "",
    };
    format!(
        "reaching database {:?} needs a pool of its own on {}, and this MCP connector's budget \
         there is spent ({}/{} in use, after closing its idle database pools). {fit} Or open \
         HuginnDB, which serves the connector and opens the database itself{cross}.",
        profile.database, e.label, e.in_use, e.budget
    )
}

/// Where a call names its data, once the driver has said what the database
/// it named means. Built only by [`target_of`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target<'a> {
    /// The connection itself: no database named, or the one it is bound to.
    Connection,
    /// A database on a MongoDB connection: the parent's client, re-tagged.
    MongoDatabase(&'a str),
    /// Another database on a SQL server: a per-database view with a session
    /// of its own, as the explorer opens.
    SqlDatabase(&'a str),
}

/// What a call's `schema` and `database` arguments address on a connection
/// with this `driver`, bound to `bound` (`""` when none).
///
/// Pure on purpose: it is the rule that decides whether a named database is
/// honoured, refused or — as it used to be on every SQL driver — dropped, and
/// a rule like that is tested on its own, not through a pool. On MongoDB
/// `schema` has always named the database, so it still does, and the two may
/// not disagree. On SQL `schema` is a namespace inside the database and plays
/// no part here. SQLite has one database per file, so naming another is an
/// error rather than a no-op that would answer for the file it has.
fn target_of<'a>(
    driver: crate::state::Driver,
    bound: &str,
    schema: Option<&'a str>,
    database: Option<&'a str>,
) -> Result<Target<'a>, String> {
    use crate::state::Driver;
    let named = |v: Option<&'a str>| v.map(str::trim).filter(|s| !s.is_empty());
    let (schema, database) = (named(schema), named(database));
    match driver {
        Driver::Mongo => match (database, schema) {
            (Some(db), Some(s)) if db != s => Err(format!(
                "`database` ({db:?}) and `schema` ({s:?}) both name the MongoDB database and \
                 disagree; pass only `database`"
            )),
            (Some(db), _) | (None, Some(db)) => Ok(Target::MongoDatabase(db)),
            (None, None) => Ok(Target::Connection),
        },
        Driver::Sqlite => match database {
            None => Ok(Target::Connection),
            Some(db) => Err(format!(
                "a SQLite connection is one database file, so `database` ({db:?}) cannot point \
                 it elsewhere; omit it"
            )),
        },
        Driver::Postgres | Driver::Mysql | Driver::MsSql => match database {
            Some(db) if db != bound => Ok(Target::SqlDatabase(db)),
            _ => Ok(Target::Connection),
        },
    }
}

/// Tool-argument shapes. Each derives [`Deserialize`] (so the `Parameters`
/// wrapper can parse the JSON-RPC `arguments`) and `JsonSchema` via rmcp's
/// re-exported `schemars` (so the tool advertises a schema to the client).
///
/// Every one is `deny_unknown_fields`, and that is a safety property, not
/// tidiness. serde's default drops an argument it does not know, so a client
/// that guessed a parameter — `database` on a tool that had none — got an
/// ordinary answer computed without it: rows from the connection's own
/// database presented as rows from the one it asked for. Refusing the call
/// names the field and lists the ones that exist (and the schema advertises
/// `additionalProperties: false`, so a client can know before it asks).
mod args {
    use super::Deserialize;

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Connection {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct CancelQuery {
        /// The connection the read runs on: the same name or id it was sent
        /// to with `run_query` / `run_queries`.
        pub connection_id: String,
        /// The read's `query_id`, from `running_queries`, or from the
        /// `run_query` / `run_queries` reply or timeout error that named it.
        pub query_id: String,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Tables {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// For MongoDB only: the database to list collections from, when the
        /// connection has no database bound; see [`Table::schema`]. On SQL
        /// drivers use `database` instead.
        #[serde(default)]
        pub schema: Option<String>,
        /// The database to work in, when it is not the one the connection is
        /// bound to (`list_connections`' `database`; `list_databases` names
        /// the others). SQL Server, MySQL and Postgres open a session in it;
        /// on MongoDB it is the database name. Refused on SQLite.
        #[serde(default)]
        pub database: Option<String>,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Table {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Schema / namespace. Omit for the driver default (Postgres
        /// `public`, MySQL current database, SQLite `main`). For MongoDB,
        /// this is the **database name** — required when the connection has
        /// no database bound (see `list_connections`' `database` field);
        /// opens (or reuses) a per-database view automatically.
        #[serde(default)]
        pub schema: Option<String>,
        pub table: String,
        /// The database the table is in, when it is not the one the
        /// connection is bound to. See `list_tables`' `database`.
        #[serde(default)]
        pub database: Option<String>,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Query {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// A single read-only statement: SQL (SELECT / WITH / SHOW / EXPLAIN
        /// / PRAGMA) for Postgres/MySQL/SQLite, or mongosh syntax
        /// (`db.<collection>.find({...})`) for MongoDB. Rejected otherwise
        /// unless the server runs with `--allow-writes`.
        pub sql: String,
        /// The database to run in, when it is not the one the connection is
        /// bound to (`list_connections`' `database` field). On MongoDB, the
        /// database `db.<collection>...` targets. Refused on SQLite.
        #[serde(default)]
        pub database: Option<String>,
    }

    // The batch tools' doc comments are their schema descriptions, sent to the
    // client in `tools/list` and carried in its context for the whole session:
    // kept short on purpose, since saving tokens is what these tools are for.

    /// Arguments for `run_queries`.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Queries {
        /// Connection name (or id) from `list_connections`.
        pub connection_id: String,
        /// Read-only statements, each run as `run_query` would. Results come
        /// back in the same order.
        pub queries: Vec<String>,
        /// Database to run in, when not the connection's own.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// One entry of `run_writes`.
    ///
    /// `#[schemars(inline)]` for the reason [`RowValueArg`] gives (issue #83).
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[schemars(inline)]
    pub struct WriteArg {
        /// One INSERT / UPDATE / DELETE (or MongoDB insert/update/replace/
        /// delete).
        pub sql: String,
        /// Rows this write must affect; any other count rolls back the whole
        /// batch.
        #[serde(default)]
        pub expect_rows: Option<u64>,
    }

    /// Arguments for `run_writes`.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Writes {
        /// Connection name (or id) from `list_connections`.
        pub connection_id: String,
        /// Row writes, applied in order inside one transaction.
        pub writes: Vec<WriteArg>,
        /// Read-only statements run after the commit, to check the result in
        /// the same call. Results come back in the same order.
        #[serde(default)]
        pub verify: Vec<String>,
        /// Database to run in, when not the connection's own.
        #[serde(default)]
        pub database: Option<String>,
        /// Seconds the call may run before it is cancelled and rolled back
        /// (default 300). Capped by the connection's MCP timeout, which the
        /// user sets in HuginnDB → Settings → MCP; the reply says what was
        /// applied when the cap lowered it.
        #[serde(default, deserialize_with = "super::lenient_opt_i64")]
        pub timeout_seconds: Option<i64>,
    }

    /// Arguments for `run_script`.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Script {
        /// Connection name (or id) from `list_connections`. SQL only.
        pub connection_id: String,
        /// The script: statements separated by `;` (T-SQL `GO` lines work
        /// too). Give this or `path`, not both.
        #[serde(default)]
        pub sql: Option<String>,
        /// Absolute path of a local `.sql` file to run instead of `sql` —
        /// the script never has to pass through the conversation.
        #[serde(default)]
        pub path: Option<String>,
        /// Wrap the script in one transaction (default true): all of it
        /// lands or none does. false runs it as written, its own
        /// BEGIN/COMMIT included.
        #[serde(default)]
        pub transaction: Option<bool>,
        /// Seconds the call may run before it is cancelled and rolled back
        /// (default 300). Capped by the connection's MCP timeout, which the
        /// user sets in HuginnDB → Settings → MCP; the reply says what was
        /// applied when the cap lowered it.
        #[serde(default, deserialize_with = "super::lenient_opt_i64")]
        pub timeout_seconds: Option<i64>,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Browse {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Schema / namespace. For MongoDB, this is the **database name** —
        /// required when the connection has no database bound; see
        /// [`Table::schema`].
        #[serde(default)]
        pub schema: Option<String>,
        pub table: String,
        /// Max rows to return this page. Clamped to the server's `--max-rows`.
        /// Accepts a JSON number, or (leniently) a numeric string — some MCP
        /// clients serialize integer arguments as strings.
        #[serde(default, deserialize_with = "super::lenient_opt_i64")]
        pub limit: Option<i64>,
        /// Rows to skip (pagination offset). Same lenient number parsing as
        /// `limit`.
        #[serde(default, deserialize_with = "super::lenient_opt_i64")]
        pub offset: Option<i64>,
        /// The database the table is in, when it is not the one the
        /// connection is bound to. See `list_tables`' `database`.
        #[serde(default)]
        pub database: Option<String>,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Privileges {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// User/role as returned by `list_users` (MySQL: `user@host`).
        pub user: String,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct PulseMetrics {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Canonical metric name from Pulse's catalogue (`pulse_health`'s
        /// reply lists which ones this connection's engine reports), e.g.
        /// `"queries"`, `"connections_active"`.
        pub metric: String,
        /// Only points at or after this epoch-millisecond timestamp.
        pub since_ms: i64,
    }

    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct PulseExplain {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// One runnable statement to explain, written exactly as you would
        /// pass it to `run_query` — on MongoDB *without* `.explain(…)`, e.g.
        /// `db.orders.aggregate([...])`. Must be read-only and a single
        /// statement; rejected otherwise, same as `run_query`.
        pub sample: String,
        /// MongoDB's explain verbosity: `"queryPlanner"` (default) returns
        /// the chosen plan without running the statement;
        /// `"executionStats"` runs it to completion and reports documents
        /// examined, keys examined and time per stage — the same cost as
        /// running it with `run_query`, bounded by the connection's
        /// operation timeout. MySQL and SQL Server accept only
        /// `"queryPlanner"`.
        //
        // Plain `//`, not `///`: schemars publishes doc comments as the
        // parameter's description, and this note is for us, not the model.
        // A string rather than an enum so the advertised schema stays flat
        // (an enum field makes schemars emit `$ref`/`$defs`, issue #83);
        // `explain_mode` turns it into the typed value the bridge carries.
        #[serde(default)]
        pub verbosity: Option<String>,
        /// The database to explain in, when it is not the one the connection
        /// is bound to. Same field `run_query` takes for the same reason.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Hand-written schema for a PK scalar value: a JSON string, number,
    /// boolean or null. `serde_json::Value`'s derived schema is the bare
    /// boolean `true` ("matches anything") — valid JSON Schema, but some MCP
    /// clients' `tools/list` ingestion assumes every (sub-)schema node is an
    /// object and chokes on it, silently dropping every tool for that
    /// session (see CHANGELOG / issue #83). This constrains the advertised
    /// shape to what a PK value actually is without touching the Rust type
    /// (still `serde_json::Value` end-to-end, so deserialization/handlers
    /// are unaffected).
    fn pk_scalar_schema(_generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": ["string", "number", "boolean", "null"]
        })
    }

    fn pk_values_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let item = pk_scalar_schema(generator);
        schemars::json_schema!({
            "type": "array",
            "items": item
        })
    }

    fn pk_value_rows_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let item = pk_values_schema(generator);
        schemars::json_schema!({
            "type": "array",
            "items": item
        })
    }

    /// One column/value pair for `insert_row`. Mirrors the desktop
    /// `RowValue` (values travel as text; the driver casts to the column
    /// type). Split out with its own `JsonSchema` so the tool advertises a
    /// schema — the command-layer `RowValue` derives only `Deserialize`.
    ///
    /// `#[schemars(inline)]`: without it, schemars hoists this struct into a
    /// root-level `$defs` entry and references it via `$ref` from
    /// `InsertRow.values`'s `items` — the first `$ref`/`$defs` shape in this
    /// server's `tools/list` output, and (per issue #83) a shape some MCP
    /// clients' schema ingestion doesn't expect. Inlining keeps the object
    /// schema written directly where it's used.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    #[schemars(inline)]
    pub struct RowValueArg {
        /// Column name.
        pub column: String,
        /// Value as text; `null` writes a SQL `NULL`. Omitted columns fall
        /// back to their database default.
        #[serde(default)]
        pub value: Option<String>,
        /// Optional raw column type (e.g. `"BIT"`) so drivers that need
        /// special binding get it right; safe to omit.
        #[serde(default)]
        pub column_type: Option<String>,
    }

    /// Arguments for the `insert_row` write tool.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct InsertRow {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Schema / namespace (see [`Table::schema`]; MongoDB database name).
        #[serde(default)]
        pub schema: Option<String>,
        pub table: String,
        /// PK column to recover the generated id via `RETURNING` (Postgres);
        /// MySQL/SQLite report the last insert id automatically.
        #[serde(default)]
        pub pk_column: Option<String>,
        /// Columns to populate.
        pub values: Vec<RowValueArg>,
        /// The database the table is in, when it is not the one the
        /// connection is bound to.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Arguments for the `update_cell` write tool — updates one column of the
    /// single row addressed by the full primary key.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct UpdateCell {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        #[serde(default)]
        pub schema: Option<String>,
        pub table: String,
        /// Ordered PK column names (composite keys supported).
        pub pk_columns: Vec<String>,
        /// PK values parallel to `pk_columns`, identifying the one row.
        #[schemars(schema_with = "pk_values_schema")]
        pub pk_values: Vec<serde_json::Value>,
        /// Column to update.
        pub column: String,
        /// New value as text; `null` sets SQL `NULL`.
        #[serde(default)]
        pub value: Option<String>,
        /// Optional raw column type (e.g. `"BIT"`); safe to omit.
        #[serde(default)]
        pub column_type: Option<String>,
        /// The database the table is in, when it is not the one the
        /// connection is bound to.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Arguments for the `delete_rows` write tool. Each entry in
    /// `pk_value_rows` is one full-PK tuple, parallel to `pk_columns`.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct DeleteRows {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        #[serde(default)]
        pub schema: Option<String>,
        pub table: String,
        /// Ordered PK column names (composite keys supported).
        pub pk_columns: Vec<String>,
        /// One PK-value tuple per row to delete, each parallel to
        /// `pk_columns`.
        #[schemars(schema_with = "pk_value_rows_schema")]
        pub pk_value_rows: Vec<Vec<serde_json::Value>>,
        /// The database the table is in, when it is not the one the
        /// connection is bound to.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Arguments for the `save_view` write tool — creates, redefines or renames
    /// a view.
    ///
    /// Every field is a plain scalar (`String` / `Option<String>` / `bool`): no
    /// `serde_json::Value`, no nested struct, no `Vec`. That is a design
    /// constraint, not luck — it is why the derived schema needs none of the
    /// hand-written `json_schema!` helpers above, and it is the reason `query`
    /// carries a MongoDB pipeline as *text* rather than as structured JSON (see
    /// its own note).
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct SaveView {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Schema / namespace. Omit for the driver default. For MongoDB this is
        /// the **database name** — required when the connection has no database
        /// bound (see [`Table::schema`]).
        #[serde(default)]
        pub schema: Option<String>,
        /// The view's name after this call.
        pub name: String,
        /// SQL drivers: the view body only — a bare `SELECT ...`, WITHOUT a
        /// surrounding `CREATE VIEW ... AS`, which this tool adds itself.
        ///
        /// MongoDB: the aggregation pipeline as source text, exactly as you
        /// would type it in `mongosh` — `[{ $match: { _id: ObjectId("...") } }]`.
        /// Relaxed JSON with `ObjectId(...)` / `NumberLong(...)` constructors is
        /// accepted and is the only correct way to express those values: plain
        /// JSON would store a string where the view needs an ObjectId, leaving a
        /// view that matches nothing.
        pub query: String,
        /// The view's CURRENT name, when this call is also a rename. Omit
        /// otherwise. You never supply the old body — the tool reads the
        /// existing definition itself. Not supported on MongoDB, which cannot
        /// rename a view.
        #[serde(default)]
        pub rename_from: Option<String>,
        /// MongoDB only: the collection (or view) the pipeline reads from
        /// (`viewOn`). Required when creating a view; when redefining one it
        /// defaults to the existing source. Ignored on SQL drivers.
        #[serde(default)]
        pub view_on: Option<String>,
        /// Dry run: return the exact statements this call would execute (and, on
        /// MongoDB, the pipeline as it would be stored) and run nothing.
        /// Allowed on a read-only connection.
        #[serde(default)]
        pub preview: bool,
        /// The database the view is in, when it is not the one the
        /// connection is bound to.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Arguments for the `drop_view` write tool.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct DropView {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// Schema / namespace; the **database name** for MongoDB. See
        /// [`Table::schema`].
        #[serde(default)]
        pub schema: Option<String>,
        /// The view to drop, as reported by `list_tables` with `kind: "view"`.
        /// Refused if the name is not a view: on MongoDB a view and a collection
        /// share one namespace, so the catalog is checked before anything is
        /// dropped.
        pub view: String,
        /// The database the view is in, when it is not the one the
        /// connection is bound to.
        #[serde(default)]
        pub database: Option<String>,
    }

    /// Arguments for the `create_index` write tool (MongoDB only).
    ///
    /// **Flat on purpose.** The obvious shape is one nested `spec` object
    /// mirroring `NewMongoIndexSpec`, and `schemars` renders a nested struct as
    /// a `$ref` into `$defs` — which is exactly what made some clients drop
    /// *every* tool from `tools/list` in #83. Every field here is a string,
    /// bool, number or null, and the struct is assembled into the backend DTO
    /// by the tool body.
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct CreateIndex {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// MongoDB database to target on a multi-database connection. See
        /// [`Table::schema`].
        #[serde(default)]
        pub schema: Option<String>,
        /// The collection to index.
        pub collection: String,
        /// The key document, as source text: `{createdAt: -1}`,
        /// `{location: "2dsphere"}`, `{title: "text", body: "text"}`. Relaxed
        /// JSON is accepted (unquoted keys, single quotes, trailing commas), and
        /// key **order matters** — a compound index is only usable in the order
        /// it was declared.
        pub keys: String,
        /// Blank falls back to the `field_1_other_-1` convention MongoDB's own
        /// helpers use.
        #[serde(default)]
        pub name: Option<String>,
        #[serde(default)]
        pub unique: bool,
        #[serde(default)]
        pub sparse: bool,
        /// Create it hidden — invisible to the query planner but fully
        /// maintained. The reversible way to rehearse a drop.
        #[serde(default)]
        pub hidden: bool,
        /// TTL in seconds. Requires a single-field index on a date field.
        #[serde(default)]
        pub expire_after_seconds: Option<i64>,
        /// Partial-index predicate, as source text. Omit for a full index —
        /// `{}` is *not* the same thing, it is a predicate that matches
        /// everything.
        #[serde(default)]
        pub partial_filter_expression: Option<String>,
        /// Collation document, as source text.
        #[serde(default)]
        pub collation: Option<String>,
        /// Per-field weights for a text index, as source text.
        #[serde(default)]
        pub weights: Option<String>,
        /// Default language for a text index.
        #[serde(default)]
        pub default_language: Option<String>,
        /// A source-text document merged into the spec last and allowed to win —
        /// the escape hatch for options with no field above
        /// (`wildcardProjection`, `storageEngine`, …).
        #[serde(default)]
        pub extra_options: Option<String>,
    }

    /// Arguments for the `drop_index` write tool (MongoDB only).
    #[derive(Debug, Deserialize, schemars::JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct DropIndex {
        /// The connection to work on: its **name** as shown in HuginnDB
        /// (matched case-insensitively), or its profile id. Both are reported
        /// by `list_connections`; prefer the name.
        pub connection_id: String,
        /// MongoDB database to target on a multi-database connection. See
        /// [`Table::schema`].
        #[serde(default)]
        pub schema: Option<String>,
        pub collection: String,
        /// The index name, exactly as `list_indexes` reports it. `_id_` is
        /// refused — MongoDB maintains it for every collection.
        pub name: String,
    }
}

/// The MCP server. `Clone` (cheap — everything is behind `Arc`) as required by
/// the tool router.
#[derive(Clone)]
pub struct Huginn {
    state: Arc<AppState>,
    /// Link to a running desktop app, when the bridge is enabled and
    /// reachable — attached at startup or on a later call (see
    /// [`crate::bridge::client::BridgeSlot`]). While it has none, this process
    /// owns its own pools, exactly as it did before the bridge existed.
    bridge: Arc<crate::bridge::client::BridgeSlot>,
    config: Arc<Config>,
    tool_router: ToolRouter<Self>,
}

/// Audit entry for a write that was executed by the desktop app on this
/// sidecar's behalf.
///
/// The local path is audited from inside the `_inner` functions, which see the
/// real SQL and row counts. A bridged write is executed elsewhere, so what we
/// can honestly record is the *request we sent* — which is arguably the more
/// useful provenance line for an audit log whose subject is "what did the AI
/// ask for".
fn audit_entry(request: &BridgeRequest, error: Option<&str>) -> LogEntry {
    // The timeout a long call was given goes on the line with it: when one is
    // cancelled, the error says so, and the reader needs both halves.
    let timeout = match request {
        BridgeRequest::RunScript { timeout_secs, .. }
        | BridgeRequest::RunWriteBatch { timeout_secs, .. } => timeout_secs
            .map(|s| format!(" timeout={s}s"))
            .unwrap_or_default(),
        _ => String::new(),
    };
    let mut entry = LogEntry::new(crate::log_bus::LogKind::Sql)
        .message(format!("mcp bridge: {}", request.label()))
        .sql(format!("[via bridge] {}{timeout}", request.label()));
    if let Some(id) = bridged_connection_id(request) {
        entry = entry.connection_id(id);
    }
    if let Some(e) = error {
        entry = entry.error(e);
    }
    entry
}

/// The connection a bridged write targeted, for the audit line.
fn bridged_connection_id(request: &BridgeRequest) -> Option<String> {
    match request {
        BridgeRequest::RunStatement { policy_id, .. }
        | BridgeRequest::RunWriteBatch { policy_id, .. }
        | BridgeRequest::RunScript { policy_id, .. }
        | BridgeRequest::InsertRow { policy_id, .. }
        | BridgeRequest::UpdateCell { policy_id, .. }
        | BridgeRequest::DeleteRows { policy_id, .. }
        // Not `PreviewViewChange`: a dry run is not audited, so it never
        // reaches here.
        | BridgeRequest::ApplyViewChange { policy_id, .. }
        | BridgeRequest::DropView { policy_id, .. }
        | BridgeRequest::CreateMongoIndex { policy_id, .. }
        | BridgeRequest::DropMongoIndex { policy_id, .. } => Some(policy_id.clone()),
        // Careful when adding a write variant: this arm makes forgetting one a
        // silent `conn=-` in `mcp-audit.log` rather than a compile error.
        _ => None,
    }
}

/// Serialise a backend DTO into a text tool result.
///
/// **Compact, never pretty-printed.** The reader is a model, and every byte of
/// this lands in its context and is billed against the user's plan. Pretty
/// printing put each cell of `rows: [[…]]` on its own indented line, so a
/// result set paid a newline-and-indent run per *cell* — a 50-row, 6-column
/// page came out ~43% larger than the same JSON compact, with nothing gained
/// for a reader that does not need the whitespace to parse it. The AI panel's
/// tool results (`ai::exec`) were already compact for the same reason.
/// Read the `.sql` file `run_script` was pointed at, for the sidecar to send
/// as text (ADR #121).
///
/// Read here, never by the app: the bridge carries the script, so the desktop
/// app does not open files because a bridge client named one. Only an absolute
/// path to a `.sql` file, so the argument cannot be turned into "read me any
/// file" — the contents are executed, not returned, but a failure message
/// quotes the start of the statement it names. UTF-8, with or without a BOM,
/// and UTF-16 with a BOM, which is what SQL Server Management Studio saves.
async fn read_script_file(path: &str) -> Result<String, ErrorData> {
    let invalid = |msg: String| ErrorData::invalid_params(msg, None);
    let p = std::path::Path::new(path);
    if !p.is_absolute() {
        return Err(invalid(format!(
            "`path` must be absolute ({path:?} is not)"
        )));
    }
    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("sql")) {
        return Err(invalid(format!(
            "`path` must name a .sql file ({path:?} does not)"
        )));
    }
    let meta = tokio::fs::metadata(p)
        .await
        .map_err(|e| invalid(format!("cannot read {path:?}: {e}")))?;
    if !meta.is_file() {
        return Err(invalid(format!("{path:?} is not a file")));
    }
    if meta.len() > crate::commands::script::MAX_SCRIPT_BYTES as u64 {
        return Err(invalid(format!(
            "{path:?} is {} bytes; run_script takes at most {}. Split it.",
            meta.len(),
            crate::commands::script::MAX_SCRIPT_BYTES
        )));
    }
    let bytes = tokio::fs::read(p)
        .await
        .map_err(|e| invalid(format!("cannot read {path:?}: {e}")))?;
    decode_script(&bytes).ok_or_else(|| {
        invalid(format!(
            "{path:?} is not UTF-8 (or UTF-16 with a byte-order mark). Save it as UTF-8."
        ))
    })
}

/// The text of a script file: UTF-8 (BOM stripped), or UTF-16 LE/BE when a BOM
/// says so. `None` for anything else.
fn decode_script(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        if !rest.len().is_multiple_of(2) {
            return None;
        }
        let units: Vec<u16> = rest.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect();
        String::from_utf16(&units).ok()
    };
    match bytes {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        _ => String::from_utf8(bytes.to_vec()).ok(),
    }
}

/// Run a read tool's body until the MCP client cancels the request.
///
/// rmcp turns the client's `notifications/cancelled` — Claude Desktop sends it
/// when its own 60 s wait runs out — into a token on the request's context,
/// and does nothing else: the handler runs on unless it looks (ADR #130 found
/// nothing did). Dropping `body` is the cancel. On the bridge it drops the
/// call, whose connection then shuts its write half and the app stops the
/// statement on the server; on this process's own pools it drops the read,
/// which does the same (`commands::query::execute_read_bounded`).
///
/// Reads only. A write that was sent finishes and is audited whatever the
/// client does: its outcome must stay known (ADR #130).
async fn until_cancelled(
    context: &RequestContext<RoleServer>,
    body: impl std::future::Future<Output = Result<CallToolResult, ErrorData>>,
) -> Result<CallToolResult, ErrorData> {
    tokio::select! {
        result = body => result,
        _ = context.ct.cancelled() => Err(ErrorData::internal_error(
            "the MCP client cancelled this call; the statement was stopped on the server",
            None,
        )),
    }
}

fn ok_json<T: serde::Serialize>(value: &T) -> Result<CallToolResult, ErrorData> {
    let text =
        serde_json::to_string(value).map_err(|e| ErrorData::internal_error(e.to_string(), None))?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}

/// Map a backend [`crate::error::AppError`] onto an MCP error.
/// Every tool that can change a database. The write half of the surface.
///
/// Kept as one list because three separate places need exactly it and would
/// otherwise each keep their own copy: the `--read-only` gate below, and the
/// two tests that pin down their annotations.
const WRITE_TOOLS: [&str; 10] = [
    "run_write",
    "run_writes",
    "run_script",
    "insert_row",
    "update_cell",
    "delete_rows",
    "save_view",
    "drop_view",
    "create_index",
    "drop_index",
];

/// Remove every write tool from the surface, for a process started with
/// `--read-only`.
///
/// The flag already forces each connection to [`McpWritePolicy::ReadOnly`], so
/// these eight could only ever answer with a refusal. Taking them off
/// `tools/list` instead says the same thing earlier and cheaper: the model
/// never spends a turn discovering that this deployment does not write, and
/// nothing in the client's context suggests it might. `ToolRouter::call`
/// refuses a disabled route as well, so this is a gate rather than a
/// presentation trick.
///
/// **This is the only thing allowed to vary the tool surface, and `--read-only`
/// is the only input allowed to vary it.** A client fetches `tools/list` once,
/// at startup, and caches it for the session — while exposure and per-connection
/// write policy are deliberately re-read on every call so they can change under
/// a running client (ADR #58). Deriving the surface, or a tool's annotations,
/// from those would go stale in the unsafe direction the moment a connection was
/// raised to `data`: the client would keep believing no write was possible and
/// an auto-approving mode would skip the confirmation the user thought they had.
/// The policy gate would still hold; the prompt would not. `--read-only` cannot
/// go stale, because it is a process argument fixed for the life of this
/// sidecar.
fn disable_write_tools(router: &mut ToolRouter<Huginn>) {
    for name in WRITE_TOOLS {
        router.disable_route(name);
    }
}

/// Resolve a client-supplied connection reference — a profile **id or name** —
/// to the canonical id, among the connections `config` exposes.
///
/// Names are accepted because the id is a uuid the user never chose and should
/// never have to see: `list_connections` reports both, and asking a model to
/// copy a uuid across every subsequent call only invited it to get one
/// character wrong. The id stays the identity — names are neither unique nor
/// stable, and a rename must not silently repoint a saved reference — so an id
/// always wins over a name that happens to equal it, and an ambiguous name is
/// an error naming the candidates rather than a guess.
///
/// Resolution is scoped to *exposed* connections throughout: a name must not be
/// able to reach a profile the user did not expose, and — the more useful half
/// — a reference naming a real but unexposed connection is told exactly that,
/// with the fix that applies to how this server was started, instead of
/// "unknown connection".
fn resolve_connection(
    config: &Config,
    reference: &str,
    profiles: &[crate::state::ConnectionProfile],
) -> Result<String, ErrorData> {
    let reference = reference.trim();
    if reference.is_empty() {
        return Err(ErrorData::invalid_params(
            "connection_id is required: pass the name or id of a connection from \
             `list_connections`"
                .to_string(),
            None,
        ));
    }
    let exposed: Vec<&crate::state::ConnectionProfile> =
        profiles.iter().filter(|p| config.exposes(p)).collect();

    if let Some(p) = exposed.iter().find(|p| p.id == reference) {
        return Ok(p.id.clone());
    }
    let by_name: Vec<&&crate::state::ConnectionProfile> = exposed
        .iter()
        .filter(|p| p.name.eq_ignore_ascii_case(reference))
        .collect();
    match by_name.as_slice() {
        [one] => return Ok(one.id.clone()),
        [] => {}
        many => {
            let candidates = many
                .iter()
                .map(|p| format!("{:?} (id {}, host {})", p.name, p.id, p.host))
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ErrorData::invalid_params(
                format!(
                    "{reference:?} matches {} exposed connections — pass the id instead: \
                     {candidates}",
                    many.len()
                ),
                None,
            ));
        }
    }

    // Known but not exposed is a different problem with a different fix, and by
    // far the likelier of the two.
    if let Some(p) = profiles
        .iter()
        .find(|p| p.id == reference || p.name.eq_ignore_ascii_case(reference))
    {
        return Err(ErrorData::invalid_params(
            if config.pinned.is_some() {
                format!(
                    "connection {:?} exists but this MCP server was started with an explicit \
                     --connections list that does not include it (id {})",
                    p.name, p.id
                )
            } else {
                format!(
                    "connection {:?} exists but is not exposed to MCP — tick it in HuginnDB → \
                     Settings → MCP (id {})",
                    p.name, p.id
                )
            },
            None,
        ));
    }
    Err(ErrorData::invalid_params(
        format!(
            "unknown connection {reference:?}. Exposed: {}",
            summarize_names(&exposed)
        ),
        None,
    ))
}

/// Render an exposed-connection list for an error message, bounded.
///
/// Names, not ids: the whole point of accepting a name is that the caller need
/// never see a uuid, so the recovery hint must not hand it one. Capped because
/// this goes into a model's context on every miss, and a machine with forty
/// exposed connections would spend more of it on the apology than on the work.
fn summarize_names(exposed: &[&crate::state::ConnectionProfile]) -> String {
    const MAX: usize = 10;
    if exposed.is_empty() {
        return "none — tick the connections you want reachable in HuginnDB → Settings → MCP"
            .to_string();
    }
    let mut names: Vec<&str> = exposed.iter().map(|p| p.name.as_str()).collect();
    names.sort_unstable();
    let shown = names
        .iter()
        .take(MAX)
        .map(|n| format!("{n:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > MAX {
        format!("{shown}, and {} more", names.len() - MAX)
    } else {
        shown
    }
}

/// Say on stderr (stdout is the JSON-RPC channel) that the app stopped
/// serving the bridge and this process falls back to its own pools.
fn note_bridge_gone(why: &str) {
    eprintln!(
        "[huginndb-mcp] the HuginnDB app is no longer serving the bridge \
         ({why}); falling back to this process's own connection pools"
    );
}

/// Map a backend error onto an MCP error, keeping its structured half (a
/// read's timeout: its id, state and limit — ADR #140) as the error's `data`.
fn to_err(e: crate::error::AppError) -> ErrorData {
    ErrorData::internal_error(e.to_string(), e.detail())
}

/// What `run_query` / `run_queries` say to a MongoDB `.explain(…)`.
///
/// The mongosh grammar has no `.explain()`, so the statement lands in the
/// strictest tier like anything else it cannot parse — correctly, since the
/// classifier cannot vouch for text it did not understand. What it must not
/// do is answer with the generic "this one writes, call `run_write`": a model
/// takes that literally, and the one tool that answers the question
/// (`pulse_explain`) is a read.
const MONGO_EXPLAIN_HINT: &str = "MongoDB's .explain() is not supported here. Call \
     `pulse_explain` with the statement itself, without .explain() (e.g. \
     `db.c.aggregate([...])`), and verbosity \"executionStats\" if you need what each \
     stage examined and how long it took; the default \"queryPlanner\" returns the plan \
     without running the statement.";

/// The refusal for a `db.…` statement the mongosh grammar cannot read, or
/// `None` when it can (or is SQL). `.explain()` is left to
/// [`MONGO_EXPLAIN_HINT`], which says where to go instead.
///
/// Names the parser's own reason, which already lists what it accepts at the
/// point it stopped (methods, cursor modifiers, constructors), and the shape
/// of a read, so the caller can rewrite rather than escalate to `run_write`.
fn unreadable_mongo(sql: &str) -> Option<String> {
    if is_mongo_explain(sql) {
        return None;
    }
    let reason = crate::db::classify::mongo_parse_error(sql)?;
    Some(format!(
        "This MongoDB statement could not be read, so it was not run (it was not refused for \
         writing): {reason}. Write it as db.<collection>.<method>(…): reads are find, findOne, \
         aggregate, countDocuments and distinct, with .sort/.limit/.skip/.projection/.collation/\
         .hint after find; values are JSON plus ObjectId(\"…\") and ISODate(\"2024-01-01T00:00:00Z\")."
    ))
}

/// Whether `sql` is a MongoDB shell statement that calls `.explain(`.
///
/// A text test, not a parse: the point is precisely that the parser rejects
/// it. It only ever chooses which refusal text to send, never whether to
/// refuse, so a false positive (`.explain(` inside a string literal of a
/// statement that was refused anyway) costs a less apt message and nothing
/// more.
fn is_mongo_explain(sql: &str) -> bool {
    crate::db::mongo::shell::looks_like_mongo(sql)
        && sql
            .match_indices(".explain")
            .any(|(i, m)| sql[i + m.len()..].trim_start().starts_with('('))
}

/// `pulse_explain`'s `verbosity` argument as the bridge's typed mode.
///
/// MongoDB's own names, since those are what a model writing `.explain(…)`
/// already reaches for. `allPlansExecution` is refused rather than mapped to
/// the nearest mode: answering a different question than the one asked is
/// the failure this whole path exists to stop.
fn explain_mode(verbosity: Option<&str>) -> Result<crate::pulse::ExplainMode, ErrorData> {
    use crate::pulse::ExplainMode;
    match verbosity.map(str::trim) {
        None | Some("") | Some("queryPlanner") => Ok(ExplainMode::Plan),
        Some("executionStats") => Ok(ExplainMode::Execution),
        Some(other) => Err(ErrorData::invalid_params(
            format!(
                "unknown verbosity {other:?}: use \"queryPlanner\" (the plan, not run) or \
                 \"executionStats\" (runs the statement, MongoDB only)"
            ),
            None,
        )),
    }
}

/// File name of the append-only audit log for MCP writes.
const AUDIT_FILE: &str = "mcp-audit.log";

/// Resolve the audit-log path: `<config-dir>/HuginnDB/mcp-audit.log`, the same
/// directory `profiles.json` lives in. Returns `None` if no config dir is
/// available (audit then silently degrades to no-op — it must never fail a
/// write).
fn audit_log_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|base| base.join(crate::app_identity::APP_DIR).join(AUDIT_FILE))
}

/// [`LogSink`] that appends a line to `mcp-audit.log` for every write the
/// sidecar performs (both successes and failures — the shared `_inner` cores
/// emit a [`LogEntry`] on each path). Reads use a [`NoopSink`] instead, so the
/// audit log is a clean record of state-changing operations only.
///
/// Since the sidecar can't show an interactive permission prompt (it's a
/// headless process the MCP client spawns), this log — plus the per-action
/// approval the MCP client itself asks for — is the accountability mechanism:
/// the user can see exactly which writes ran, against which connection, and
/// what they touched. Emission is fire-and-forget: any I/O error is swallowed
/// so it can never fail the originating DB operation.
struct AuditSink {
    path: Option<std::path::PathBuf>,
    /// `user=… role=…` — who the AI acted for, under which policy role
    /// (`crate::policy::audit_identity`).
    who: String,
}

impl AuditSink {
    fn new(state: &AppState) -> Self {
        Self {
            path: audit_log_path(),
            who: crate::policy::audit_identity(state),
        }
    }
}

impl LogSink for AuditSink {
    fn log(&self, entry: LogEntry) {
        use std::io::Write;
        let Some(path) = &self.path else { return };
        let outcome = match (&entry.error, entry.rows_affected) {
            (Some(err), _) => format!("ERROR {err}"),
            (None, Some(n)) => format!("rows={n}"),
            (None, None) => "ok".to_string(),
        };
        let line = format!(
            "{} {} conn={} driver={} {} sql={}\n",
            entry.timestamp_ms,
            self.who,
            entry.connection_id.as_deref().unwrap_or("-"),
            entry.driver.as_deref().unwrap_or("-"),
            outcome,
            entry.sql.as_deref().unwrap_or("-"),
        );
        // Best-effort append; ignore any failure (see the struct doc).
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }
}

#[tool_router]
impl Huginn {
    fn new(
        state: Arc<AppState>,
        config: Arc<Config>,
        bridge: Arc<crate::bridge::client::BridgeSlot>,
    ) -> Self {
        let mut tool_router = Self::tool_router();
        if config.read_only {
            disable_write_tools(&mut tool_router);
        }
        Self {
            state,
            config,
            bridge,
            tool_router,
        }
    }

    /// Run one data-path call, through the desktop app when the bridge is up
    /// and against this process's own pools otherwise.
    ///
    /// `audit` marks a call that must land in `mcp-audit.log`. On the local
    /// path the `_inner` function does that itself through the sink it is
    /// handed; on the bridged path execution happens in the *app*, so the entry
    /// is written here instead — losing the audit trail because a write was
    /// proxied would be a straight regression of a documented security feature.
    /// What gets recorded there describes the request this sidecar sent, which
    /// is arguably the better provenance anyway.
    async fn call(&self, request: BridgeRequest, audit: bool) -> AppResult<serde_json::Value> {
        use crate::bridge::client::BridgeError;
        if let Some(bridge) = self.bridge.get().await {
            match bridge.call(&request).await {
                Ok(value) => {
                    if audit {
                        AuditSink::new(&self.state).log(audit_entry(&request, None));
                    }
                    return Ok(value);
                }
                Err(BridgeError::Remote { message, detail }) => {
                    // The app answered, and the answer was a failure. Report it:
                    // re-running against a local pool could double-apply a write
                    // whose reply was merely lost. See `BridgeClient::call`.
                    // `Bridged`, not a prefixed variant: the app already
                    // rendered its error, prefix and all.
                    if audit {
                        AuditSink::new(&self.state).log(audit_entry(&request, Some(&message)));
                    }
                    return Err(crate::error::AppError::Bridged { message, detail });
                }
                Err(BridgeError::Unreachable(why)) => {
                    // The request never left this process — the app shut down,
                    // or was never there. Falling through to a local pool is
                    // safe precisely because nothing was sent. Say so on stderr
                    // (stdout is the JSON-RPC channel): the user's connection
                    // footprint just changed shape, and silently growing a
                    // second budget is the thing this whole bridge exists to
                    // avoid doing invisibly.
                    note_bridge_gone(&why);
                }
            }
        }
        // No app to ask: this process would open its own pools, with secrets
        // it can only read when the app lock is off. It has no way to unlock,
        // so the answer is to open the app (ADR #118).
        if crate::vault::is_locked() {
            return Err(crate::error::AppError::Locked);
        }
        let audit_sink = AuditSink::new(&self.state);
        let noop = NoopSink;
        let sink: &dyn LogSink = if audit { &audit_sink } else { &noop };
        crate::bridge::exec::execute(&self.state, sink, &request).await
    }

    /// Ask the desktop app to open `id`, when a bridge is attached.
    ///
    /// `Some` is the app's answer, success or failure. `None` means there is
    /// no app to ask — no bridge, or one that turned out to be unreachable —
    /// and the caller opens a pool of its own.
    ///
    /// Not through [`Self::call`]: its fallback for an unreachable app is to
    /// run the request locally, and `bridge::exec::execute` refuses
    /// `EnsureConnected` by design (opening a pool differs per side). So when
    /// the app went away, every tool call — each one starts with this — failed
    /// with "ensure_connected must be handled by the caller", even though
    /// everything around it promised a fall back to local pools. An unreachable
    /// app is exactly the safe case for falling back: nothing was sent.
    async fn ensure_via_bridge(&self, id: &str) -> Option<AppResult<()>> {
        use crate::bridge::client::BridgeError;
        let bridge = self.bridge.get().await?;
        let request = BridgeRequest::EnsureConnected {
            connection_id: id.to_string(),
        };
        match bridge.call(&request).await {
            Ok(_) => Some(Ok(())),
            Err(BridgeError::Remote { message, detail }) => {
                Some(Err(crate::error::AppError::Bridged { message, detail }))
            }
            Err(BridgeError::Unreachable(why)) => {
                eprintln!(
                    "[huginndb-mcp] the HuginnDB app is no longer serving the bridge ({why}); {}",
                    format_args!("opening this process's own pool for {id}")
                );
                None
            }
        }
    }

    /// Ensure a live pool exists for `id`, opening one lazily on first use.
    ///
    /// Enforces the allowlist, resolves the password (and any SSH secret) from
    /// the OS keychain, and caches the pool in the shared [`AppState`] with no
    /// keepalive heartbeat (a short-lived headless process doesn't need one).
    ///
    /// **Dials what `profiles.json` says now**, not what it said when this
    /// process started. It used to open from the startup snapshot and reuse
    /// any pool it already held, so a connection repointed in HuginnDB (same
    /// server, `db-1` → `db-2`) kept answering from `db-1` — after the idle
    /// reaper closed the pool too, since the reopen read the same snapshot —
    /// until the MCP client was restarted. Exposure and write policy were
    /// already re-read per call; where the connection goes now is as well.
    async fn ensure_connected(&self, id: &str) -> AppResult<()> {
        let profiles = self.all_profiles();
        // Second line of defence. Every tool canonicalises its argument through
        // `canonical_connection` first, which already resolves only among
        // exposed profiles — but that is a convention a new tool can forget,
        // and this is the gate, so it re-asks the question against disk here
        // where no caller can skip it.
        if !profiles.iter().any(|p| p.id == id && self.is_exposed(p)) {
            return Err(crate::error::AppError::InvalidInput(format!(
                "connection {id:?} is not exposed to this MCP server (tick it in HuginnDB → \
                 Settings → MCP, or pass --connections {id})"
            )));
        }
        // Bring the in-memory copy up to date as well. The `_inner` functions
        // this process runs read profiles from `AppState` rather than from
        // disk — a Mongo connection's bound database, among others — and here
        // that copy is only ever a cache: the sidecar never edits a profile.
        *self.state.profiles.write() = profiles.clone();
        // And the organization's policy, before a pool is opened either here
        // or by the app — which checks it again on its side.
        crate::policy::enforce(
            &self.state,
            &BridgeRequest::EnsureConnected {
                connection_id: id.to_string(),
            },
        )?;
        // With the bridge up, pool ownership belongs to the desktop app: ask it
        // to open the connection and keep none of our own. The local
        // `contains` check below is deliberately *not* consulted first — this
        // process holds no pool in that mode, so it would always miss.
        if let Some(answer) = self.ensure_via_bridge(id).await {
            return answer;
        }
        // Opening a pool of our own needs the app lock off — and not only for
        // connections with a password: with the lock on, nothing is reached
        // without the app (ADR #118).
        if crate::vault::is_locked() {
            return Err(crate::error::AppError::Locked);
        }
        let profile = profiles
            .into_iter()
            .find(|p| p.id == id)
            .ok_or_else(|| crate::error::AppError::NotFound(format!("profile {id}")))?;
        self.open_local(profile).await
    }

    /// The half of [`Self::ensure_connected`] that runs when this process owns
    /// its pools: reuse the one it holds for `profile`, or open one.
    ///
    /// **Single-flight per id**, through the same [`AppState::open_lock`] the
    /// app's `connect_inner` takes (ADR #104). `rmcp` serves every request on
    /// its own task, and a model routinely calls several tools at once — three
    /// `describe_table`s, say — each of which starts here. Without the lock all
    /// of them found the id absent and all of them dialled: for a tunnelled
    /// connection, that many SSH handshakes against the same bastion inside a
    /// second, which is precisely what a "new connections per minute" rule on
    /// port 22 bans. Each later insert then replaced the earlier pool with a bare
    /// `Drop`. Now the second caller waits and finds the first one's pool.
    ///
    /// Split out from `ensure_connected` so it can be tested without reading the
    /// real `profiles.json` (convention #52).
    async fn open_local(&self, profile: crate::state::ConnectionProfile) -> AppResult<()> {
        let id = profile.id.clone();
        self.open_local_as(&id, profile, PoolShare::Whole).await
    }

    /// Open this process's own pool on `database_view` for [`Self::sql_view`]:
    /// the connection's profile with its database replaced, registered as
    /// `<connection_id>::db::<name>`, the way the app's `open_database_view`
    /// does it.
    ///
    /// It reserves only the floor of the server's budget. The parent left one
    /// view's worth of the budget behind ([`parent_request`]) when the budget
    /// can spare it, and an idle view on the same server is closed to make
    /// room before this one is refused ([`reserve_view`]). Under this
    /// connector's default budget of 2 nothing can be spared, so the first
    /// view is refused with a message that quotes the budget that would fit
    /// ([`view_exhausted_message`]).
    async fn open_local_view(
        &self,
        view_id: &str,
        profile: crate::state::ConnectionProfile,
    ) -> AppResult<()> {
        self.open_local_as(view_id, profile, PoolShare::Floor).await
    }

    /// The body of [`Self::open_local`] and [`Self::open_local_view`]: dial
    /// `profile` and register the pool under `id`. `profile.id` stays the
    /// connection's own, since it is what the keychain is keyed by.
    async fn open_local_as(
        &self,
        id: &str,
        profile: crate::state::ConnectionProfile,
        share: PoolShare,
    ) -> AppResult<()> {
        let open_lock = self.state.open_lock(id);
        let _opening = open_lock.lock().await;
        // As the app does: the person's own database user, when one is in force.
        let profile = crate::credentials::effective_profile(&self.state.policy, &profile);
        let target = profile.dial_target();
        if self
            .state
            .connections
            .read()
            .redialed(id, &target)
            .is_some()
        {
            // Every pool this process holds is its own (no window shows it),
            // so an edited connection is simply closed and dialled again.
            self.close_local(id).await;
            eprintln!(
                "[huginndb-mcp] connection {id} was edited in HuginnDB; reopening it with the \
                 new settings"
            );
        } else if self.state.connections.read().contains(id) {
            return Ok(());
        }

        let password = crate::commands::connection::resolve_password(&profile)?;
        let ssh_secret = crate::commands::connection::resolve_ssh_secret(&profile)?;
        let known_hosts = self.state.known_hosts.clone();
        // Two limits apply and the stricter wins. `--max-connections` is what
        // *this process* is willing to take; the profile's own
        // `max_connections` is the whole budget the user says that **server**
        // can give. The reservation then shares that budget across every pool
        // this process holds against the same host — the same endpoint
        // accounting the desktop app does, in this process's own registry,
        // since the two cannot see each other's pools.
        let limit = BudgetLimit::of(&profile, self.config.max_connections);
        let budget = limit.budget();
        let grant = match crate::db::endpoint::EndpointKey::for_profile(&profile) {
            Some(key) => Some(match share {
                // As the app's `top_level_request`: leave one view's worth of
                // the budget behind, so naming a database is not refused by
                // the very connection it rides on. Under a budget too small
                // for both (the default of 2) the parent still takes it all,
                // and the view's message says what budget would fit.
                PoolShare::Whole => self
                    .state
                    .endpoints
                    .reserve(&key, parent_request(budget), budget, 1)
                    .map_err(|e| {
                        let parents = self.state.connections.read().top_level_on_endpoint(&key);
                        crate::error::AppError::TooManyConnections(parent_exhausted_message(
                            &e,
                            limit,
                            parents + 1,
                        ))
                    })?,
                PoolShare::Floor => reserve_view(&self.state, &key, budget).await.map_err(|e| {
                    let parents = self.state.connections.read().top_level_on_endpoint(&key);
                    crate::error::AppError::TooManyConnections(view_exhausted_message(
                        &e,
                        &profile,
                        limit,
                        parents.max(1),
                    ))
                })?,
            }),
            None => None,
        };
        let limits = match &grant {
            Some(g) => crate::db::pool::PoolLimits::granted(g.amount()),
            None => crate::db::pool::PoolLimits::default(),
        };
        // A view rides its connection's tunnel when that one has one up, as the
        // app's views do: no second SSH handshake per database.
        let parent_route = if id != profile.id {
            self.state.connections.read().route(&profile.id)
        } else {
            None
        };
        let route = match parent_route {
            Some(parent_route) => crate::net::route::RouteSource::Share(parent_route),
            None => crate::net::route::RouteSource::Open {
                ssh_secret,
                known_hosts,
                // The connector on its own never brings a VPN up: with the app
                // open, the bridge runs this in the app instead (ADR #149).
                vpn: None,
            },
        };
        let (pool, route) = crate::db::pool::open_pool(&profile, &password, route, limits).await?;
        self.state.connections.write().insert(
            id.to_string(),
            ActivePool {
                route,
                _endpoint: grant,
                dialed: Some(target),
                ..ActivePool::bare(pool)
            },
        );
        Ok(())
    }

    /// Close this process's pool for `id` and the `::db::` views riding on it,
    /// the way the idle reaper does: views first, while the parent's tunnel is
    /// still up, then the parent.
    async fn close_local(&self, id: &str) {
        let removed = self.state.connections.write().remove(id);
        crate::pool_reaper::close_children(&self.state, id).await;
        if let Some(active) = removed {
            crate::db::pool::close_pool(
                &active.pool,
                crate::db::pool::PoolOwnership::for_id(id),
                crate::db::pool::CLOSE_TIMEOUT,
            )
            .await;
        }
    }

    /// Resolve which connection id a call should actually address, given the
    /// database it names — the tool's `database`, or on MongoDB its `schema`.
    ///
    /// The desktop app reaches a database other than the connection's own by
    /// opening a per-database view when the user expands it in the explorer
    /// ([`crate::commands::connection::open_database_view`]), registered as
    /// `<connection_id>::db::<name>`. The MCP has no such gesture, so the
    /// argument is the caller's only way to say which database it means, and
    /// [`target_of`] decides, per driver, what that comes to.
    ///
    /// This used to apply to MongoDB only, and on every SQL driver a named
    /// database was dropped: the call ran on the connection's own database and
    /// answered as if it were the one asked for. On a server whose databases
    /// share one schema — an application installed once per customer — every
    /// table name matched, the rows looked right, and nothing said they came
    /// from somewhere else. Now a SQL database is reached through the same
    /// view the explorer opens, or the call is refused; never silently
    /// redirected.
    ///
    /// Reads the driver from `self.state.profiles`, which
    /// [`Self::ensure_connected`] has just refreshed from disk — every caller
    /// runs it first, and reading the in-memory copy keeps this testable
    /// without the developer's own `profiles.json` (convention #52).
    async fn resolve_target(
        &self,
        connection_id: &str,
        schema: Option<&str>,
        database: Option<&str>,
    ) -> Result<String, ErrorData> {
        let profile = self
            .state
            .profiles
            .read()
            .iter()
            .find(|p| p.id == connection_id)
            .cloned()
            .ok_or_else(|| {
                to_err(crate::error::AppError::NotFound(format!(
                    "profile {connection_id}"
                )))
            })?;
        let target = target_of(profile.driver, &profile.database, schema, database)
            .map_err(|why| ErrorData::invalid_params(why, None))?;
        match target {
            Target::Connection => Ok(connection_id.to_string()),
            Target::MongoDatabase(db) => self.mongo_view(connection_id, db).await,
            Target::SqlDatabase(db) => self.sql_view(&profile, db).await,
        }
    }

    /// The per-database id for a MongoDB connection, from whoever owns the
    /// pool: a view on Mongo only re-tags the parent's client, so there is
    /// nothing to open.
    async fn mongo_view(&self, connection_id: &str, database: &str) -> Result<String, ErrorData> {
        self.call(
            BridgeRequest::ResolveMongoTarget {
                connection_id: connection_id.to_string(),
                database: database.to_string(),
            },
            false,
        )
        .await
        .map_err(to_err)?
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| {
            to_err(crate::error::AppError::InvalidInput(
                "resolve_mongo_target returned a non-string id".into(),
            ))
        })
    }

    /// The per-database view id for a SQL connection, opened here when this
    /// process owns its pools.
    ///
    /// The policy is asked first, on either path: the endpoint check that
    /// opened the connection ignores the database, and a view on a database
    /// the AI's role hides must not be dialled at all. With the bridge up the
    /// app owns the pools and opens the view itself when the request arrives
    /// (`bridge::server::dispatch` → `ensure_database_view`), asking the same
    /// question on its side; this process holds no pool then, which is how
    /// the two paths are told apart without another round trip.
    async fn sql_view(
        &self,
        parent: &crate::state::ConnectionProfile,
        database: &str,
    ) -> Result<String, ErrorData> {
        let view_id = crate::state::database_view_id(&parent.id, database);
        crate::policy::require(
            &self.state,
            &view_id,
            &crate::policy::Need::Database(database.to_string()),
            crate::policy::Subject::Ai,
        )
        .map_err(to_err)?;
        if self.state.connections.read().contains(&parent.id) {
            let mut child = parent.clone();
            child.database = database.to_string();
            self.open_local_view(&view_id, child)
                .await
                .map_err(to_err)?;
        }
        Ok(view_id)
    }

    /// The whole body of a read-only tool: reopen the pool if it was reaped,
    /// resolve which connection id actually holds the data, run one bridge
    /// request, serialise the answer.
    ///
    /// Eight tools spelled this out, and the middle step is the reason it is
    /// worth sharing: a named database (`database`, or `schema` on MongoDB)
    /// has to be folded into a per-database id before the request is built,
    /// and a tool that forgets to do so does not fail — it answers for the
    /// wrong database, or for none. `build` receives that resolved id so
    /// there is no way to construct the request without it.
    ///
    /// Read-only by construction: `call(.., false)` skips the audit log, which
    /// is correct here and would be a hole anywhere else. The write tools keep
    /// their own bodies — their policy check has to sit between the connect
    /// and the call, and is deliberately duplicated across the two layers.
    async fn read_tool<F>(
        &self,
        connection_id: &str,
        schema: Option<&str>,
        database: Option<&str>,
        build: F,
    ) -> Result<CallToolResult, ErrorData>
    where
        F: FnOnce(String) -> BridgeRequest,
    {
        self.ensure_connected(connection_id).await.map_err(to_err)?;
        let target = self.resolve_target(connection_id, schema, database).await?;
        let out = self.call(build(target), false).await.map_err(to_err)?;
        ok_json(&out)
    }

    /// Every profile on this machine, read **fresh from `profiles.json`** with
    /// the startup snapshot as a fallback — see [`Self::write_policy`] for why
    /// the disk is the authority while this process is running.
    fn all_profiles(&self) -> Vec<crate::state::ConnectionProfile> {
        crate::store::load_profiles().unwrap_or_else(|_| self.state.profiles.read().clone())
    }

    /// Whether this server may reach `profile` at all.
    ///
    /// The exposure gate, and the one place that knows the two sources rank:
    /// a `--connections` list the user typed wins outright, and otherwise the
    /// answer is the profile's own `mcp_exposed`, ticked in Settings → MCP.
    fn is_exposed(&self, profile: &crate::state::ConnectionProfile) -> bool {
        self.config.exposes(profile)
    }

    /// Resolve a client-supplied connection reference — a profile **id or
    /// name** — to the canonical id every layer below this one speaks.
    ///
    /// Thin wrapper: the rules live in the free [`resolve_connection`] so they
    /// can be tested without an [`AppState`] and without reading the real
    /// `profiles.json` (convention #52 — a test that reaches this function's own
    /// disk read is a test whose answer depends on the developer's saved
    /// connections).
    fn canonical_connection(&self, reference: &str) -> Result<String, ErrorData> {
        resolve_connection(&self.config, reference, &self.all_profiles())
    }

    /// The body behind `run_query` and `run_write`.
    ///
    /// One statement executor, two tools, and the split is the whole point:
    /// a client's permission rules key on the **tool name**, so while reads and
    /// writes shared one name there was no way to say "let the SELECTs run,
    /// ask me about the rest". The tool's annotation had the same problem from
    /// the other side — a single name spanning both tiers can only be
    /// annotated as the more dangerous of the two, which put write-shaped
    /// friction in front of the tool that serves nearly every read.
    ///
    /// Splitting by tier makes both annotations honest **constants**:
    /// `run_query` is `readOnlyHint`, `run_write` is `destructiveHint`, and
    /// neither can go stale the way a policy-derived hint would (that trap is
    /// documented in the `Unreleased` CHANGELOG entry and ADR #59).
    ///
    /// Enforcement runs in **both** directions. Refusing writes on `run_query`
    /// is the obvious half; refusing *reads* on `run_write` is what stops a
    /// model routing everything through the write tool and quietly undoing the
    /// split — the caller is told which tool to use instead, since being
    /// pointed at the cheaper tool is a better answer than silently obliging.
    ///
    /// Neither refusal replaces the policy gate: `require_verbs` below still
    /// re-reads `mcp_write` from disk on every call, and it is what actually
    /// decides whether a write is allowed to happen.
    async fn run_statement(
        &self,
        mut a: args::Query,
        kind: StatementKind,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, None, a.database.as_deref())
            .await?;

        // Classify the statement into its required tier. `classify_statement`
        // picks the grammar from the statement *text*, which is deliberate:
        // this used to derive "is this Mongo?" from `self.state.connections`,
        // and that map is empty whenever the app is serving the shared pool —
        // so every bridged Mongo statement was classified by the SQL keyword
        // heuristic instead. See `crate::db::classify` for the two bugs that
        // caused.
        let verbs = crate::db::classify::verbs_of(&a.sql);
        let class = verbs.class();

        // A `db.…` statement the grammar cannot read is tiered as doing
        // everything, which is right for authorising it and wrong for the
        // refusal: "this one writes" sent callers looking for a write in a
        // `find`. Say why it cannot be read instead, on either tool.
        if let Some(reason) = unreadable_mongo(&a.sql) {
            return Err(ErrorData::invalid_params(reason, None));
        }

        match (kind, class) {
            (StatementKind::Read, StmtClass::Read) => {}
            // Checked before the generic refusal because it is the one
            // statement here that is *not* a write: `.explain()` is outside
            // the mongosh grammar, so it lands in the strictest tier, and
            // the generic text would send the caller to `run_write` for what
            // is a read.
            (StatementKind::Read, _) if is_mongo_explain(&a.sql) => {
                return Err(ErrorData::invalid_params(
                    MONGO_EXPLAIN_HINT.to_string(),
                    None,
                ));
            }
            (StatementKind::Read, _) => {
                return Err(ErrorData::invalid_params(
                    "run_query only runs read-only statements. This one writes — call \
                     `run_write` instead (it needs the connection's MCP write policy to \
                     allow it)."
                        .to_string(),
                    None,
                ));
            }
            (StatementKind::Write, StmtClass::Read) => {
                return Err(ErrorData::invalid_params(
                    "run_write only runs statements that change the database. This one is \
                     read-only — call `run_query` instead, which needs no write permission."
                        .to_string(),
                    None,
                ));
            }
            (StatementKind::Write, _) => {}
        }

        // Refuse a whole-relation UPDATE/DELETE outright, regardless of tier —
        // a classic AI footgun. Both grammars are covered: the caller can opt in
        // with `WHERE 1=1`, or `{_id: {$exists: true}}` on MongoDB.
        if crate::db::classify::is_unfiltered_write(&a.sql) {
            return Err(ErrorData::invalid_params(
                "run_write refused a whole-relation UPDATE/DELETE with no predicate. \
                 Add one — `WHERE 1=1` on SQL, or `{_id: {$exists: true}}` on MongoDB, \
                 if you really mean every row."
                    .to_string(),
                None,
            ));
        }

        // Policy is a property of the *profile* (`ConnectionProfile::mcp_write`),
        // not of the resolved pool: for Mongo, `target` may be the synthetic
        // per-database id `<connection_id>::db::<name>` (see
        // `resolve_mongo_target`), which is never a key in `profiles.json` — a
        // `write_policy` lookup against it would always miss and silently fall
        // back to `ReadOnly`, regardless of the connection's real setting.
        self.require_verbs(&a.connection_id, verbs)?;

        let cap = self.row_cap(&a.connection_id);
        if class == StmtClass::Read {
            let budget = ReadBudget::start(self.config.read_timeout_secs);
            let read = self
                .send_read(&target, &a.connection_id, &a.sql, budget)
                .await
                .map_err(to_err)?;
            return ok_json(&read.map(|r| Capped::cut(r, cap.rows as usize, cap)));
        }

        // Writes append to mcp-audit.log; reads are not audited.
        let value = self
            .call(
                BridgeRequest::RunStatement {
                    connection_id: target,
                    policy_id: a.connection_id.clone(),
                    sql: a.sql.clone(),
                    timeout_secs: None,
                    query_id: None,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        let result: crate::commands::query::QueryResult =
            serde_json::from_value(value).map_err(|e| to_err(crate::error::AppError::from(e)))?;
        ok_json(&Capped::cut(result, cap.rows as usize, cap))
    }

    /// Send one read the tier checks have passed, named and bounded by what
    /// is left of `budget` (ADR #140).
    ///
    /// The id is minted here, before the request leaves, so it is known even
    /// when no reply ever comes back. The app holds the time asked for under
    /// the connection's own MCP timeout and stops the read on the server when
    /// it runs out (ADR #134).
    ///
    /// The time is read off the budget only once it is this read's turn on
    /// the bridge ([`Self::call_on_turn`]): past its in-flight limit a model's
    /// parallel calls wait there, and a read must not ask for time it spent
    /// waiting. One whose budget ran out in the wait is never sent, and says
    /// so. The app then makes it wait for a slot of its connection's gate,
    /// inside the same time (ADR #141).
    async fn send_read(
        &self,
        target: &str,
        policy_id: &str,
        sql: &str,
        budget: ReadBudget,
    ) -> AppResult<Identified<crate::commands::query::QueryResult>> {
        let query_id = crate::commands::query::mint_read_id();
        let entered = std::time::Instant::now();
        let queued = std::sync::atomic::AtomicU64::new(0);
        let build = || {
            queued.store(
                entered.elapsed().as_millis() as u64,
                std::sync::atomic::Ordering::Relaxed,
            );
            let Some(secs) = budget.remaining_secs() else {
                return Err(crate::error::AppError::ReadTimedOut(Box::new(
                    crate::error::ReadTimeout {
                        query_id: query_id.clone(),
                        connection_id: target.to_string(),
                        sql_head: crate::error::ReadTimeout::head_of(sql),
                        elapsed_ms: queued.load(std::sync::atomic::Ordering::Relaxed),
                        limit_secs: budget.secs,
                        state: crate::error::ReadStopState::NotStarted,
                        verdict: format!(
                            "It waited {} s for a free slot behind this MCP server's other \
                             calls to the HuginnDB app, and was never sent. Send heavy reads \
                             one by one rather than as parallel calls.",
                            queued.load(std::sync::atomic::Ordering::Relaxed) / 1000
                        ),
                    },
                )));
            };
            Ok(BridgeRequest::RunStatement {
                connection_id: target.to_string(),
                policy_id: policy_id.to_string(),
                sql: sql.to_string(),
                timeout_secs: Some(secs),
                query_id: Some(query_id.clone()),
            })
        };
        let value = self.call_on_turn(build).await?;
        // Two waits, one number: for a slot on this side's bridge, and for
        // one of the connection's read slots in the app (ADR #141).
        let in_app = value.get("queued_ms").and_then(|v| v.as_u64()).unwrap_or(0);
        Ok(Identified {
            query_id: query_id.clone(),
            queued_ms: queued.load(std::sync::atomic::Ordering::Relaxed) + in_app,
            inner: serde_json::from_value(value)?,
        })
    }

    /// [`Self::call`] for a read built only once it is its turn on the bridge
    /// (`BridgeClient::call_on_turn`, ADR #140). `build` may decline, and then
    /// nothing is sent anywhere. Reads are not audited.
    async fn call_on_turn(
        &self,
        build: impl Fn() -> AppResult<BridgeRequest>,
    ) -> AppResult<serde_json::Value> {
        use crate::bridge::client::BridgeError;
        if let Some(bridge) = self.bridge.get().await {
            match bridge.call_on_turn(&build).await? {
                Ok(value) => return Ok(value),
                Err(BridgeError::Remote { message, detail }) => {
                    return Err(crate::error::AppError::Bridged { message, detail });
                }
                Err(BridgeError::Unreachable(why)) => note_bridge_gone(&why),
            }
        }
        if crate::vault::is_locked() {
            return Err(crate::error::AppError::Locked);
        }
        crate::bridge::exec::execute(&self.state, &NoopSink, &build()?).await
    }

    /// The timeout for a `run_script` / `run_writes` on `connection_id`: the
    /// call's `timeout_seconds` under the connection's ceiling, read fresh
    /// from `profiles.json` like [`Self::row_cap`]. The rules live in
    /// [`crate::state::mcp_timeout`]; the app applies them again on its side.
    fn call_timeout(&self, connection_id: &str, requested: Option<i64>) -> McpTimeout {
        let profile = self
            .all_profiles()
            .into_iter()
            .find(|p| p.id == connection_id);
        crate::state::mcp_timeout(profile.as_ref(), requested.map(clamp_secs))
    }

    /// The row cap in force for `connection_id`, read **fresh** — the profile
    /// from `profiles.json` and the preference from `prefs.json` — so a limit
    /// changed in Settings → MCP applies to the next call without restarting
    /// the client, the same contract [`Self::write_policy`] keeps. The rules
    /// live in [`crate::state::mcp_max_rows`].
    fn row_cap(&self, connection_id: &str) -> McpRowCap {
        let profile = self
            .all_profiles()
            .into_iter()
            .find(|p| p.id == connection_id);
        crate::state::mcp_max_rows(
            profile.as_ref(),
            crate::prefs::load_preferences().connections.mcp_max_rows,
            self.config.max_rows,
            crate::policy::mcp_max_rows(&self.state),
        )
    }

    /// The write policy in force for `connection_id`, read **fresh from
    /// `profiles.json`** so a change made in the desktop app (Settings → MCP)
    /// takes effect without restarting the MCP client. Falls back to the
    /// in-memory profile loaded at startup if the disk re-read fails, and to
    /// [`McpWritePolicy::ReadOnly`] if the profile is unknown. The global
    /// `--read-only` kill-switch overrides everything.
    fn write_policy(&self, connection_id: &str) -> McpWritePolicy {
        if self.config.read_only {
            return McpWritePolicy::ReadOnly;
        }
        crate::store::load_profiles()
            .ok()
            .and_then(|ps| ps.into_iter().find(|p| p.id == connection_id))
            .map(|p| p.mcp_write)
            .or_else(|| {
                self.state
                    .profiles
                    .read()
                    .iter()
                    .find(|p| p.id == connection_id)
                    .map(|p| p.mcp_write)
            })
            .unwrap_or_default()
    }

    /// Enforce that `connection_id`'s policy admits a statement of tier
    /// `class`, returning an MCP error naming the current level otherwise.
    fn require_verbs(&self, connection_id: &str, needed: Verbs) -> Result<(), ErrorData> {
        let policy = self.write_policy(connection_id);
        if policy.allows(needed) {
            return Ok(());
        }
        // Worded in tiers, because that is what the setting this names offers:
        // the per-connection policy grants the row writes together.
        let needed = match needed.class() {
            StmtClass::Read => "read-only",
            StmtClass::DataWrite => "data",
            StmtClass::Ddl => "full",
        };
        Err(ErrorData::invalid_params(
            format!(
                "connection {connection_id:?} has MCP write policy {:?}, which does not permit                  this operation (needs at least {needed:?}). Raise the connection's level in                  HuginnDB → Settings → MCP.",
                policy.label()
            ),
            None,
        ))
    }

    #[tool(
        title = "List exposed connections",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "List the databases this server is allowed to reach \
                      (name, profile id, driver, host, database, whether a \
                      pool is currently open, the MCP write policy in \
                      force: read-only / data / full, and max_rows: the \
                      most rows one call returns). When your organization's \
                      policy narrows that, `policy_limits` says how — `can`: \
                      the operations left; `free_queries`: \"none\" (table \
                      tools only) or \"mongo_reads\"; `monitor: false`: the \
                      Pulse, session and user tools are refused — so do not \
                      try what it rules out. Every other tool \
                      accepts either the name or the id; prefer the name. \
                      An empty list means the user has not exposed any \
                      connection yet — they do that in HuginnDB under \
                      Settings → MCP."
    )]
    async fn list_connections(&self) -> Result<CallToolResult, ErrorData> {
        // With the app lock on, even the names stay behind it unless the app
        // is serving the bridge — which it does only while unlocked.
        if crate::vault::is_locked() && crate::bridge::read_discovery().is_none() {
            return Err(to_err(crate::error::AppError::Locked));
        }
        #[derive(serde::Serialize)]
        struct Conn {
            id: String,
            name: String,
            driver: String,
            host: String,
            database: String,
            active: bool,
            /// Effective write policy (`read-only` / `data` / `full`), read
            /// fresh so it reflects the current Settings → MCP choice and the
            /// global `--read-only` kill-switch.
            write_policy: &'static str,
            /// Most rows one call returns from this connection, resolved the
            /// way every read tool resolves it — so a model can size a query
            /// (or page) before it runs one rather than after it is cut.
            max_rows: u32,
            /// What the managed policy narrows beyond `write_policy`, so a
            /// model does not spend a call on what it will be refused.
            /// Absent when it narrows nothing (see `permissions`).
            #[serde(skip_serializing_if = "Option::is_none")]
            policy_limits: Option<permissions::ConnectionLimits>,
        }
        let active: HashSet<String> = self.state.connections.read().ids().into_iter().collect();
        // Collect the allowed ids first, then resolve each policy through
        // `write_policy` (which re-reads profiles.json) without holding the
        // `profiles` read-lock across the call.
        let ids: Vec<crate::state::ConnectionProfile> = self
            .all_profiles()
            .into_iter()
            .filter(|p| self.is_exposed(p))
            // Nor one the organization's policy puts out of the AI's reach:
            // listing it would only invite a call that is then refused.
            .filter(|p| crate::policy::reachable_by_ai(&self.state, p))
            .collect();
        let conns: Vec<Conn> = ids
            .into_iter()
            .map(|p| (self.write_policy(&p.id), p))
            .map(|(write, p)| Conn {
                policy_limits: permissions::connection_limits(
                    crate::policy::ai_access(&self.state, &p),
                    write,
                ),
                write_policy: write.label(),
                max_rows: self.row_cap(&p.id).rows,
                id: p.id.clone(),
                name: p.name.clone(),
                // The profile's own wire name, not a `Debug` repr: the latter
                // reported `"mongo"` where `profiles.json` (and every other
                // surface) says `"mongodb"`, and would have said `"mssql"` for
                // SQL Server's `"sqlserver"`.
                driver: p.driver.wire_name().to_string(),
                host: p.host.clone(),
                database: p.database.clone(),
                active: active.contains(&p.id),
            })
            .collect();
        ok_json(&conns)
    }

    #[tool(
        title = "List databases",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "List databases/schemas/catalogs on a connection."
    )]
    async fn list_databases(
        &self,
        Parameters(mut a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(&a.connection_id, None, None, |connection_id| {
            BridgeRequest::ListDatabases { connection_id }
        })
        .await
    }

    #[tool(
        title = "List tables and views",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "List tables and views on a connection, with \
                      approximate row counts and sizes where available. \
                      For MongoDB, pass `schema` (the database name) when \
                      the connection has no database bound — otherwise \
                      this returns an empty list."
    )]
    async fn list_tables(
        &self,
        Parameters(mut a): Parameters<args::Tables>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(
            &a.connection_id,
            a.schema.as_deref(),
            a.database.as_deref(),
            |connection_id| BridgeRequest::ListTables { connection_id },
        )
        .await
    }

    #[tool(
        title = "Describe a table",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Describe a relation's full structure: columns, types, \
                      nullability, primary key, foreign keys, and indexes. \
                      Works on a view too, and when the relation IS a view \
                      the reply carries an extra `view` object with what the \
                      view actually is: `query` (the bare SELECT body) on \
                      SQL drivers, or `viewOn` plus `pipeline` on MongoDB, \
                      where a view is a stored aggregation pipeline. Absent \
                      `view` key means the relation is a plain table. On a \
                      MongoDB view, `columns` is inferred by reading a page of \
                      what the view returns and comes back empty when that \
                      does not finish quickly, and `indexes` is always empty \
                      (a view has none of its own) — `view` is the reliable \
                      half there. When your organization's policy narrows \
                      what you may do on this relation, `policy_limits` says \
                      so: `can` (the operations left) and `writable_columns` \
                      (the columns `insert_row` may set and `update_cell` may \
                      change, when not all)."
    )]
    async fn describe_table(
        &self,
        Parameters(mut a): Parameters<args::Table>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Table {
            connection_id,
            schema,
            table,
            database,
        } = a;
        self.ensure_connected(&connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&connection_id, schema.as_deref(), database.as_deref())
            .await?;
        let mut out = self
            .call(
                BridgeRequest::GetTableStructure {
                    connection_id: target.clone(),
                    schema: schema.clone(),
                    table: table.clone(),
                },
                false,
            )
            .await
            .map_err(to_err)?;
        // What the policy lets the AI write here, decided against the same
        // id, schema and name the structure request was just allowed on.
        let columns = permissions::column_names(&out);
        let limits = permissions::relation_limits(
            crate::policy::ai_relation_access(
                &self.state,
                &target,
                schema.as_deref(),
                &table,
                &columns,
            ),
            self.write_policy(&connection_id),
        );
        permissions::attach(&mut out, limits);
        ok_json(&out)
    }

    #[tool(
        title = "List indexes",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "List indexes on a table, with the columns each covers."
    )]
    async fn list_indexes(
        &self,
        Parameters(mut a): Parameters<args::Table>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Table {
            connection_id,
            schema,
            table,
            database,
        } = a;
        self.read_tool(
            &connection_id,
            schema.as_deref(),
            database.as_deref(),
            |connection_id| BridgeRequest::ListIndexes {
                connection_id,
                schema: schema.clone(),
                table,
            },
        )
        .await
    }

    #[tool(
        title = "Run a read-only statement",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Run a single READ-ONLY statement and return its rows: \
                      SELECT / WITH / SHOW / EXPLAIN / PRAGMA for SQL, or \
                      find/aggregate/countDocuments/distinct for MongoDB. \
                      Anything that writes is refused here whatever the \
                      connection's policy says — use `run_write` for those. \
                      Rows are capped by the server's --max-rows. The reply \
                      carries the read's `query_id`. A read gets this \
                      server's read time (--read-timeout-secs, 180 s by \
                      default) under the connection's MCP timeout; past it, \
                      it is stopped on the server and the error's data says \
                      how it ended: `state` is not_started, cancelled, \
                      still_running or unknown. Never re-run one whose state \
                      is still_running or unknown — it is still loading the \
                      server: see it with `running_queries` and stop it with \
                      `cancel_query`. A read that times out has a bad plan: check it \
                      with EXPLAIN or `pulse_explain` and make it cheaper \
                      first. Send heavy reads one at a time, not as parallel \
                      calls against the same connection."
    )]
    async fn run_query(
        &self,
        Parameters(a): Parameters<args::Query>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        until_cancelled(&context, self.run_statement(a, StatementKind::Read)).await
    }

    #[tool(
        title = "Run a writing statement",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        ),
        description = "Run a single statement that CHANGES the database, and \
                      return whatever it reports. Row-level DML \
                      (INSERT/UPDATE/DELETE) needs the connection's MCP write \
                      policy to be at least 'data'; schema changes \
                      (CREATE/DROP/ALTER/…) need 'full'. Whole-relation \
                      UPDATE/DELETE with no predicate are refused. A read is \
                      refused here too — use `run_query`, which does not need \
                      write permission. For several statements that must \
                      share a session (temporary tables, a migration), use \
                      `run_script`. Every call is recorded in the app's \
                      MCP audit log."
    )]
    async fn run_write(
        &self,
        Parameters(a): Parameters<args::Query>,
    ) -> Result<CallToolResult, ErrorData> {
        self.run_statement(a, StatementKind::Write).await
    }

    /// Run each of `queries` as `run_query` would, against `target` under
    /// `policy_id`'s policy — the body `run_queries` and `run_writes`' `verify`
    /// list share.
    ///
    /// One after another, not concurrently: concurrent reads would each take a
    /// connection, and on a tunnelled server a burst of new sessions is the
    /// thing ADRs #104 and #105 exist to avoid. The saving these tools are for
    /// is model turns, not milliseconds. The rows share one `cap` budget
    /// across the list, so ten queries cannot put ten times the cap in the
    /// model's context.
    ///
    /// They share one time budget too (ADR #140): each read asks for what the
    /// ones before it left, and once it is spent the rest are not sent at all.
    /// Each used to get the whole limit, so four slow reads could keep the
    /// MCP client waiting four times longer than it ever would.
    async fn read_many(
        &self,
        target: &str,
        policy_id: &str,
        queries: &[String],
        cap: McpRowCap,
        budget: ReadBudget,
    ) -> Vec<ReadOutcome> {
        let mut left = cap.rows as usize;
        let mut out = Vec::with_capacity(queries.len());
        for sql in queries {
            if budget.remaining_secs().is_none() {
                out.push(ReadOutcome::Skipped {
                    skipped: format!(
                        "not run: this call's {} s for its reads was spent by the ones before \
                         it. Run it on its own, after checking why those were slow.",
                        budget.secs
                    ),
                });
                continue;
            }
            out.push(match self.read_one(target, policy_id, sql, budget).await {
                Ok(read) => {
                    let read = read.map(|r| Capped::cut(r, left, cap));
                    left -= read.inner.result.rows.len();
                    ReadOutcome::Rows(read)
                }
                Err(e) => ReadOutcome::Failed {
                    timeout: e.detail(),
                    error: e.to_string(),
                },
            });
        }
        out
    }

    /// One read of [`Self::read_many`]: the same tier check and the same
    /// `RunStatement` `run_query` sends, so it runs in the read-only
    /// transaction every AI read gets (ADR #93).
    async fn read_one(
        &self,
        target: &str,
        policy_id: &str,
        sql: &str,
        budget: ReadBudget,
    ) -> AppResult<Identified<crate::commands::query::QueryResult>> {
        use crate::error::AppError;
        let verbs = crate::db::classify::verbs_of(sql);
        if verbs.class() != StmtClass::Read && is_mongo_explain(sql) {
            return Err(AppError::InvalidInput(MONGO_EXPLAIN_HINT.to_string()));
        }
        if let Some(reason) = unreadable_mongo(sql) {
            return Err(AppError::InvalidInput(reason));
        }
        if verbs.class() != StmtClass::Read {
            return Err(AppError::InvalidInput(
                "this statement writes; only reads run here — writes go in `run_writes`".into(),
            ));
        }
        self.require_verbs(policy_id, verbs)
            .map_err(|e| AppError::InvalidInput(e.message.to_string()))?;
        self.send_read(target, policy_id, sql, budget).await
    }

    #[tool(
        title = "Run several read-only statements",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Run several READ-ONLY statements in one call — prefer \
                      this to consecutive `run_query` calls. Each runs as \
                      `run_query` would; one that fails is reported in its \
                      slot (`{\"error\": …}`, with `timeout` when it ran \
                      out of time) without stopping the rest. Returns one \
                      result per statement, in order, each with its \
                      `query_id`. Rows share one budget: the connection's \
                      MCP row limit. Time is shared too: the whole call \
                      gets one read time, as in `run_query`, and statements \
                      left when it is spent come back as `{\"skipped\": …}` \
                      without running. Put cheap reads here; run a heavy one \
                      on its own."
    )]
    async fn run_queries(
        &self,
        Parameters(a): Parameters<args::Queries>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        until_cancelled(&context, self.run_queries_inner(a)).await
    }

    /// [`Self::run_queries`], without the cancellation.
    async fn run_queries_inner(&self, mut a: args::Queries) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        if a.queries.is_empty() || a.queries.len() > MAX_BATCH_READS {
            return Err(ErrorData::invalid_params(
                format!(
                    "run_queries takes 1 to {MAX_BATCH_READS} queries ({} given)",
                    a.queries.len()
                ),
                None,
            ));
        }
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, None, a.database.as_deref())
            .await?;
        let cap = self.row_cap(&a.connection_id);
        let budget = ReadBudget::start(self.config.read_timeout_secs);
        ok_json(
            &self
                .read_many(&target, &a.connection_id, &a.queries, cap, budget)
                .await,
        )
    }

    #[tool(
        title = "List the AI's reads in flight",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "The AI reads in flight on a connection — from any MCP \
                      client and the HuginnDB AI panel — oldest first: each \
                      with its `query_id`, `state` (`queued`: waiting for one \
                      of the connection's read slots; `running`: on the \
                      server), `elapsed_ms` and the start of its SQL. Use it \
                      before sending another heavy read, and to find a read \
                      to stop with `cancel_query` after a call of yours timed \
                      out with state still_running or unknown. Lists only AI \
                      reads, never other sessions on the server."
    )]
    async fn running_queries(
        &self,
        Parameters(a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        let connection_id = self.canonical_connection(&a.connection_id)?;
        let out = self
            .call(BridgeRequest::ListReads { connection_id }, false)
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Stop one of the AI's reads",
        annotations(
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        ),
        description = "Stop an AI read in flight by its `query_id`: its \
                      session is closed and the server told to stop the \
                      statement, and its own call ends with an error saying \
                      it was stopped. Reaches only AI reads on this \
                      connection — never a person's query, never another \
                      session on the server — so it works on read-only \
                      connections too. Returns `result`: `stopped`, or \
                      `not_found` when the read already ended (or never \
                      existed). Stop a read you no longer need instead of \
                      sending more work on top of it."
    )]
    async fn cancel_query(
        &self,
        Parameters(a): Parameters<args::CancelQuery>,
    ) -> Result<CallToolResult, ErrorData> {
        let connection_id = self.canonical_connection(&a.connection_id)?;
        let out = self
            .call(
                BridgeRequest::CancelRead {
                    connection_id,
                    query_id: a.query_id,
                },
                false,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Run several writes as one transaction",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        ),
        description = "Apply several row writes (INSERT/UPDATE/DELETE) in ONE \
                      transaction: all land or none do. Prefer this to \
                      consecutive `run_write` calls. A write's `expect_rows` \
                      rolls everything back if it touches a different number \
                      of rows. `verify` reads run after the commit and come \
                      back in the same reply — no separate re-read needed. \
                      Needs MCP write policy 'data' or above. Schema changes \
                      and BEGIN/COMMIT are refused (use `run_write`). MongoDB \
                      has no transaction here: writes run in order and stop at \
                      the first failure (`atomic: false`). Recorded in the MCP \
                      audit log."
    )]
    async fn run_writes(
        &self,
        Parameters(mut a): Parameters<args::Writes>,
    ) -> Result<CallToolResult, ErrorData> {
        use crate::commands::write_batch::{self, BatchWrite};
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let writes: Vec<BatchWrite> = a
            .writes
            .into_iter()
            .map(|w| BatchWrite {
                sql: w.sql,
                expect_rows: w.expect_rows,
            })
            .collect();
        // Before a pool is opened, so a list that cannot run costs no
        // connection. The executor checks it again on whichever side runs it.
        write_batch::check_writes(&writes)
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        if a.verify.len() > MAX_BATCH_READS {
            return Err(ErrorData::invalid_params(
                format!(
                    "run_writes takes at most {MAX_BATCH_READS} verify queries ({} given)",
                    a.verify.len()
                ),
                None,
            ));
        }
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, None, a.database.as_deref())
            .await?;
        // Against the profile, never the resolved target — see `run_statement`.
        self.require_verbs(&a.connection_id, write_batch::verbs_of_writes(&writes))?;

        let timeout = self.call_timeout(&a.connection_id, a.timeout_seconds);
        let value = self
            .call(
                BridgeRequest::RunWriteBatch {
                    connection_id: target.clone(),
                    policy_id: a.connection_id.clone(),
                    writes,
                    timeout_secs: Some(timeout.secs),
                },
                true,
            )
            .await
            .map_err(to_err)?;
        let batch: write_batch::WriteBatchResult =
            serde_json::from_value(value).map_err(|e| to_err(crate::error::AppError::from(e)))?;

        #[derive(serde::Serialize)]
        struct Reply {
            #[serde(flatten)]
            batch: write_batch::WriteBatchResult,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            verify: Vec<ReadOutcome>,
        }
        let cap = self.row_cap(&a.connection_id);
        // Their own budget, from the commit on: the writes had theirs.
        let budget = ReadBudget::start(self.config.read_timeout_secs);
        let verify = self
            .read_many(&target, &a.connection_id, &a.verify, cap, budget)
            .await;
        ok_json(&Reply { batch, verify })
    }

    #[tool(
        title = "Run a SQL script on one session",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = true
        ),
        description = "Run a whole SQL script — a migration, a .sql file — on \
                      ONE pinned session, in order. Temporary tables \
                      (CREATE TEMPORARY TABLE, #temp) and SET persist to \
                      the end of the script on every engine. Postgres, \
                      MySQL and SQLite run it statement by statement (split \
                      on `;`); MySQL @user variables persist. SQL Server \
                      runs it GO batch by GO batch, as SSMS does: each batch \
                      goes whole, so DECLARE'd variables, IF/WHILE/BEGIN…END \
                      and TRY/CATCH work inside a batch, and variables do NOT \
                      cross a GO. Mix DDL, INSERT … SELECT, multi-row \
                      INSERTs and SELECTs to verify; each SELECT's rows come \
                      back (one --max-rows budget). Pass the script as \
                      `sql`, or a local .sql file as `path` so it never goes \
                      through the conversation. One transaction by default \
                      (all or nothing; BEGIN/COMMIT/ROLLBACK in the script \
                      are refused — pass `transaction: false` to run them as \
                      written); on SQL Server it runs with XACT_ABORT ON, so \
                      a THROW or any error rolls everything back. The \
                      session is closed afterwards, so nothing carries to the \
                      next call. Needs policy 'data'; any DDL anywhere in a \
                      statement or batch (temporary tables, EXEC included) \
                      needs 'full'. Postgres, MySQL, SQLite, SQL Server — not \
                      MongoDB. Recorded in the MCP audit log."
    )]
    async fn run_script(
        &self,
        Parameters(mut a): Parameters<args::Script>,
    ) -> Result<CallToolResult, ErrorData> {
        use crate::commands::script;
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let text = match (a.sql, a.path) {
            (Some(sql), None) => sql,
            (None, Some(path)) => read_script_file(&path).await?,
            _ => {
                return Err(ErrorData::invalid_params(
                    "run_script takes the script as `sql` or as a `path` to a .sql file — \
                     exactly one of them"
                        .to_string(),
                    None,
                ))
            }
        };
        let transaction = a.transaction.unwrap_or(true);
        if text.len() > script::MAX_SCRIPT_BYTES {
            return Err(ErrorData::invalid_params(
                format!(
                    "the script is {} bytes; run_script takes at most {}. Split it.",
                    text.len(),
                    script::MAX_SCRIPT_BYTES
                ),
                None,
            ));
        }
        // Before a pool is opened, as `run_writes` does. The executor checks
        // again on whichever side runs it.
        script::check_script(&script::split_script(&text), transaction)
            .map_err(|e| ErrorData::invalid_params(e.to_string(), None))?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        self.require_verbs(&a.connection_id, script::verbs_of_script(&text))?;

        // One budget for every read in the script, the same per-connection cap
        // the other row tools use.
        let cap = self.row_cap(&a.connection_id);
        let timeout = self.call_timeout(&a.connection_id, a.timeout_seconds);
        let value = self
            .call(
                BridgeRequest::RunScript {
                    connection_id: a.connection_id.clone(),
                    policy_id: a.connection_id.clone(),
                    sql: text,
                    transaction,
                    max_rows: cap.rows as usize,
                    timeout_secs: Some(timeout.secs),
                },
                true,
            )
            .await
            .map_err(to_err)?;
        let result: script::ScriptResult =
            serde_json::from_value(value).map_err(|e| to_err(crate::error::AppError::from(e)))?;
        ok_json(&CappedScript::new(result, cap))
    }

    #[tool(
        title = "Browse table rows",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Browse one page of rows from a table without writing \
                      SQL. Returns columns + rows + total; limit defaults to, \
                      and is clamped to, the connection's MCP row limit — page \
                      past it with offset."
    )]
    async fn browse_table(
        &self,
        Parameters(mut a): Parameters<args::Browse>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let cap = self.row_cap(&a.connection_id);
        let max = i64::from(cap.rows);
        let limit = a.limit.unwrap_or(max).clamp(1, max);
        let offset = a.offset.unwrap_or(0).max(0);
        let policy_id = a.connection_id.clone();
        let (schema, table) = (a.schema, a.table);
        self.ensure_connected(&policy_id).await.map_err(to_err)?;
        let target = self
            .resolve_target(&policy_id, schema.as_deref(), a.database.as_deref())
            .await?;
        let value = self
            .call(
                BridgeRequest::FetchTableData {
                    connection_id: target,
                    policy_id: policy_id.clone(),
                    schema,
                    table,
                    limit,
                    offset,
                    with_count: Some(true),
                },
                false,
            )
            .await
            .map_err(to_err)?;
        let result: crate::commands::query::QueryResult =
            serde_json::from_value(value).map_err(|e| to_err(crate::error::AppError::from(e)))?;
        ok_json(&Capped::page(result, a.limit, offset, cap))
    }

    #[tool(
        title = "Server version",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Return the connected server's engine and version."
    )]
    async fn server_version(
        &self,
        Parameters(mut a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(&a.connection_id, None, None, |connection_id| {
            BridgeRequest::ServerVersion { connection_id }
        })
        .await
    }

    #[tool(
        title = "List users and roles",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "List server-side users/roles (permission context)."
    )]
    async fn list_users(
        &self,
        Parameters(mut a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(&a.connection_id, None, None, |connection_id| {
            BridgeRequest::ListUsers { connection_id }
        })
        .await
    }

    #[tool(
        title = "List privileges",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "List the privileges granted to a user/role."
    )]
    async fn list_privileges(
        &self,
        Parameters(mut a): Parameters<args::Privileges>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Privileges {
            connection_id,
            user,
        } = a;
        self.read_tool(&connection_id, None, None, |connection_id| {
            BridgeRequest::ListPrivileges {
                connection_id,
                user,
            }
        })
        .await
    }

    #[tool(
        title = "Server vital signs",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Read a connection's live vital signs: queries/s, \
                      connection pressure, cache hit rate and related \
                      counters, normalised to an engine-independent \
                      metric catalogue (name kept the same whether the \
                      server is MySQL or MongoDB). MySQL and MongoDB \
                      only; fails with an explicit 'unsupported driver' \
                      on the others."
    )]
    async fn pulse_health(
        &self,
        Parameters(mut a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(&a.connection_id, None, None, |connection_id| {
            BridgeRequest::PulseHealth { connection_id }
        })
        .await
    }

    #[tool(
        title = "Stored metric history",
        annotations(read_only_hint = true, open_world_hint = false),
        description = "Read one metric's stored history from Pulse's \
                      on-disk sampler (pulse.db), oldest first. Empty \
                      unless the connection has Pulse's history sampler \
                      turned on in Settings; pulse_health's reply names \
                      the metrics a given engine reports."
    )]
    async fn pulse_metrics(
        &self,
        Parameters(mut a): Parameters<args::PulseMetrics>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::PulseMetrics {
            connection_id,
            metric,
            since_ms,
        } = a;
        self.read_tool(&connection_id, None, None, |connection_id| {
            BridgeRequest::PulseMetrics {
                connection_id,
                metric,
                since_ms,
            }
        })
        .await
    }

    #[tool(
        title = "Slowest statements",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Statements this server has spent the most time on, \
                      ranked by total time, since the statistics were \
                      last reset (MySQL) or over what the profiler \
                      currently retains (MongoDB). Each row's 'sample' \
                      field, when present, is a runnable example \
                      pulse_explain accepts."
    )]
    async fn pulse_top_queries(
        &self,
        Parameters(mut a): Parameters<args::Tables>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Tables {
            connection_id,
            schema,
            database,
        } = a;
        self.read_tool(
            &connection_id,
            schema.as_deref(),
            database.as_deref(),
            |connection_id| BridgeRequest::PulseTopQueries { connection_id },
        )
        .await
    }

    #[tool(
        title = "Explain a statement",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Explain how the server executes one read-only \
                      statement (MySQL, MongoDB and SQL Server) — the way \
                      to see which index a query uses or why it is slow. \
                      Call it BEFORE a read that may scan a big table or do \
                      per-row work over blobs (DECOMPRESS, CAST): it costs \
                      milliseconds, and the read can cost minutes. Use this \
                      instead of EXPLAIN or MongoDB's .explain() in \
                      run_query: pass the statement itself (on MongoDB \
                      without .explain(), e.g. db.c.aggregate([...])). By \
                      default returns the plan without running it. On SQL \
                      Server that is the estimated plan, summarised: cost, \
                      operators with estimated rows, the biggest scans with \
                      rows read and table size, missing indexes and \
                      warnings; estimated costs leave out per-row work in \
                      scalar functions, so weigh that by the rows scanned. \
                      On MongoDB, verbosity \"executionStats\" runs it and \
                      reports what each stage examined and how long it \
                      took. Also takes a pulse_top_queries row's 'sample'. \
                      Refuses a statement that is not read-only, is itself \
                      EXPLAIN/ANALYZE, or carries more than one statement."
    )]
    async fn pulse_explain(
        &self,
        Parameters(mut a): Parameters<args::PulseExplain>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::PulseExplain {
            connection_id,
            sample,
            database,
            verbosity,
        } = a;
        let mode = explain_mode(verbosity.as_deref())?;
        self.read_tool(&connection_id, None, database.as_deref(), |connection_id| {
            BridgeRequest::PulseExplain {
                connection_id,
                sample,
                mode,
            }
        })
        .await
    }

    #[tool(
        title = "Largest relations",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "The connection's biggest relations, largest first, \
                      split into data / index / free space."
    )]
    async fn pulse_storage(
        &self,
        Parameters(mut a): Parameters<args::Tables>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Tables {
            connection_id,
            schema,
            database,
        } = a;
        self.read_tool(
            &connection_id,
            schema.as_deref(),
            database.as_deref(),
            |connection_id| BridgeRequest::PulseStorage { connection_id },
        )
        .await
    }

    #[tool(
        title = "Open sessions",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Every session or operation currently open on the \
                      server (SHOW FULL PROCESSLIST on MySQL; active or \
                      lock-waiting ops from currentOp on MongoDB), with a \
                      best-effort blocking chain on MySQL."
    )]
    async fn pulse_sessions(
        &self,
        Parameters(mut a): Parameters<args::Connection>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.read_tool(&a.connection_id, None, None, |connection_id| {
            BridgeRequest::PulseSessions { connection_id }
        })
        .await
    }

    #[tool(
        title = "Index usage",
        annotations(read_only_hint = true, open_world_hint = true),
        description = "Index usage across the connection's biggest \
                      relations, least-read first — the fastest way to \
                      spot an index nobody reads. A reads count of 0 \
                      means genuinely never used since the counters were \
                      last reset, not unavailable; unavailable reads as \
                      null."
    )]
    async fn pulse_index_usage(
        &self,
        Parameters(mut a): Parameters<args::Tables>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        let args::Tables {
            connection_id,
            schema,
            database,
        } = a;
        self.read_tool(
            &connection_id,
            schema.as_deref(),
            database.as_deref(),
            |connection_id| BridgeRequest::PulseIndexUsage { connection_id },
        )
        .await
    }

    #[tool(
        title = "Insert a row",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = true
        ),
        description = "Insert one row into a table. Requires the connection's \
                      MCP write policy to be 'data' or 'full'. Values travel \
                      as text and are cast to each column's type; omitted \
                      columns take their database default. Returns the \
                      generated primary key when available."
    )]
    async fn insert_row(
        &self,
        Parameters(mut a): Parameters<args::InsertRow>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), a.database.as_deref())
            .await?;
        // See the comment in `run_query`: policy is checked against the real
        // profile id, not the resolved (possibly synthetic per-database) target.
        self.require_verbs(&a.connection_id, Verbs::INSERT)?;
        let values: Vec<crate::commands::query::RowValue> = a
            .values
            .into_iter()
            .map(|v| crate::commands::query::RowValue {
                column: v.column,
                value: v.value,
                column_type: v.column_type,
            })
            .collect();
        let out = self
            .call(
                BridgeRequest::InsertRow {
                    connection_id: target,
                    policy_id: a.connection_id,
                    schema: a.schema,
                    table: a.table,
                    pk_column: a.pk_column,
                    values: serde_json::to_value(values)
                        .map_err(|e| to_err(crate::error::AppError::from(e)))?,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Update one column",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Update one column of the single row addressed by its \
                      full primary key. Requires the connection's MCP write \
                      policy to be 'data' or 'full'. Refuses to touch more \
                      than one row (an incomplete composite key is an error, \
                      not a silent multi-row update)."
    )]
    async fn update_cell(
        &self,
        Parameters(mut a): Parameters<args::UpdateCell>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), a.database.as_deref())
            .await?;
        // See the comment in `run_query`: policy is checked against the real
        // profile id, not the resolved (possibly synthetic per-database) target.
        self.require_verbs(&a.connection_id, Verbs::UPDATE)?;
        let out = self
            .call(
                BridgeRequest::UpdateCell {
                    connection_id: target,
                    policy_id: a.connection_id,
                    schema: a.schema,
                    table: a.table,
                    pk_columns: a.pk_columns,
                    pk_values: a.pk_values,
                    column: a.column,
                    value: a.value,
                    column_type: a.column_type,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Delete rows",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Delete one or more rows, each addressed by its full \
                      primary key. Requires the connection's MCP write \
                      policy to be 'data' or 'full'. Only rows whose full \
                      key matches a supplied tuple are removed. Returns the \
                      number of rows deleted."
    )]
    async fn delete_rows(
        &self,
        Parameters(mut a): Parameters<args::DeleteRows>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), a.database.as_deref())
            .await?;
        // See the comment in `run_query`: policy is checked against the real
        // profile id, not the resolved (possibly synthetic per-database) target.
        self.require_verbs(&a.connection_id, Verbs::DELETE)?;
        let out = self
            .call(
                BridgeRequest::DeleteRows {
                    connection_id: target,
                    policy_id: a.connection_id,
                    schema: a.schema,
                    table: a.table,
                    pk_columns: a.pk_columns,
                    pk_value_rows: a.pk_value_rows,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Create or replace a view",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Create a view, redefine an existing one, or rename one. \
                      Requires the connection's MCP write policy to be 'full' \
                      — a view is schema, so this is the same DDL tier \
                      CREATE/DROP/ALTER need through run_query. Pass just \
                      `name` and `query`: the tool reads the current definition \
                      itself to decide whether this is a create or a replace \
                      and how to express it on this engine (Postgres CREATE OR \
                      REPLACE, MySQL RENAME TABLE, SQLite drop-and-recreate, \
                      SQL Server ALTER VIEW / sp_rename, MongoDB \
                      createView/collMod). Set `preview: true` to see the \
                      statements without running them — that dry run is a \
                      read and works on any connection. Note a rename plus a \
                      body change is atomic on Postgres and SQL Server but NOT \
                      on MySQL, which commits each DDL statement implicitly."
    )]
    async fn save_view(
        &self,
        Parameters(mut a): Parameters<args::SaveView>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        if a.preview {
            // A dry run executes nothing, so it goes through the shared
            // read-only body: `call(.., false)` skips the audit log, which is
            // right here and would be a hole on the apply path. The app still
            // gates it independently, as `StmtClass::Read`.
            let args::SaveView {
                connection_id,
                schema,
                database,
                name,
                query,
                rename_from,
                view_on,
                ..
            } = a;
            let policy_id = connection_id.clone();
            return self
                .read_tool(
                    &connection_id,
                    schema.as_deref(),
                    database.as_deref(),
                    |connection_id| BridgeRequest::PreviewViewChange {
                        connection_id,
                        policy_id,
                        schema: schema.clone(),
                        name,
                        query,
                        rename_from,
                        view_on,
                    },
                )
                .await;
        }
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), a.database.as_deref())
            .await?;
        // See the comment in `run_query`: policy is checked against the real
        // profile id, not the resolved (possibly synthetic per-database) target.
        // `Ddl` because a view is schema — the same tier `db::sql::classify`
        // gives the `CREATE OR REPLACE VIEW` a caller could write by hand
        // through `run_query`. Anything lower would let a `data` connection
        // reach through this tool what `run_query` refuses it.
        self.require_verbs(&a.connection_id, Verbs::DDL)?;
        let out = self
            .call(
                BridgeRequest::ApplyViewChange {
                    connection_id: target,
                    policy_id: a.connection_id,
                    schema: a.schema,
                    name: a.name,
                    query: a.query,
                    rename_from: a.rename_from,
                    view_on: a.view_on,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Drop a view",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Drop a view. Requires the connection's MCP write policy \
                      to be 'full' (DROP is schema, the same tier run_query \
                      needs for it — note that deleting *rows* only needs \
                      'data'). Works on every driver, SQL Server and MongoDB \
                      included. Refuses to drop anything that is not a view: on \
                      SQL a DROP VIEW against a table errors, and on MongoDB — \
                      where a view and a collection are one namespace — the \
                      catalog is checked first, so a mistyped name cannot \
                      destroy a collection's documents."
    )]
    async fn drop_view(
        &self,
        Parameters(mut a): Parameters<args::DropView>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), a.database.as_deref())
            .await?;
        // Policy against the real profile id, never the resolved target — see
        // `save_view` above and `run_query`.
        self.require_verbs(&a.connection_id, Verbs::DDL)?;
        let out = self
            .call(
                BridgeRequest::DropView {
                    connection_id: target,
                    policy_id: a.connection_id,
                    schema: a.schema,
                    view: a.view,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Create an index",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Create an index on a MongoDB collection. MongoDB only — on \
                      the SQL drivers an index is created with CREATE INDEX \
                      through run_query, which is more expressive than any \
                      portable form (USING gin, INCLUDE, a partial predicate). \
                      Requires the connection's MCP write policy to be 'full': \
                      an index is schema, the same tier run_query needs for \
                      db.coll.createIndex(...). Read the existing indexes with \
                      list_indexes first — its 'mongo' object reports each key's \
                      direction and type, which a bare column list cannot."
    )]
    async fn create_index(
        &self,
        Parameters(mut a): Parameters<args::CreateIndex>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), None)
            .await?;
        // Policy against the real profile id, never the resolved target — see
        // `run_query`. `Ddl`, because `db.coll.createIndex(…)` is `Ddl`: a
        // lower tier here would grant through a tool what the statement path
        // refuses.
        self.require_verbs(&a.connection_id, Verbs::DDL)?;
        let out = self
            .call(
                BridgeRequest::CreateMongoIndex {
                    connection_id: target,
                    policy_id: a.connection_id,
                    collection: a.collection,
                    // Assembled here rather than deserialised as a nested
                    // object — see `args::CreateIndex`.
                    spec: crate::db::mongo::indexes::NewMongoIndexSpec {
                        keys: a.keys,
                        name: a.name,
                        unique: a.unique,
                        sparse: a.sparse,
                        hidden: a.hidden,
                        expire_after_seconds: a.expire_after_seconds,
                        partial_filter_expression: a.partial_filter_expression,
                        collation: a.collation,
                        weights: a.weights,
                        default_language: a.default_language,
                        extra_options: a.extra_options,
                    },
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }

    #[tool(
        title = "Drop an index",
        annotations(
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        ),
        description = "Drop an index from a MongoDB collection. MongoDB only (on \
                      SQL, use DROP INDEX through run_query). Requires the \
                      connection's MCP write policy to be 'full'. The `_id_` \
                      index is refused. There is no 'edit an index' tool \
                      because MongoDB cannot alter one in place: replacing it \
                      is drop_index then create_index, and doing it as two \
                      calls keeps the window where the index is missing \
                      visible to you."
    )]
    async fn drop_index(
        &self,
        Parameters(mut a): Parameters<args::DropIndex>,
    ) -> Result<CallToolResult, ErrorData> {
        a.connection_id = self.canonical_connection(&a.connection_id)?;
        self.ensure_connected(&a.connection_id)
            .await
            .map_err(to_err)?;
        let target = self
            .resolve_target(&a.connection_id, a.schema.as_deref(), None)
            .await?;
        self.require_verbs(&a.connection_id, Verbs::DDL)?;
        let out = self
            .call(
                BridgeRequest::DropMongoIndex {
                    connection_id: target,
                    policy_id: a.connection_id,
                    collection: a.collection,
                    name: a.name,
                },
                true,
            )
            .await
            .map_err(to_err)?;
        ok_json(&out)
    }
}

/// Truncate a query result to at most `max` rows, in place, and say so.
/// Returns how many rows it kept.
///
/// `truncated` is set: it used to be left as the engine reported it, so a
/// result cut to `--max-rows` arrived looking complete, and a model that cannot
/// tell a page from a table either concludes the table ends there or spends a
/// call asking again. `row_types` (MongoDB's per-cell types) is row-aligned and
/// cut with `rows`, or the two desynchronise. `rows_affected` keeps what the
/// engine reported — we drop the tail rather than lie about the count.
/// A result as an MCP tool returns it: the rows, plus — when the connection's
/// row cap is what stopped them — the cap and a sentence saying so.
///
/// The sentence is the point. `truncated: true` alone told a model that rows
/// were missing but not how many it was allowed, nor that the number is a
/// setting rather than a property of the data, so it would retry the same
/// query or report the partial answer as complete. The notice names the cap,
/// the setting that chose it ([`crate::state::McpRowCapSource`]) and what to
/// do instead. Both fields are absent on a result that was not cut, so an
/// ordinary answer costs no extra tokens.
#[derive(serde::Serialize)]
struct Capped {
    #[serde(flatten)]
    result: crate::commands::query::QueryResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
}

impl Capped {
    /// Keep at most `budget` rows of a free statement's result — `cap.rows`
    /// for one statement, what is left of it for a later one in a list.
    fn cut(mut result: crate::commands::query::QueryResult, budget: usize, cap: McpRowCap) -> Self {
        let cut = result.rows.len() > budget;
        if cut {
            result.rows.truncate(budget);
            if let Some(types) = result.row_types.as_mut() {
                types.truncate(budget);
            }
            result.truncated = true;
        }
        let notice = cut.then(|| {
            let shown = result.rows.len();
            let source = cap.source.describe();
            let limit = cap.rows;
            if shown == 0 {
                format!(
                    "No rows shown: earlier statements in this call used the whole MCP row \
                     limit of {limit}, set by {source}. Run this one on its own, or narrow \
                     the others."
                )
            } else {
                format!(
                    "Only the first {shown} rows are shown: the MCP row limit is {limit}, set \
                     by {source}. Do not treat this as the complete result — aggregate \
                     (COUNT/GROUP BY), filter, or page with LIMIT/OFFSET (.skip()/.limit() \
                     on MongoDB)."
                )
            }
        });
        Capped {
            result,
            row_limit: notice.as_ref().map(|_| cap.rows),
            notice,
        }
    }
}

/// A `run_script` result, with the same `row_limit` / `notice` pair
/// [`Capped`] adds, once for the whole script: its reads share one budget, so
/// a cut in one result set is a statement about all of them.
#[derive(serde::Serialize)]
struct CappedScript {
    #[serde(flatten)]
    result: crate::commands::script::ScriptResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    row_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
}

impl CappedScript {
    fn new(result: crate::commands::script::ScriptResult, cap: McpRowCap) -> Self {
        let cut = result.results.iter().any(|r| r.result.truncated);
        let notice = cut.then(|| {
            format!(
                "Some result sets were cut: the script's reads share the MCP row limit of {}, \
                 set by {}. The writes all ran; only the rows shown back were bounded. Do not \
                 treat a truncated result as complete — aggregate (COUNT/GROUP BY) or filter \
                 the verification reads.",
                cap.rows,
                cap.source.describe()
            )
        });
        CappedScript {
            result,
            row_limit: notice.as_ref().map(|_| cap.rows),
            notice,
        }
    }
}

impl Capped {
    /// A `browse_table` page. Nothing is cut here — the limit was clamped
    /// before the fetch — but when the cap is what bounded the page, a model
    /// that asked for more (or asked for nothing and got the cap) is told so,
    /// with where the next page starts.
    fn page(
        result: crate::commands::query::QueryResult,
        requested: Option<i64>,
        offset: i64,
        cap: McpRowCap,
    ) -> Self {
        let shown = result.rows.len() as u64;
        let more = result
            .total
            .is_some_and(|total| total > offset.max(0) as u64 + shown);
        let bounded = shown == u64::from(cap.rows)
            && (requested.is_some_and(|r| r > i64::from(cap.rows)) || requested.is_none());
        let notice = (bounded && more).then(|| {
            format!(
                "This page holds {shown} rows: the MCP row limit is {}, set by {}. Call again \
                 with offset {} for the next page.",
                cap.rows,
                cap.source.describe(),
                offset.max(0) as u64 + shown
            )
        });
        Capped {
            result,
            row_limit: notice.as_ref().map(|_| cap.rows),
            notice,
        }
    }
}

/// Most statements one `run_queries` call, or one `run_writes` `verify` list,
/// may carry — the same bound `run_writes` puts on its writes.
const MAX_BATCH_READS: usize = crate::commands::write_batch::MAX_WRITES;

/// One answer in a `run_queries` reply or a `run_writes` `verify` list.
///
/// A failed read is an entry, not a failed call: the others ran and their
/// answers are worth having, and after `run_writes` has committed, failing the
/// call would tell the model its writes did not land when they did — the
/// one misreading that makes it write them again.
#[derive(serde::Serialize)]
#[serde(untagged)]
enum ReadOutcome {
    Rows(Identified<Capped>),
    Failed {
        error: String,
        /// A timeout's structured half — its `query_id`, `state` and limit
        /// (ADR #140). Absent for any other failure.
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout: Option<serde_json::Value>,
    },
    /// Never sent: the call's time for its reads was spent.
    Skipped {
        skipped: String,
    },
}

/// A read's reply, led by the id it ran under (ADR #140) — the id a timeout
/// error, `running_queries` and `cancel_query` speak of.
#[derive(serde::Serialize)]
struct Identified<T: serde::Serialize> {
    query_id: String,
    /// How long the read waited for its turn on the bridge before it was
    /// sent — a model's parallel calls to one MCP server queue there. Absent
    /// when it did not wait.
    #[serde(skip_serializing_if = "is_zero")]
    queued_ms: u64,
    #[serde(flatten)]
    inner: T,
}

impl<T: serde::Serialize> Identified<T> {
    fn map<U: serde::Serialize>(self, f: impl FnOnce(T) -> U) -> Identified<U> {
        Identified {
            query_id: self.query_id,
            queued_ms: self.queued_ms,
            inner: f(self.inner),
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// The time one MCP call has for its reads, from the moment it arrived
/// (ADR #140). Copied into each read, which asks the app for what is left.
#[derive(Debug, Clone, Copy)]
struct ReadBudget {
    secs: u32,
    deadline: tokio::time::Instant,
}

impl ReadBudget {
    fn start(secs: u32) -> Self {
        Self {
            secs,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(u64::from(secs)),
        }
    }

    /// Seconds left, rounded up, or `None` once less than half of one is: a
    /// read sent with less would only open a session to be cancelled.
    /// Rounded up because the app takes whole seconds and a fresh budget is
    /// already a hair under its full length; the overshoot is under 0.5 s.
    fn remaining_secs(&self) -> Option<u32> {
        let left = self
            .deadline
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis();
        (left >= 500).then(|| u32::try_from(left.div_ceil(1000)).unwrap_or(u32::MAX))
    }
}

// `router = self.tool_router` dispatches through the stored router (built once
// in `new`) instead of the macro's default `Self::tool_router()`, which would
// rebuild it on every call and leave the field unread.
#[tool_handler(router = self.tool_router)]
impl ServerHandler for Huginn {
    fn get_info(&self) -> ServerInfo {
        // `ServerInfo`/`Implementation` are `#[non_exhaustive]`, so build them
        // through the provided constructors/builders rather than struct
        // literals.
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "huginndb-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(instructions())
    }
}

/// The server's instructions, plus a line about a waiting update when the app
/// has recorded one for more than a day (`updater::pending_notice`). Read at
/// `initialize`, from the file the app writes — the connector never contacts
/// the update feed itself.
fn instructions() -> String {
    let mut text = String::from(
        "Access to the databases configured in HuginnDB. Call \
         list_connections first to see which connection ids are available \
         (each shows its write policy), then pass a connection_id to the \
         other tools. Reads always work; writes (run_write, run_writes, \
         run_script, insert_row, update_cell, delete_rows) only succeed \
         when the connection's policy permits them — 'data' for row \
         changes, 'full' for schema changes — and every write is recorded \
         in the app's MCP audit log. To save calls, batch: several reads go \
         in one run_queries, several row writes in one run_writes (one \
         transaction, with `verify` reads returned after the commit — no \
         need to re-read). Separate calls may land on different pooled \
         sessions, so session state does not carry between them. For a \
         migration or any multi-step SQL script — temporary tables (CREATE \
         TEMPORARY TABLE, #temp), SET, staging inserts, INSERT … SELECT, \
         verification SELECTs — use run_script: the whole script on ONE \
         session, in one transaction, inline or from a local .sql file.",
    );
    let record = crate::updater::record::load();
    if let Some(note) =
        crate::updater::pending_notice(&record, env!("CARGO_PKG_VERSION"), crate::updater::now_ms())
    {
        text.push_str("\n\n");
        text.push_str(&note);
    }
    text
}

/// Run the MCP server over stdio until the client disconnects.
///
/// Builds a headless [`AppState`] (loading `profiles.json` / prefs /
/// known-hosts from disk with no Tauri involvement), parses config from the
/// process arguments, and serves the tool router on stdin/stdout.
/// Close pools this process hasn't used in [`POOL_IDLE_TTL`].
///
/// The sidecar's counterpart to [`crate::pool_reaper`], with one deliberate
/// difference: it reaps **every** pool, top-level included. The desktop app
/// can't, because a connection the user sees as connected must stay connected;
/// here there is no such contract, and `ensure_connected` reopens on demand.
///
/// Runs unconditionally rather than behind a flag: there is no configuration
/// under which holding a pool open across an idle hour is the behaviour
/// anyone wants from a background process.
fn spawn_idle_pool_reaper(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(POOL_SWEEP_INTERVAL).await;
            let ttl_millis = POOL_IDLE_TTL.as_millis() as u64;
            let mut victims = state
                .connections
                .read()
                .idle_pools(crate::state::now_millis(), ttl_millis);
            if victims.is_empty() {
                continue;
            }
            // A parent goes with its views, and they go first. A MongoDB view
            // shares its parent's client: reaping only the parent shut that
            // client down and left a view in the map that
            // `resolve_mongo_database_view` would keep handing out, dead. And a
            // SQL view rides its parent's SSH tunnel, which has to be up while
            // the view closes.
            {
                let conns = state.connections.read();
                let parents: Vec<String> = victims
                    .iter()
                    .filter(|id| !crate::state::is_database_view(id))
                    .cloned()
                    .collect();
                for parent in parents {
                    let prefix = crate::state::database_view_prefix(&parent);
                    victims.extend(conns.ids().into_iter().filter(|id| id.starts_with(&prefix)));
                }
            }
            victims.sort();
            victims.dedup();
            victims.sort_by_key(|id| !crate::state::is_database_view(id));
            // Remove under the lock, close outside it — `close_pool` awaits,
            // and a `parking_lot` guard must never be held across an await.
            let removed: Vec<_> = {
                let mut conns = state.connections.write();
                victims
                    .iter()
                    .filter_map(|id| conns.remove(id).map(|active| (id.clone(), active)))
                    .collect()
            };
            for (id, active) in removed {
                crate::db::pool::close_pool(
                    &active.pool,
                    crate::db::pool::PoolOwnership::for_id(&id),
                    crate::db::pool::CLOSE_TIMEOUT,
                )
                .await;
                // stderr, not stdout: stdout is the JSON-RPC channel.
                eprintln!("[huginndb-mcp] closed idle pool for connection {id}");
            }
        }
    });
}

pub async fn serve() -> anyhow::Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    let config = Config::from_args(&argv);

    // A one-line startup banner on stderr (stdout is the JSON-RPC channel and
    // must stay clean). Helps confirm which connections were exposed.
    if config.saw_allow_writes {
        eprintln!(
            "[huginndb-mcp] note: --allow-writes is deprecated and ignored. Writes are now \
             governed per connection by the write policy set in HuginnDB → Settings → MCP."
        );
    }
    let state = Arc::new(AppState::new());
    // The sidecar reads the same machine anchors the app does, so a policy
    // binds the AI whether or not the app is running to serve it.
    crate::policy::install(&state.policy, None);

    // The exposed set as it stands *right now*. Only a banner and the bridge
    // handshake below read it: every enforcement path re-reads `profiles.json`
    // per call, so ticking a connection in Settings → MCP takes effect without
    // restarting the client and this snapshot going stale costs nothing.
    let exposed: Vec<crate::state::ConnectionProfile> = state
        .profiles
        .read()
        .iter()
        .filter(|p| config.exposes(p))
        .cloned()
        .collect();
    if exposed.is_empty() {
        eprintln!(
            "[huginndb-mcp] no connections exposed yet — tick the ones you want reachable in \
             HuginnDB → Settings → MCP (or pass --connections <profile-id>[,<id>...] to pin a \
             set for this client only)"
        );
    } else {
        let mut names: Vec<String> = exposed
            .iter()
            .map(|p| format!("{} ({})", p.name, p.id))
            .collect();
        names.sort();
        eprintln!(
            "[huginndb-mcp] exposing {} connection(s) from {}: {} (write policy: \
             per-connection{}, max-rows: {}, max-connections: {} per connection, idle pools \
             closed after {}s)",
            names.len(),
            if config.pinned.is_some() {
                "--connections"
            } else {
                "Settings → MCP"
            },
            names.join(", "),
            if config.read_only {
                ", forced read-only via --read-only"
            } else {
                ""
            },
            config.max_rows.map_or_else(
                || "per-connection (Settings → MCP)".to_string(),
                |n| format!("{n} via --max-rows unless a connection sets its own"),
            ),
            config.max_connections,
            POOL_IDLE_TTL.as_secs(),
        );
    }

    // Attach to a running desktop app when its bridge is up, so this process
    // borrows the app's pools instead of opening its own. `None` — no app, or
    // the bridge disabled — is the ordinary case and keeps the pre-bridge
    // behaviour exactly.
    // The handshake still carries a concrete list, even when exposure is the
    // app's to decide: an app older than this change enforces exactly that
    // snapshot, which is the pre-1.21 behaviour rather than a refusal, and a
    // refusal is the one failure the sidecar cannot fall back from (it arrives
    // as an error reply mid-tool-call, not as `Unreachable`). A current app
    // ignores the snapshot and re-reads `mcp_exposed` per request — that is
    // what `defer_exposure` asks it to do.
    let allowed: Vec<String> = exposed.iter().map(|p| p.id.clone()).collect();
    let bridge =
        Arc::new(crate::bridge::client::BridgeSlot::new(allowed, config.pinned.is_none()).await);
    // The local reaper only matters when we own pools. With the bridge up it
    // has nothing to sweep, but the app can go away mid-session and this
    // process falls back — so it stays armed either way.
    spawn_idle_pool_reaper(state.clone());
    let server = Huginn::new(state, Arc::new(config), bridge);
    let service = server.serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{query, schema};

    /// What a tier needs, as verbs — so the tests written against tiers keep
    /// pinning the per-connection policy exactly as before the verb split.
    fn needs(class: StmtClass) -> Verbs {
        match class {
            StmtClass::Read => Verbs::SELECT,
            StmtClass::DataWrite => Verbs::WRITES,
            StmtClass::Ddl => Verbs::DDL,
        }
    }
    use crate::state::{ActivePool, DbPool};

    // -----------------------------------------------------------------------
    // How the sidecar shares a server's budget between a connection and the
    // databases a call names
    // -----------------------------------------------------------------------

    fn mysql_profile(max_connections: Option<u32>) -> crate::state::ConnectionProfile {
        crate::state::ConnectionProfile {
            driver: crate::state::Driver::Mysql,
            host: "db.example".into(),
            port: 3306,
            database: "nexus".into(),
            max_connections,
            ..crate::testkit::profile("p")
        }
    }

    fn lazy_pool() -> DbPool {
        DbPool::Sqlite(
            sqlx::sqlite::SqlitePoolOptions::new()
                .connect_lazy("sqlite::memory:")
                .expect("a lazy pool touches nothing"),
        )
    }

    #[test]
    fn a_connection_leaves_room_for_one_database_when_the_budget_can_spare_it() {
        // The default budget cannot fit both: the parent keeps the floor.
        assert_eq!(parent_request(2), 2);
        assert_eq!(parent_request(3), 2);
        // The two budgets the bug was reproduced with: the parent used to take
        // all 6 and all 8, so the view was refused at 6/6 and 8/8.
        assert_eq!(parent_request(4), 2);
        assert_eq!(parent_request(6), 4);
        assert_eq!(parent_request(8), crate::db::pool::TOP_LEVEL_REQUEST);
    }

    #[tokio::test]
    async fn a_database_view_fits_beside_its_connection_at_the_reported_budgets() {
        for budget in [4, 6, 8] {
            let state = AppState::new();
            let key = crate::db::endpoint::EndpointKey::for_profile(&mysql_profile(None)).unwrap();
            let _parent = state
                .endpoints
                .reserve(&key, parent_request(budget), budget, 1)
                .unwrap();
            let view = reserve_view(&state, &key, budget)
                .await
                .unwrap_or_else(|e| {
                    panic!("budget {budget}: view refused at {}/{}", e.in_use, e.budget)
                });
            assert_eq!(view.amount(), crate::db::pool::MIN_MAX_CONNECTIONS);
        }
    }

    #[tokio::test]
    async fn an_idle_view_on_the_same_server_makes_room_for_the_next() {
        let state = AppState::new();
        let key = crate::db::endpoint::EndpointKey::for_profile(&mysql_profile(None)).unwrap();
        let budget = 4;
        let parent = state
            .endpoints
            .reserve(&key, parent_request(budget), budget, 1)
            .unwrap();
        let first = reserve_view(&state, &key, budget).await.unwrap();
        {
            let mut conns = state.connections.write();
            conns.insert(
                "p".into(),
                ActivePool {
                    _endpoint: Some(parent),
                    ..ActivePool::bare(lazy_pool())
                },
            );
            conns.insert(
                "p::db::a".into(),
                ActivePool {
                    _endpoint: Some(first),
                    ..ActivePool::bare(lazy_pool())
                },
            );
        }

        let second = reserve_view(&state, &key, budget).await;

        assert!(second.is_ok(), "the idle view should have been closed");
        let conns = state.connections.read();
        assert!(!conns.contains("p::db::a"));
        assert!(
            conns.contains("p"),
            "the connection itself is never reclaimed"
        );
    }

    #[tokio::test]
    async fn with_no_view_to_reclaim_the_view_is_refused() {
        let state = AppState::new();
        let key = crate::db::endpoint::EndpointKey::for_profile(&mysql_profile(None)).unwrap();
        let _parent = state
            .endpoints
            .reserve(&key, parent_request(2), 2, 1)
            .unwrap();
        let e = reserve_view(&state, &key, 2).await.unwrap_err();
        assert_eq!((e.in_use, e.budget), (2, 2));
    }

    #[test]
    fn the_limit_that_binds_is_the_lower_of_the_flag_and_the_connections_own() {
        assert_eq!(
            BudgetLimit::of(&mysql_profile(None), 6),
            BudgetLimit::Flag(6)
        );
        assert_eq!(
            BudgetLimit::of(&mysql_profile(Some(10)), 6),
            BudgetLimit::Flag(6)
        );
        assert_eq!(
            BudgetLimit::of(&mysql_profile(Some(3)), 6),
            BudgetLimit::Connection { own: 3, flag: 6 }
        );
        assert_eq!(BudgetLimit::of(&mysql_profile(Some(3)), 6).budget(), 3);
    }

    fn exhausted(in_use: u32, budget: u32) -> crate::db::endpoint::EndpointExhausted {
        crate::db::endpoint::EndpointExhausted {
            label: "db.example:3306".into(),
            budget,
            in_use,
        }
    }

    #[test]
    fn a_refused_view_quotes_a_budget_that_fits_it() {
        // The default budget: a view needs 4, not "in use + 2" — which was
        // also 4 here, but 8 after a restart at 6, and 10 after one at 8.
        let msg = view_exhausted_message(
            &exhausted(2, 2),
            &mysql_profile(None),
            BudgetLimit::Flag(2),
            1,
        );
        assert!(msg.contains("--max-connections 4"), "{msg}");
        assert!(msg.contains("restart"), "{msg}");
        assert!(msg.contains("database.table"), "{msg}");
    }

    #[test]
    fn a_refused_view_names_the_connections_own_limit_when_that_binds() {
        let limit = BudgetLimit::Connection { own: 2, flag: 8 };
        let msg = view_exhausted_message(&exhausted(2, 2), &mysql_profile(Some(2)), limit, 1);
        assert!(
            msg.contains("own limit in HuginnDB (now 2) to at least 4"),
            "{msg}"
        );
        assert!(
            !msg.contains("--max-connections"),
            "the flag is already enough: {msg}"
        );
    }

    #[test]
    fn a_refused_view_offers_a_qualified_name_only_where_one_works() {
        let pg = crate::state::ConnectionProfile {
            driver: crate::state::Driver::Postgres,
            ..mysql_profile(None)
        };
        let msg = view_exhausted_message(&exhausted(2, 2), &pg, BudgetLimit::Flag(2), 1);
        assert!(!msg.contains("name the database in the query"), "{msg}");
    }

    #[test]
    fn a_refused_connection_quotes_a_budget_for_every_connection_on_the_server() {
        let msg = parent_exhausted_message(&exhausted(2, 2), BudgetLimit::Flag(2), 2);
        assert!(msg.contains("--max-connections 4"), "{msg}");
    }

    fn args(v: &[&str]) -> Vec<String> {
        // Prepend a dummy program name; Config::from_args skips argv[0].
        std::iter::once("huginndb-mcp".to_string())
            .chain(v.iter().map(|s| s.to_string()))
            .collect()
    }

    #[test]
    fn config_defaults_expose_nothing() {
        let c = Config::from_args(&args(&[]));
        assert!(
            c.pinned.is_none(),
            "no --connections defers to the app's own mcp_exposed flags"
        );
        assert!(!c.read_only);
        assert!(!c.saw_allow_writes);
        assert_eq!(c.max_rows, None, "no --max-rows defers to Settings → MCP");
        assert_eq!(
            c.max_connections, DEFAULT_MAX_CONNECTIONS,
            "the sidecar must default well below the desktop app: it is one of \
             several processes sharing the user's connection budget"
        );
    }

    /// Every tool answers through `ok_json`, and what it writes is billed to
    /// the user's plan by the token: a pretty-printed result set spent one
    /// newline-and-indent run per cell.
    #[test]
    fn a_script_file_is_read_as_utf8_or_bom_marked_utf16() {
        let text = "INSERT INTO t VALUES ('ñ');";
        assert_eq!(decode_script(text.as_bytes()).as_deref(), Some(text));
        let bom = [&[0xEF, 0xBB, 0xBF][..], text.as_bytes()].concat();
        assert_eq!(decode_script(&bom).as_deref(), Some(text));
        let le: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_script(&le).as_deref(), Some(text));
        let be: Vec<u8> = [0xFE, 0xFF]
            .into_iter()
            .chain(text.encode_utf16().flat_map(u16::to_be_bytes))
            .collect();
        assert_eq!(decode_script(&be).as_deref(), Some(text));
        assert_eq!(decode_script(&[0xC3, 0x28]), None);
    }

    #[tokio::test]
    async fn run_script_reads_only_absolute_sql_files() {
        let dir = std::env::temp_dir().join(format!("huginndb-script-path-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sql = dir.join("migrate.SQL");
        std::fs::write(&sql, "INSERT INTO t VALUES (1);").unwrap();
        let txt = dir.join("notes.txt");
        std::fs::write(&txt, "secret").unwrap();

        assert_eq!(
            read_script_file(sql.to_str().unwrap()).await.unwrap(),
            "INSERT INTO t VALUES (1);"
        );
        let refused = |r: Result<String, ErrorData>| r.unwrap_err().message.to_string();
        assert!(refused(read_script_file(txt.to_str().unwrap()).await).contains(".sql file"));
        assert!(refused(read_script_file("migrate.sql").await).contains("absolute"));
        assert!(
            refused(read_script_file(dir.join("missing.sql").to_str().unwrap()).await)
                .contains("cannot read")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tool_results_are_compact_json() {
        let result = query::QueryResult::rows(
            vec![query::ColumnMeta {
                name: "id".into(),
                data_type: "INTEGER".into(),
            }],
            vec![vec![serde_json::json!(1)], vec![serde_json::json!(2)]],
            0,
        );
        let call = ok_json(&result).expect("serialises");
        let wire = serde_json::to_value(&call).expect("CallToolResult serialises");
        let text = wire["content"][0]["text"].as_str().expect("one text block");
        assert!(!text.contains('\n'), "pretty-printed tool result: {text}");
        assert!(text.contains(r#""rows":[[1],[2]]"#), "{text}");
    }

    fn rows(n: i64) -> query::QueryResult {
        query::QueryResult::rows(
            vec![query::ColumnMeta {
                name: "id".into(),
                data_type: "INTEGER".into(),
            }],
            (0..n).map(|i| vec![serde_json::json!(i)]).collect(),
            0,
        )
    }

    fn cap(rows: u32, source: crate::state::McpRowCapSource) -> McpRowCap {
        McpRowCap { rows, source }
    }

    /// A cut result says how many rows it kept, what the limit is and which
    /// setting chose it — the policy case naming the one a person cannot
    /// change themselves.
    #[test]
    fn a_cut_result_names_the_limit_and_where_it_comes_from() {
        use crate::state::McpRowCapSource::{Policy, Preference};
        let out = Capped::cut(rows(10), 3, cap(3, Preference));
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json["rows"].as_array().unwrap().len(), 3);
        assert_eq!(json["truncated"], true);
        assert_eq!(json["row_limit"], 3);
        let notice = json["notice"].as_str().unwrap();
        assert!(notice.contains("first 3 rows"), "{notice}");
        assert!(notice.contains("default limit"), "{notice}");

        let policy = Capped::cut(rows(10), 5, cap(5, Policy));
        assert!(policy.notice.unwrap().contains("administrator"));

        // Exactly at the cap is not a cut.
        let whole = serde_json::to_value(Capped::cut(rows(3), 3, cap(3, Preference))).unwrap();
        assert_eq!(whole["truncated"], false);
        assert!(whole.get("row_limit").is_none() && whole.get("notice").is_none());
    }

    /// `run_script` says so when its shared budget cut a result set, naming
    /// the same limit and source the other row tools name, and adds nothing
    /// when every result came back whole.
    #[test]
    fn a_cut_script_result_names_the_limit_once() {
        use crate::commands::script::{ScriptResult, ScriptRows};
        use crate::state::McpRowCapSource::Connection;
        let script = |truncated: bool| ScriptResult {
            transaction: true,
            statements: 3,
            total_affected: 10,
            uncounted_batches: 0,
            results: vec![ScriptRows {
                statement: 3,
                line: 5,
                result: rows(2).with_truncated(truncated),
            }],
        };
        let json =
            serde_json::to_value(CappedScript::new(script(true), cap(2, Connection))).unwrap();
        assert_eq!(json["row_limit"], 2);
        let notice = json["notice"].as_str().unwrap();
        assert!(notice.contains("row limit of 2"), "{notice}");
        assert!(notice.contains("connection's own limit"), "{notice}");
        assert_eq!(json["statements"], 3);

        let whole =
            serde_json::to_value(CappedScript::new(script(false), cap(2, Connection))).unwrap();
        assert!(whole.get("row_limit").is_none() && whole.get("notice").is_none());
    }

    /// A `browse_table` page bounded by the cap points at the next page; one
    /// the model sized itself, or the last page, says nothing.
    #[test]
    fn a_browse_page_bounded_by_the_cap_points_at_the_next_one() {
        use crate::state::McpRowCapSource::Connection;
        let page = |n: i64, total: u64| {
            let mut r = rows(n);
            r.total = Some(total);
            r
        };
        let bounded = Capped::page(page(5, 100), None, 20, cap(5, Connection));
        let notice = bounded.notice.expect("the cap bounded this page");
        assert!(notice.contains("offset 25"), "{notice}");
        assert!(notice.contains("this connection's own limit"), "{notice}");
        assert!(Capped::page(page(5, 100), Some(500), 0, cap(5, Connection))
            .notice
            .is_some());

        assert!(Capped::page(page(5, 100), Some(5), 0, cap(5, Connection))
            .notice
            .is_none());
        assert!(Capped::page(page(5, 5), None, 0, cap(5, Connection))
            .notice
            .is_none());
    }

    #[test]
    fn config_parses_max_connections_in_both_spellings() {
        assert_eq!(
            Config::from_args(&args(&["--max-connections", "4"])).max_connections,
            4
        );
        assert_eq!(
            Config::from_args(&args(&["--max-connections=7"])).max_connections,
            7
        );
        // Garbage and zero leave the default in place rather than producing a
        // pool that can't hand out a connection.
        assert_eq!(
            Config::from_args(&args(&["--max-connections", "0"])).max_connections,
            DEFAULT_MAX_CONNECTIONS
        );
        assert_eq!(
            Config::from_args(&args(&["--max-connections", "lots"])).max_connections,
            DEFAULT_MAX_CONNECTIONS
        );
    }

    #[test]
    fn config_parses_connections_read_only_and_max_rows() {
        let c = Config::from_args(&args(&[
            "--connections",
            "alpha, beta ,gamma",
            "--read-only",
            "--max-rows=50",
        ]));
        let pinned = c.pinned.as_ref().expect("the flag pins a set");
        assert!(pinned.contains("alpha"));
        assert!(pinned.contains("beta"));
        assert!(pinned.contains("gamma"));
        assert_eq!(pinned.len(), 3);
        assert!(c.read_only);
        assert_eq!(c.max_rows, Some(50));
    }

    #[test]
    fn an_empty_connections_value_pins_an_empty_set() {
        // Distinct from omitting the flag: `--connections ""` is an explicit
        // "expose nothing", while no flag at all defers to Settings → MCP.
        // Collapsing the two would turn a deliberate lockdown into a wide-open
        // one on upgrade.
        let c = Config::from_args(&args(&["--connections", ""]));
        let pinned = c.pinned.as_ref().expect("the flag was seen");
        assert!(pinned.is_empty());
    }

    /// Config for the resolver tests: `None` defers to `mcp_exposed`, `Some`
    /// pins that set.
    fn resolver_config(pinned: Option<&[&str]>) -> Config {
        Config {
            pinned: pinned.map(|ids| ids.iter().map(|s| s.to_string()).collect()),
            read_only: false,
            max_rows: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout_secs: DEFAULT_READ_TIMEOUT_SECS,
            saw_allow_writes: false,
        }
    }

    fn exposed_profile(id: &str, name: &str) -> crate::state::ConnectionProfile {
        crate::state::ConnectionProfile {
            name: name.into(),
            mcp_exposed: true,
            ..crate::testkit::profile(id)
        }
    }

    #[test]
    fn a_connection_resolves_by_id_or_by_name() {
        let profiles = vec![exposed_profile("uuid-1", "Producción MySQL")];
        let config = resolver_config(None);
        assert_eq!(
            resolve_connection(&config, "uuid-1", &profiles).unwrap(),
            "uuid-1"
        );
        assert_eq!(
            resolve_connection(&config, "Producción MySQL", &profiles).unwrap(),
            "uuid-1"
        );
        // Case-insensitively, and tolerating the whitespace a model pads with.
        assert_eq!(
            resolve_connection(&config, "  producción mysql  ", &profiles).unwrap(),
            "uuid-1"
        );
    }

    #[test]
    fn an_id_wins_over_a_name_that_collides_with_it() {
        // Nothing stops a user naming one connection after another's uuid. The
        // id is the identity, so it must win — resolving to the *named* profile
        // would send the write somewhere the caller never asked for.
        let profiles = vec![
            exposed_profile("beta", "Alpha"),
            exposed_profile("uuid-2", "beta"),
        ];
        assert_eq!(
            resolve_connection(&resolver_config(None), "beta", &profiles).unwrap(),
            "beta"
        );
    }

    #[test]
    fn an_ambiguous_name_is_refused_and_names_the_candidates() {
        // Profile names are not unique, so this is reachable with two clients'
        // servers both called "Producción". Guessing either would be a write to
        // the wrong database.
        let profiles = vec![
            exposed_profile("uuid-1", "Producción"),
            exposed_profile("uuid-2", "producción"),
        ];
        let err = resolve_connection(&resolver_config(None), "Producción", &profiles)
            .expect_err("ambiguous");
        let msg = format!("{err:?}");
        assert!(msg.contains("uuid-1"), "{msg}");
        assert!(msg.contains("uuid-2"), "{msg}");
    }

    #[test]
    fn an_unexposed_connection_is_told_apart_from_an_unknown_one() {
        // The two need different fixes, and "unknown connection" sent the user
        // hunting for a typo when the answer was a checkbox.
        let profiles = vec![crate::testkit::profile("uuid-1")];
        let err = resolve_connection(&resolver_config(None), "uuid-1", &profiles)
            .expect_err("not exposed");
        let msg = format!("{err:?}");
        assert!(msg.contains("Settings"), "{msg}");

        // Same connection, but this client pinned its own list: the fix is the
        // command line, not the app.
        let err = resolve_connection(&resolver_config(Some(&["other"])), "uuid-1", &profiles)
            .expect_err("not in the pinned list");
        assert!(format!("{err:?}").contains("--connections"));

        let err =
            resolve_connection(&resolver_config(None), "nope", &profiles).expect_err("unknown");
        assert!(format!("{err:?}").contains("unknown connection"));
    }

    #[test]
    fn pinning_a_list_overrides_the_apps_own_flags_in_both_directions() {
        // `--connections` is an argument the user typed; a checkbox must not
        // widen it, and must not narrow it either.
        let profiles = vec![
            exposed_profile("uuid-1", "Ticked"),
            crate::testkit::profile("uuid-2"), // mcp_exposed: false
        ];
        let config = resolver_config(Some(&["uuid-2"]));
        assert_eq!(
            resolve_connection(&config, "uuid-2", &profiles).unwrap(),
            "uuid-2",
            "pinned wins over an unticked flag"
        );
        assert!(
            resolve_connection(&config, "uuid-1", &profiles).is_err(),
            "a ticked flag must not widen a pinned list"
        );
    }

    #[test]
    fn an_empty_reference_is_refused() {
        let profiles = vec![exposed_profile("uuid-1", "Alpha")];
        assert!(resolve_connection(&resolver_config(None), "   ", &profiles).is_err());
    }

    #[test]
    fn config_read_only_false_is_honoured() {
        let c = Config::from_args(&args(&["--read-only=false"]));
        assert!(!c.read_only);
    }

    #[test]
    fn config_allow_writes_is_deprecated_and_inert() {
        // The flag is recognised only so `serve` can warn; it grants nothing.
        let c = Config::from_args(&args(&["--allow-writes"]));
        assert!(c.saw_allow_writes);
        assert!(!c.read_only, "deprecated flag must not affect policy");
    }

    #[test]
    fn write_policy_maps_tiers_correctly() {
        use crate::state::McpWritePolicy::*;
        assert!(ReadOnly.allows(needs(StmtClass::Read)));
        assert!(!ReadOnly.allows(needs(StmtClass::DataWrite)));
        assert!(!ReadOnly.allows(needs(StmtClass::Ddl)));
        assert!(Data.allows(needs(StmtClass::Read)));
        assert!(Data.allows(needs(StmtClass::DataWrite)));
        assert!(!Data.allows(needs(StmtClass::Ddl)));
        assert!(Full.allows(needs(StmtClass::Read)));
        assert!(Full.allows(needs(StmtClass::DataWrite)));
        assert!(Full.allows(needs(StmtClass::Ddl)));
    }

    /// Build a `Huginn` around an in-memory profile carrying `policy`, exposed
    /// to the server. `write_policy` re-reads `profiles.json` first, but the
    /// synthetic id is not on disk, so it falls back to this in-memory profile
    /// — letting us exercise `require_verbs` without touching real state.
    fn huginn_with_policy(id: &str, policy: McpWritePolicy, read_only: bool) -> Huginn {
        let state = AppState::new();
        // Through `testkit::profile` rather than a full struct literal, which
        // is what this was: the literal spelled every field, so each new one on
        // `ConnectionProfile` broke it — and because this module is behind the
        // `mcp` feature, the break only ever surfaced on a build somebody
        // remembered to pass `--features mcp` to. `secret_override` had already
        // landed with it missing. Struct-update syntax keeps the three fields
        // this fixture is actually *about* visible and lets the rest default.
        state
            .profiles
            .write()
            .push(crate::state::ConnectionProfile {
                driver: crate::state::Driver::Sqlite,
                host: String::new(),
                port: 0,
                username: String::new(),
                mcp_write: policy,
                mcp_exposed: true,
                ..crate::testkit::profile(id)
            });
        let mut allowed = HashSet::new();
        allowed.insert(id.to_string());
        Huginn::new(
            Arc::new(state),
            Arc::new(Config {
                pinned: Some(allowed),
                read_only,
                max_rows: None,
                max_connections: DEFAULT_MAX_CONNECTIONS,
                read_timeout_secs: DEFAULT_READ_TIMEOUT_SECS,
                saw_allow_writes: false,
            }),
            // No bridge: these tests exercise the local path, which is what a
            // sidecar runs when no desktop app is serving. `never`, not a slot
            // that has not attached yet — that one would find a developer's
            // running app and send these requests to it.
            Arc::new(crate::bridge::client::BridgeSlot::never()),
        )
    }

    /// A model calling several tools at once used to open one pool — and, over
    /// SSH, one tunnel — per call, because each found the id absent before any
    /// of them had inserted. A local open now waits for one already in flight
    /// for the same id and then reuses its pool.
    ///
    /// Holds the lock itself rather than racing two opens: two SQLite opens are
    /// too fast to overlap reliably, and the question is only whether
    /// `open_local` takes the per-id lock at all.
    /// `run_queries` and `run_writes`' `verify`: every read answered in its
    /// slot, a failure kept to its own slot, a write refused there rather than
    /// run, and one row budget across the list.
    #[tokio::test]
    async fn a_list_of_reads_answers_each_in_its_slot_under_one_row_budget() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        let id = "t-read-many";
        let path =
            std::env::temp_dir().join(format!("huginndb-mcp-read-many-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO t (id) VALUES (1), (2), (3)")
            .execute(&pool)
            .await
            .unwrap();
        let mut huginn = huginn_with_policy(id, McpWritePolicy::Data, false);
        huginn.config = Arc::new(Config {
            pinned: Some(HashSet::from([id.to_string()])),
            read_only: false,
            max_rows: None,
            max_connections: DEFAULT_MAX_CONNECTIONS,
            read_timeout_secs: DEFAULT_READ_TIMEOUT_SECS,
            saw_allow_writes: false,
        });
        huginn
            .state
            .connections
            .write()
            .insert(id.into(), ActivePool::bare(DbPool::Sqlite(pool)));

        let out = huginn
            .read_many(
                id,
                id,
                &[
                    "SELECT id FROM t ORDER BY id".into(),
                    "SELECT * FROM missing".into(),
                    "DELETE FROM t WHERE id = 1".into(),
                    "SELECT id FROM t ORDER BY id".into(),
                    "SELECT id FROM t ORDER BY id".into(),
                ],
                McpRowCap {
                    rows: 4,
                    source: crate::state::McpRowCapSource::Connection,
                },
                ReadBudget::start(60),
            )
            .await;
        let json = serde_json::to_value(&out).unwrap();
        assert_eq!(json[0]["rows"], serde_json::json!([[1], [2], [3]]));
        let qid = |i: usize| json[i]["query_id"].as_str().unwrap_or_default().to_string();
        assert!(qid(0).starts_with("q-"), "{}", json[0]);
        assert_ne!(qid(0), qid(3), "each read is named apart");
        assert!(
            json[2].get("query_id").is_none(),
            "a refused statement was never sent, so it has no id"
        );
        assert_eq!(json[0]["truncated"], false);
        assert!(
            json[0].get("notice").is_none(),
            "an uncut result carries no notice: {}",
            json[0]
        );
        assert!(json[1]["error"].as_str().unwrap().contains("missing"));
        assert!(json[2]["error"].as_str().unwrap().contains("writes"));
        // Three of the four rows the budget allows went to the first read.
        assert_eq!(json[3]["rows"], serde_json::json!([[1]]));
        assert_eq!(json[3]["truncated"], true);
        assert_eq!(json[3]["row_limit"], 4);
        let notice = json[3]["notice"].as_str().unwrap();
        assert!(notice.contains("first 1 rows"), "{notice}");
        assert!(notice.contains("limit is 4"), "{notice}");
        assert!(notice.contains("Settings → MCP"), "{notice}");
        // The budget is spent: the last read is told why it is empty.
        assert_eq!(json[4]["rows"], serde_json::json!([]));
        assert!(
            json[4]["notice"]
                .as_str()
                .unwrap()
                .contains("earlier statements"),
            "{}",
            json[4]
        );
        // And the refused DELETE did not run.
        let Ok(DbPool::Sqlite(p)) = huginn.state.pool_for(id) else {
            unreachable!()
        };
        let (n,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM t")
            .fetch_one(&p)
            .await
            .unwrap();
        assert_eq!(n, 3);
        let _ = std::fs::remove_file(&path);
    }

    /// A huginn with one SQLite pool, for the read-time tests below.
    async fn huginn_on_sqlite(id: &str, path: &std::path::Path) -> Huginn {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
        let _ = std::fs::remove_file(path);
        let pool = SqlitePoolOptions::new()
            .max_connections(2)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query("CREATE TABLE t (id INTEGER PRIMARY KEY)")
            .execute(&pool)
            .await
            .unwrap();
        let huginn = huginn_with_policy(id, McpWritePolicy::ReadOnly, false);
        huginn
            .state
            .connections
            .write()
            .insert(id.into(), ActivePool::bare(DbPool::Sqlite(pool)));
        huginn
    }

    /// Once a call's read time is spent, what is left of the list is not sent
    /// at all — each read used to get the whole limit of its own (ADR #140).
    #[tokio::test]
    async fn reads_left_when_the_call_has_no_time_are_skipped_not_run() {
        let id = "t-read-skipped";
        let path =
            std::env::temp_dir().join(format!("huginndb-mcp-skip-{}.db", std::process::id()));
        let huginn = huginn_on_sqlite(id, &path).await;

        let spent = ReadBudget::start(0);
        let out = huginn
            .read_many(
                id,
                id,
                &["SELECT 1".into(), "SELECT 2".into()],
                cap(10, crate::state::McpRowCapSource::Connection),
                spent,
            )
            .await;
        let json = serde_json::to_value(&out).unwrap();
        for slot in json.as_array().unwrap() {
            let why = slot["skipped"].as_str().unwrap_or_default();
            assert!(why.contains("not run"), "{slot}");
            assert!(slot.get("rows").is_none(), "{slot}");
        }
        let _ = std::fs::remove_file(&path);
    }

    /// A read that runs out of time comes back in its slot with what the app
    /// knows: its id, the limit it got, and that it is still running (SQLite
    /// cannot stop a statement waiting on a lock). The sidecar's local path,
    /// end to end through `bridge::exec`.
    #[tokio::test]
    async fn a_read_out_of_time_reports_its_id_and_state_in_its_slot() {
        use sqlx::{ConnectOptions as _, Executor as _};
        let id = "t-read-timeout";
        let path =
            std::env::temp_dir().join(format!("huginndb-mcp-timeout-{}.db", std::process::id()));
        let huginn = huginn_on_sqlite(id, &path).await;
        let mut locker = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .connect()
            .await
            .unwrap();
        locker.execute("BEGIN EXCLUSIVE").await.unwrap();

        let out = huginn
            .read_many(
                id,
                id,
                &["SELECT id FROM t".into(), "SELECT 1".into()],
                cap(10, crate::state::McpRowCapSource::Connection),
                ReadBudget::start(1),
            )
            .await;
        let json = serde_json::to_value(&out).unwrap();
        let timeout = &json[0]["timeout"];
        assert_eq!(timeout["state"], "still_running", "{}", json[0]);
        assert_eq!(timeout["limit_secs"], 1);
        assert_eq!(timeout["connection_id"], id);
        assert!(timeout["query_id"].as_str().unwrap().starts_with("q-"));
        assert!(json[0]["error"]
            .as_str()
            .unwrap()
            .starts_with("the read is still running"));
        // The first read spent the call's second: the next is not sent.
        assert!(json[1].get("skipped").is_some(), "{}", json[1]);

        locker.execute("ROLLBACK").await.unwrap();
        let _ = std::fs::remove_file(&path);
    }

    /// The sidecar's whole loop for a read it no longer wants (ADR #142),
    /// end to end through `bridge::exec` on the local path: the read is in
    /// flight, `running_queries` lists it under the id its slot will report,
    /// `cancel_query` stops it, and its slot says it was stopped. A second
    /// cancel finds nothing.
    #[tokio::test]
    async fn a_read_listed_by_running_queries_is_stopped_by_cancel_query() {
        use sqlx::{ConnectOptions as _, Executor as _};
        let id = "t-cancel";
        let path =
            std::env::temp_dir().join(format!("huginndb-mcp-cancel-{}.db", std::process::id()));
        let huginn = huginn_on_sqlite(id, &path).await;
        let mut locker = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .connect()
            .await
            .unwrap();
        locker.execute("BEGIN EXCLUSIVE").await.unwrap();

        let queries = ["SELECT id FROM t".to_string()];
        let reading = huginn.read_many(
            id,
            id,
            &queries,
            cap(10, crate::state::McpRowCapSource::Connection),
            ReadBudget::start(60),
        );
        let stopping = async {
            let mut listed = serde_json::Value::Null;
            for _ in 0..50 {
                listed = huginn
                    .call(
                        BridgeRequest::ListReads {
                            connection_id: id.into(),
                        },
                        false,
                    )
                    .await
                    .unwrap();
                if listed[0]["state"] == "running" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(listed[0]["state"], "running", "{listed}");
            let query_id = listed[0]["query_id"].as_str().unwrap().to_string();
            let cancel = |query_id: String| {
                huginn.call(
                    BridgeRequest::CancelRead {
                        connection_id: id.into(),
                        query_id,
                    },
                    false,
                )
            };
            let first = cancel(query_id.clone()).await.unwrap();
            assert_eq!(first["result"], "stopped");
            query_id
        };
        let (out, query_id) = tokio::join!(reading, stopping);

        let json = serde_json::to_value(&out).unwrap();
        let error = json[0]["error"].as_str().unwrap();
        assert!(
            error.contains(&format!("{query_id} was stopped by cancel_query")),
            "{error}"
        );
        let again = huginn
            .call(
                BridgeRequest::CancelRead {
                    connection_id: id.into(),
                    query_id,
                },
                false,
            )
            .await
            .unwrap();
        assert_eq!(again["result"], "not_found", "it already ended");

        locker.execute("ROLLBACK").await.unwrap();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn read_timeout_secs_defaults_under_the_client_and_never_passes_the_app() {
        let secs = |a: &[&str]| Config::from_args(&args(a)).read_timeout_secs;
        assert_eq!(secs(&[]), DEFAULT_READ_TIMEOUT_SECS);
        assert_eq!(secs(&["--read-timeout-secs", "50"]), 50);
        assert_eq!(secs(&["--read-timeout-secs=90"]), 90);
        assert_eq!(
            secs(&["--read-timeout-secs", "3600"]),
            crate::state::DEFAULT_MCP_TIMEOUT_SECS,
            "it fits the client's wait; it cannot lengthen a read"
        );
        assert_eq!(
            secs(&["--read-timeout-secs", "0"]),
            DEFAULT_READ_TIMEOUT_SECS
        );
        assert_eq!(
            secs(&["--read-timeout-secs", "soon"]),
            DEFAULT_READ_TIMEOUT_SECS
        );

        // A fresh budget asks for all of itself, not a second less.
        assert_eq!(ReadBudget::start(180).remaining_secs(), Some(180));
        assert_eq!(ReadBudget::start(1).remaining_secs(), Some(1));
        assert_eq!(ReadBudget::start(0).remaining_secs(), None);
    }

    #[tokio::test]
    async fn a_local_open_waits_for_one_already_in_flight_for_the_same_id() {
        // Its own temp file: tests in this module run concurrently.
        let path = std::env::temp_dir().join("huginndb_mcp_single_flight_test.db");
        let _ = std::fs::remove_file(&path);
        std::fs::File::create(&path).unwrap();
        let id = "single-flight";
        let huginn = huginn_with_policy(id, McpWritePolicy::default(), true);
        let profile = crate::state::ConnectionProfile {
            driver: crate::state::Driver::Sqlite,
            host: String::new(),
            port: 0,
            username: String::new(),
            database: path.to_string_lossy().into_owned(),
            ..crate::testkit::profile(id)
        };

        let lock = huginn.state.open_lock(id);
        let in_flight = lock.lock().await;
        let opening = huginn.open_local(profile.clone());
        tokio::pin!(opening);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut opening)
                .await
                .is_err(),
            "a second opener must wait for the first instead of dialling its own pool"
        );
        assert!(!huginn.state.connections.read().contains(id));

        drop(in_flight);
        opening.await.unwrap();
        assert!(huginn.state.connections.read().contains(id));

        huginn.close_local(id).await;
        let _ = std::fs::remove_file(&path);
    }

    /// The bug this guards: with the bridge attached and the app gone, every
    /// tool call failed with "ensure_connected must be handled by the caller"
    /// instead of falling back to this process's own pool, as everything around
    /// it promised. An app that quit must hand the decision back (`None`), so
    /// `ensure_connected` goes on to open a local pool.
    ///
    /// Aimed at `ensure_via_bridge` rather than `ensure_connected` because the
    /// latter checks exposure against the real `profiles.json` (convention #52).
    #[tokio::test]
    async fn an_app_that_quit_hands_the_open_back_to_this_process() {
        use crate::bridge::client::test_support::{fake_app, AfterHello};
        use crate::bridge::client::{BridgeClient, BridgeSlot};
        // Before giving up on the app the call re-reads the discovery file; on
        // a machine where HuginnDB is running it would reach that real app.
        // Never send a test's requests there. (`--features canary` points the
        // lookup at a directory no running app publishes into.)
        if crate::bridge::read_discovery().is_some() {
            eprintln!("skipped: a real HuginnDB bridge is published on this machine");
            return;
        }
        let port = fake_app(AfterHello::Quit).await;
        let client = BridgeClient::connect_to_for_test(port, "t").await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let huginn = Huginn {
            bridge: Arc::new(BridgeSlot::attached_for_test(client)),
            ..huginn_with_policy("t-fallback", McpWritePolicy::ReadOnly, false)
        };
        assert!(
            huginn.ensure_via_bridge("t-fallback").await.is_none(),
            "an unreachable app must hand the open back, not fail it"
        );
    }

    /// With the app lock on and no app serving the bridge, the sidecar has no
    /// way to unlock: every path refuses with the "locked" message rather
    /// than reaching a database — even one, like this SQLite file, that needs
    /// no password (ADR #118).
    #[tokio::test]
    async fn the_sidecar_alone_refuses_while_the_app_is_locked() {
        let huginn = huginn_with_policy("t-locked", McpWritePolicy::ReadOnly, false);
        crate::vault::force_locked_on_this_thread(Some(true));
        let refused = huginn
            .call(
                BridgeRequest::ListDatabases {
                    connection_id: "t-locked".into(),
                },
                false,
            )
            .await
            .unwrap_err()
            .to_string();
        let listing = if crate::bridge::read_discovery().is_none() {
            Some(
                huginn
                    .list_connections()
                    .await
                    .unwrap_err()
                    .message
                    .to_string(),
            )
        } else {
            // A real, unlocked HuginnDB is publishing its bridge on this
            // machine; the listing would rightly go ahead.
            None
        };
        crate::vault::force_locked_on_this_thread(None);
        assert!(refused.starts_with(crate::error::LOCKED_TAG), "{refused}");
        if let Some(listing) = listing {
            assert!(listing.starts_with(crate::error::LOCKED_TAG), "{listing}");
        }
    }

    // -----------------------------------------------------------------------
    // What `list_connections` and `describe_table` announce must be what is
    // then enforced, for every pairing of a managed policy and a write policy
    // -----------------------------------------------------------------------

    const MATRIX_VERBS: [(Verbs, &str); 5] = [
        (Verbs::SELECT, "select"),
        (Verbs::INSERT, "insert"),
        (Verbs::UPDATE, "update"),
        (Verbs::DELETE, "delete"),
        (Verbs::DDL, "ddl"),
    ];

    /// A sidecar whose one SQLite connection has `write` as its MCP write
    /// policy, under a managed policy giving the running account one rule
    /// over every server with `rule` spliced into it. `None` when the account
    /// has no name to assign a role to (an exotic CI runner).
    fn huginn_under_policy(id: &str, write: McpWritePolicy, rule: &str) -> Option<Huginn> {
        let user = crate::policy::current_user();
        if user.is_empty() {
            return None;
        }
        let text = format!(
            r#"{{ "version": 1, "defaultRole": "none", "users": {{ {user:?}: "r" }},
                 "roles": {{ "none": {{}}, "r": {{ "rules": [{{ "endpoint": "*", {rule} }}] }} }} }}"#
        );
        let (doc, _) = crate::policy::model::PolicyDoc::parse(&text).expect("test policy parses");
        let huginn = huginn_with_policy(id, write, false);
        *huginn.state.policy.write() = crate::policy::PolicyState::Active {
            doc: Arc::new(doc),
            source: "test".into(),
            warnings: Vec::new(),
        };
        Some(huginn)
    }

    /// The verbs a `policy_limits` JSON says are left, or what `write`
    /// promises when it has no `can`.
    fn announced(limits: &serde_json::Value, write: McpWritePolicy) -> Verbs {
        match limits.get("can").and_then(|c| c.as_array()) {
            None => write.verbs(),
            Some(can) => MATRIX_VERBS
                .iter()
                .filter(|(_, n)| can.iter().any(|c| c == n))
                .fold(Verbs::NONE, |all, (v, _)| all | *v),
        }
    }

    fn as_json<T: serde::Serialize>(v: Option<T>) -> serde_json::Value {
        serde_json::to_value(v).unwrap()
    }

    #[test]
    fn what_a_connection_announces_is_what_is_enforced() {
        use crate::policy::{require, Need, Subject};
        let ai_sets = [
            r#""ai": ["select"]"#,
            r#""ai": ["select", "insert", "update"]"#,
            r#""ai": ["select", "insert", "update", "delete", "ddl", "monitor"]"#,
        ];
        let human = r#""human": ["select", "insert", "update", "delete", "ddl", "monitor"]"#;
        for ai in ai_sets {
            for write in [
                McpWritePolicy::ReadOnly,
                McpWritePolicy::Data,
                McpWritePolicy::Full,
            ] {
                let id = "t-matrix-conn";
                let Some(huginn) = huginn_under_policy(id, write, &format!("{human}, {ai}")) else {
                    return;
                };
                let profile = huginn.state.profiles.read()[0].clone();
                let limits = as_json(permissions::connection_limits(
                    crate::policy::ai_access(&huginn.state, &profile),
                    write,
                ));
                let said = announced(&limits, write);
                for (verb, name) in MATRIX_VERBS {
                    let allowed = huginn.require_verbs(id, verb).is_ok()
                        && require(&huginn.state, id, &Need::FreeSql(verb), Subject::Ai).is_ok();
                    assert_eq!(
                        said.contains(verb),
                        allowed,
                        "{ai} × {write:?}: {name} ({limits})"
                    );
                }
                let monitor = require(&huginn.state, id, &Need::Monitor, Subject::Ai).is_ok();
                assert_eq!(
                    limits.get("monitor").is_none(),
                    monitor,
                    "{ai} × {write:?}: monitor"
                );
            }
        }
    }

    #[test]
    fn a_scoped_rule_announces_no_free_queries_and_is_held_to_it() {
        use crate::policy::{require, Need, Subject};
        let id = "t-matrix-scoped";
        let Some(huginn) = huginn_under_policy(
            id,
            McpWritePolicy::Full,
            r#""relations": { "allow": ["invoices"] },
               "human": ["select", "insert"], "ai": ["select", "insert"]"#,
        ) else {
            return;
        };
        let profile = huginn.state.profiles.read()[0].clone();
        let limits = as_json(permissions::connection_limits(
            crate::policy::ai_access(&huginn.state, &profile),
            McpWritePolicy::Full,
        ));
        assert_eq!(limits["free_queries"], "none", "{limits}");
        assert!(require(
            &huginn.state,
            id,
            &Need::FreeSql(Verbs::SELECT),
            Subject::Ai
        )
        .is_err());
    }

    #[test]
    fn what_a_relation_announces_is_what_is_enforced() {
        use crate::policy::{require, Need, Subject};
        let columns: Vec<String> = ["id", "number", "total", "secret"]
            .map(String::from)
            .to_vec();
        for write in [
            McpWritePolicy::ReadOnly,
            McpWritePolicy::Data,
            McpWritePolicy::Full,
        ] {
            let id = "t-matrix-rel";
            let Some(huginn) = huginn_under_policy(
                id,
                write,
                r#""relations": { "allow": ["invoices"] },
                   "human": ["select", "insert", "update", "delete"],
                   "ai": ["select", "insert", "update"],
                   "columns": { "insert": ["number", "tot*"], "update": ["number"] }"#,
            ) else {
                return;
            };
            for table in ["invoices", "payroll"] {
                let limits = as_json(permissions::relation_limits(
                    crate::policy::ai_relation_access(&huginn.state, id, None, table, &columns),
                    write,
                ));
                let said = announced(&limits, write);
                for (verb, name) in MATRIX_VERBS {
                    let allowed = huginn.require_verbs(id, verb).is_ok()
                        && require(
                            &huginn.state,
                            id,
                            &Need::Relation {
                                schema: None,
                                name: table.into(),
                                verbs: verb,
                            },
                            Subject::Ai,
                        )
                        .is_ok();
                    assert_eq!(
                        said.contains(verb),
                        allowed,
                        "{table} × {write:?}: {name} ({limits})"
                    );
                }
                for (verb, key) in [(Verbs::INSERT, "insert"), (Verbs::UPDATE, "update")] {
                    if !said.contains(verb) {
                        continue;
                    }
                    let listed = limits["writable_columns"][key].as_array().cloned();
                    for column in &columns {
                        let allowed = require(
                            &huginn.state,
                            id,
                            &Need::Columns {
                                schema: None,
                                name: table.into(),
                                verb,
                                columns: vec![column.clone()],
                            },
                            Subject::Ai,
                        )
                        .is_ok();
                        let announced = listed
                            .as_ref()
                            .is_none_or(|l| l.iter().any(|c| c == column.as_str()));
                        assert_eq!(announced, allowed, "{table} × {write:?}: {key} {column}");
                    }
                }
            }
            // Nothing a rule hides is spelled out: no patterns, no other table.
            let invoices = as_json(permissions::relation_limits(
                crate::policy::ai_relation_access(&huginn.state, id, None, "invoices", &columns),
                write,
            ))
            .to_string();
            assert!(
                !invoices.contains("tot*") && !invoices.contains("payroll"),
                "{invoices}"
            );
        }
    }

    #[test]
    fn require_verbs_enforces_per_connection_policy() {
        let ro = huginn_with_policy("t-ro", McpWritePolicy::ReadOnly, false);
        assert!(ro.require_verbs("t-ro", needs(StmtClass::Read)).is_ok());
        assert!(ro
            .require_verbs("t-ro", needs(StmtClass::DataWrite))
            .is_err());
        assert!(ro.require_verbs("t-ro", needs(StmtClass::Ddl)).is_err());

        let data = huginn_with_policy("t-data", McpWritePolicy::Data, false);
        assert!(data.require_verbs("t-data", needs(StmtClass::Read)).is_ok());
        assert!(data
            .require_verbs("t-data", needs(StmtClass::DataWrite))
            .is_ok());
        assert!(data.require_verbs("t-data", needs(StmtClass::Ddl)).is_err());

        let full = huginn_with_policy("t-full", McpWritePolicy::Full, false);
        assert!(full
            .require_verbs("t-full", needs(StmtClass::DataWrite))
            .is_ok());
        assert!(full.require_verbs("t-full", needs(StmtClass::Ddl)).is_ok());
    }

    /// The sidecar-side half of the escalation guard, spelled out as the pair
    /// of steps `run_query` actually performs: classify, then require.
    ///
    /// Before the grammar gained DDL this could not go wrong, because every
    /// mongosh write was `DataWrite` and `data` was the right answer. It can now.
    #[test]
    fn mongo_ddl_through_run_query_needs_full() {
        use crate::db::classify::classify_statement;

        let data = huginn_with_policy("t-data", McpWritePolicy::Data, false);
        let full = huginn_with_policy("t-full", McpWritePolicy::Full, false);

        for sql in [
            "db.users.createIndex({a: 1})",
            "db.users.dropIndex(\"a_1\")",
            "db.users.drop()",
            "db.users.renameCollection(\"clients\")",
        ] {
            let class = classify_statement(sql);
            assert_eq!(class, StmtClass::Ddl, "{sql}");
            assert!(
                data.require_verbs("t-data", needs(class)).is_err(),
                "a `data` connection must not reach {sql}"
            );
            assert!(full.require_verbs("t-full", needs(class)).is_ok(), "{sql}");
        }

        // ...and the DML it must not drag with it.
        let class = classify_statement("db.users.insertOne({a: 1})");
        assert_eq!(class, StmtClass::DataWrite);
        assert!(data.require_verbs("t-data", needs(class)).is_ok());
    }

    /// A `db.…` statement the grammar cannot read is refused saying so, with
    /// the parser's reason — not as a write. `.explain()` keeps its own hint,
    /// and readable statements and SQL get no such refusal.
    #[test]
    fn an_unreadable_mongo_statement_is_refused_as_unreadable_not_as_a_write() {
        let msg = unreadable_mongo("db.workUnit.find({ code: /^A/ }).toArray()").unwrap();
        assert!(msg.contains("could not be read"), "{msg}");
        assert!(msg.contains("not refused for writing"), "{msg}");
        assert!(!msg.contains("run_write"), "{msg}");
        assert!(unreadable_mongo("db.t.find({}).explain()").is_none());
        assert!(unreadable_mongo("db.t.find({a: 1}).sort({a: -1})").is_none());
        assert!(unreadable_mongo("db.t.deleteOne({a: 1})").is_none());
        assert!(unreadable_mongo("SELECT 1").is_none());
    }

    /// A MongoDB `.explain()` stays refused by `run_query` — the grammar has
    /// no such method, so it is still the strictest tier — but it is told to
    /// use `pulse_explain`, not `run_write`. The statement is the one a real
    /// user's agent sent, which is how this was found.
    #[test]
    fn mongo_explain_is_refused_with_a_pointer_to_pulse_explain() {
        let seen = "db.productionOrderActivity.explain('executionStats').aggregate([\
                    {$match:{tsStart:{$gt:0}}},{$group:{_id:'$productionOrder'}},\
                    {$skip:0},{$limit:30}])";
        assert_ne!(
            crate::db::classify::classify_statement(seen),
            StmtClass::Read
        );
        for sql in [
            seen,
            "db.t.find({a: 1}).explain()",
            "db.t.explain (\"queryPlanner\").find({})",
            "// why is this slow?\ndb.t.find({}).explain('executionStats')",
        ] {
            assert!(is_mongo_explain(sql), "{sql}");
        }
        // Not Mongo, or not a call: the generic message still applies.
        for sql in [
            "EXPLAIN SELECT * FROM t",
            "db.t.updateOne({_id: 1}, {$set: {explain: 1}})",
            "db.t.find({}).explained",
            "UPDATE t SET note = 'db.t.explain()'",
        ] {
            assert!(!is_mongo_explain(sql), "{sql}");
        }
        assert!(MONGO_EXPLAIN_HINT.contains("pulse_explain"));
        assert!(!MONGO_EXPLAIN_HINT.contains("run_write"));
    }

    /// `verbosity` maps onto MongoDB's own names and refuses the rest rather
    /// than quietly answering a different question.
    #[test]
    fn pulse_explain_verbosity_maps_to_a_mode() {
        use crate::pulse::ExplainMode;
        assert_eq!(explain_mode(None).unwrap(), ExplainMode::Plan);
        assert_eq!(explain_mode(Some("")).unwrap(), ExplainMode::Plan);
        assert_eq!(
            explain_mode(Some("queryPlanner")).unwrap(),
            ExplainMode::Plan
        );
        assert_eq!(
            explain_mode(Some("executionStats")).unwrap(),
            ExplainMode::Execution
        );
        assert!(explain_mode(Some("allPlansExecution")).is_err());
        assert!(explain_mode(Some("analyze")).is_err());
    }

    /// The availability half: a `read-only` MongoDB connection must be able to
    /// read. It could not when the tier came from the SQL keyword heuristic,
    /// which is what every bridged Mongo statement fell through to.
    #[test]
    fn a_read_only_mongo_connection_can_still_read() {
        let ro = huginn_with_policy("t-ro", McpWritePolicy::ReadOnly, false);
        for sql in [
            "db.users.find({})",
            "db.users.aggregate([{$match: {a: 1}}])",
            "db.users.countDocuments({})",
        ] {
            let class = crate::db::classify::classify_statement(sql);
            assert_eq!(class, StmtClass::Read, "{sql}");
            assert!(ro.require_verbs("t-ro", needs(class)).is_ok(), "{sql}");
        }
    }

    #[test]
    fn read_only_kill_switch_overrides_full_policy() {
        // Even a `full` connection is forced read-only when --read-only is set.
        let killed = huginn_with_policy("t-kill", McpWritePolicy::Full, true);
        assert!(killed
            .require_verbs("t-kill", needs(StmtClass::Read))
            .is_ok());
        assert!(killed
            .require_verbs("t-kill", needs(StmtClass::DataWrite))
            .is_err());
        assert!(killed
            .require_verbs("t-kill", needs(StmtClass::Ddl))
            .is_err());
    }

    // --- which database a call addresses -------------------------------------
    //
    // A named database used to be honoured on MongoDB only. On every SQL
    // driver it was dropped, and the call answered from the connection's own
    // database as if it were the one asked for — on a server holding one
    // application's database per customer, with the same tables in each, that
    // is another customer's rows under this one's name. These pin the rule.

    #[test]
    fn a_sql_connection_honours_a_named_database_instead_of_dropping_it() {
        use crate::state::Driver;
        for driver in [Driver::MsSql, Driver::Mysql, Driver::Postgres] {
            assert_eq!(
                target_of(driver, "app_a", None, Some("app_b")),
                Ok(Target::SqlDatabase("app_b")),
                "{driver:?}"
            );
            // No database bound at all: every named one is a view.
            assert_eq!(
                target_of(driver, "", None, Some("app_b")),
                Ok(Target::SqlDatabase("app_b")),
                "{driver:?}"
            );
            // The one it is bound to needs no second pool.
            assert_eq!(
                target_of(driver, "app_a", None, Some("app_a")),
                Ok(Target::Connection),
                "{driver:?}"
            );
            assert_eq!(
                target_of(driver, "app_a", None, None),
                Ok(Target::Connection)
            );
            assert_eq!(
                target_of(driver, "app_a", None, Some("  ")),
                Ok(Target::Connection)
            );
            // On SQL `schema` is a namespace inside the database, never one.
            assert_eq!(
                target_of(driver, "app_a", Some("dbo"), None),
                Ok(Target::Connection)
            );
        }
    }

    #[test]
    fn mongo_takes_the_database_from_either_argument_but_not_two_different_ones() {
        use crate::state::Driver;
        assert_eq!(
            target_of(Driver::Mongo, "", Some("shop"), None),
            Ok(Target::MongoDatabase("shop"))
        );
        assert_eq!(
            target_of(Driver::Mongo, "", None, Some("shop")),
            Ok(Target::MongoDatabase("shop"))
        );
        assert_eq!(
            target_of(Driver::Mongo, "", Some("shop"), Some("shop")),
            Ok(Target::MongoDatabase("shop"))
        );
        assert!(target_of(Driver::Mongo, "", Some("shop"), Some("crm")).is_err());
        assert_eq!(
            target_of(Driver::Mongo, "", None, None),
            Ok(Target::Connection)
        );
    }

    #[test]
    fn sqlite_refuses_a_named_database_rather_than_answering_from_its_file() {
        use crate::state::Driver;
        assert!(target_of(Driver::Sqlite, "/tmp/a.db", None, Some("other")).is_err());
        assert_eq!(
            target_of(Driver::Sqlite, "/tmp/a.db", Some("main"), None),
            Ok(Target::Connection)
        );
    }

    /// With the desktop app serving the connector, this process holds no pool,
    /// and a SQL view is opened by the app when the request reaches it — so the
    /// sidecar only names it, and opens nothing of its own.
    #[tokio::test]
    async fn a_named_sql_database_resolves_to_its_view_without_a_local_pool() {
        let huginn = huginn_with_policy("srv", McpWritePolicy::ReadOnly, false);
        {
            let mut profiles = huginn.state.profiles.write();
            let p = profiles.iter_mut().find(|p| p.id == "srv").unwrap();
            p.driver = crate::state::Driver::MsSql;
            p.database = "app_a".into();
        }
        let target = huginn
            .resolve_target("srv", Some("dbo"), Some("app_b"))
            .await
            .unwrap();
        assert_eq!(target, "srv::db::app_b");
        assert!(!huginn.state.connections.read().contains("srv::db::app_b"));
        assert_eq!(
            huginn
                .resolve_target("srv", Some("dbo"), Some("app_a"))
                .await
                .unwrap(),
            "srv"
        );
    }

    /// The other half of the same failure: a client guessed a `database`
    /// argument a tool did not have, serde dropped it, and the tool answered
    /// without it. Every argument shape now names the field it does not know.
    #[test]
    fn an_argument_a_tool_does_not_take_is_refused_not_dropped() {
        use serde_json::json;
        let err = serde_json::from_value::<args::Browse>(json!({
            "connection_id": "srv",
            "table": "customers",
            "databse": "app_b",
        }))
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown field `databse`"), "{err}");
        assert!(serde_json::from_value::<args::Script>(json!({
            "connection_id": "srv",
            "sql": "SELECT 1",
            "database": "app_b",
        }))
        .is_err());
        // And the tools that do take it still parse it.
        let browse = serde_json::from_value::<args::Browse>(json!({
            "connection_id": "srv",
            "table": "customers",
            "database": "app_b",
        }))
        .unwrap();
        assert_eq!(browse.database.as_deref(), Some("app_b"));
        let tables = serde_json::from_value::<args::Tables>(json!({
            "connection_id": "srv",
            "database": "app_b",
        }))
        .unwrap();
        assert_eq!(tables.database.as_deref(), Some("app_b"));
    }

    async fn mongo_client() -> mongodb::Client {
        // Parsing + `with_options` only validate and spawn the driver's
        // background monitor tasks — no reachable server is required.
        let options = mongodb::options::ClientOptions::parse("mongodb://127.0.0.1:1")
            .await
            .expect("valid connection string");
        mongodb::Client::with_options(options).expect("client construction is lazy")
    }

    /// Regression test for the bug reported against a real `data`-policy Mongo
    /// connection: `write_policy` must be checked against the *profile* id
    /// (`a.connection_id`), never against `resolve_target`'s resolved
    /// pool id. For a multi-database Mongo connection (empty top-level
    /// `database`, `list_connections`' `database: ""`), a table/query call
    /// naming a `schema`/`database` resolves to the synthetic per-database id
    /// `<connection_id>::db::<name>` (`database_view_id`) — which is never a
    /// key in `profiles.json`. Checking the policy against that id used to
    /// make `write_policy` miss the lookup and silently fall back to
    /// `ReadOnly`, blocking every write on a `data`/`full` connection the
    /// moment the caller named a specific database.
    #[tokio::test]
    async fn write_policy_is_checked_against_the_real_connection_not_the_mongo_db_binding() {
        let huginn = huginn_with_policy("mongo-conn", McpWritePolicy::Data, false);
        huginn
            .state
            .profiles
            .write()
            .iter_mut()
            .filter(|p| p.id == "mongo-conn")
            .for_each(|p| p.driver = crate::state::Driver::Mongo);
        let client = mongo_client().await;
        huginn.state.connections.write().insert(
            "mongo-conn".to_string(),
            ActivePool::bare(DbPool::Mongo(crate::state::MongoConn {
                client,
                database: None,
                sockets: Default::default(),
            })),
        );

        let target = huginn
            .resolve_target("mongo-conn", Some("iMesPyme"), None)
            .await
            .unwrap();
        assert_eq!(target, "mongo-conn::db::iMesPyme");

        // The bug: `require_verbs(&target, ...)` would find no profile named
        // `"mongo-conn::db::iMesPyme"` and default to ReadOnly.
        assert!(
            huginn
                .require_verbs(&target, needs(StmtClass::DataWrite))
                .is_err(),
            "sanity check: the synthetic id is never a profile id"
        );

        // The fix: callers gate on the real connection id, which does carry
        // the connection's actual `data` policy.
        assert!(huginn
            .require_verbs("mongo-conn", needs(StmtClass::DataWrite))
            .is_ok());
    }

    /// Exercises the exact classifier `run_query` uses to gate MongoDB
    /// statements: `MongoOp::is_read()` on the parsed statement, not
    /// `db::sql::is_read_only`'s plain-SQL keyword match (which never
    /// recognises mongosh syntax and used to reject every Mongo read).
    #[test]
    fn mongo_run_query_gate_classifies_reads_and_writes() {
        use crate::db::mongo::shell::parse;

        for read in [
            "db.users.find({})",
            "db.users.findOne({_id: 1})",
            "db.users.aggregate([{$match: {a: 1}}])",
            "db.users.countDocuments({})",
            "db.users.distinct('name')",
        ] {
            assert!(
                parse(read).unwrap().op.is_read(),
                "expected read-only: {read:?}"
            );
        }

        for write in [
            "db.users.insertOne({a: 1})",
            "db.users.updateOne({}, {$set: {a: 1}})",
            "db.users.deleteMany({})",
            "db.users.replaceOne({}, {a: 1})",
        ] {
            assert!(
                !parse(write).unwrap().op.is_read(),
                "expected write: {write:?}"
            );
        }
    }

    /// Some MCP clients serialize `limit`/`offset` as JSON strings despite
    /// the advertised `integer` schema — `browse_table` used to hard-reject
    /// those calls with an opaque deserialization error.
    #[test]
    fn browse_args_accept_limit_as_number_or_string() {
        let from_number: args::Browse =
            serde_json::from_str(r#"{"connection_id":"c","table":"t","limit":200}"#).unwrap();
        assert_eq!(from_number.limit, Some(200));

        let from_string: args::Browse =
            serde_json::from_str(r#"{"connection_id":"c","table":"t","limit":"200"}"#).unwrap();
        assert_eq!(from_string.limit, Some(200));

        let absent: args::Browse =
            serde_json::from_str(r#"{"connection_id":"c","table":"t"}"#).unwrap();
        assert_eq!(absent.limit, None);

        let explicit_null: args::Browse =
            serde_json::from_str(r#"{"connection_id":"c","table":"t","limit":null}"#).unwrap();
        assert_eq!(explicit_null.limit, None);

        let invalid: Result<args::Browse, _> =
            serde_json::from_str(r#"{"connection_id":"c","table":"t","limit":"not-a-number"}"#);
        assert!(invalid.is_err());
    }

    /// End-to-end exercise of the Tauri-independent `_inner` data path against
    /// a real (file-backed) SQLite database — the first coverage of the `db`
    /// layer without the GUI (roadmap testing item). Uses a temp file rather
    /// than `sqlite::memory:` so the schema is shared across pooled
    /// connections.
    #[tokio::test]
    async fn sqlite_inner_data_path_end_to_end() {
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

        let path = std::env::temp_dir().join("huginndb_mcp_inner_test.db");
        let _ = std::fs::remove_file(&path);
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE widget (id INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO widget (name) VALUES ('alpha'), ('beta'), ('gamma')")
            .execute(&pool)
            .await
            .unwrap();

        let state = AppState::new();
        state.connections.write().insert(
            "test-conn".to_string(),
            ActivePool::bare(DbPool::Sqlite(pool)),
        );

        // list_tables_inner sees the table.
        let tables = schema::list_tables_inner(&state, "test-conn")
            .await
            .unwrap();
        assert!(tables.iter().any(|t| t.name == "widget"));

        // execute_with_state runs a read through the NoopSink path.
        let res = query::execute_with_state(
            &NoopSink,
            &state,
            "test-conn",
            "SELECT COUNT(*) AS n FROM widget",
        )
        .await
        .unwrap();
        assert_eq!(res.rows.len(), 1);

        // fetch_table_data_inner paginates + counts.
        let page = query::fetch_table_data_inner(
            &NoopSink,
            &state,
            query::TableQuery {
                connection_id: "test-conn".to_string(),
                schema: None,
                table: "widget".to_string(),
                limit: 10,
                offset: 0,
                order: Vec::new(),
                filter: Default::default(),
                projection: None,
                collation: None,
                hint: None,
                with_count: true,
                trim_above: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total, Some(3));
        assert_eq!(page.rows.len(), 3);

        let _ = std::fs::remove_file(&path);
    }

    /// End-to-end exercise of both insert paths against a real (file-backed)
    /// SQLite database, through the same `_inner` cores the GUI and the bridge
    /// call.
    ///
    /// Its reason to exist is the refactor that folded `insert_row_inner` onto
    /// `commands::insert`'s shared statement builder: the builder itself is
    /// covered by pure tests, but nothing exercised the single-row path end to
    /// end, so "the statement still reads the same" was the only evidence that
    /// it still *worked*. The two paths are asserted side by side because the
    /// whole point of sharing the builder is that they agree.
    ///
    /// Its own temp file, deliberately not the one the tests above use: they
    /// run concurrently in one process and would fight over it.
    #[tokio::test]
    async fn sqlite_insert_paths_end_to_end() {
        use crate::commands::insert::insert_rows_inner;
        use crate::commands::query::{insert_row_inner, RowValue};
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

        let path = std::env::temp_dir().join("huginndb_mcp_insert_paths_test.db");
        let _ = std::fs::remove_file(&path);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE widget (id INTEGER PRIMARY KEY, name TEXT NOT NULL, \
             qty INTEGER, note TEXT DEFAULT 'unset')",
        )
        .execute(&pool)
        .await
        .unwrap();

        let state = AppState::new();
        state.connections.write().insert(
            "test-conn".to_string(),
            ActivePool::bare(DbPool::Sqlite(pool)),
        );

        let rv = |column: &str, value: &str| RowValue {
            column: column.to_string(),
            value: Some(value.to_string()),
            column_type: None,
        };

        // Single row, through the path the grid's draft row uses. SQLite
        // reports the generated rowid.
        let returned = insert_row_inner(
            &NoopSink,
            &state,
            "test-conn".to_string(),
            None,
            "widget".to_string(),
            Some("id".to_string()),
            vec![rv("name", "alpha"), rv("qty", "1")],
        )
        .await
        .unwrap();
        assert_eq!(returned, serde_json::json!(1));

        // Many rows, through the pasted-JSON path, into the same table.
        let summary = insert_rows_inner(
            &NoopSink,
            &state,
            "test-conn".to_string(),
            None,
            "widget".to_string(),
            r#"[{"name":"beta","qty":2},{"name":"gamma","qty":null}]"#.to_string(),
        )
        .await
        .unwrap();
        assert_eq!(summary.inserted, 2);
        assert_eq!(summary.statements, 1);
        assert_eq!(summary.columns, vec!["name".to_string(), "qty".to_string()]);

        let page = query::fetch_table_data_inner(
            &NoopSink,
            &state,
            query::TableQuery {
                connection_id: "test-conn".to_string(),
                schema: None,
                table: "widget".to_string(),
                limit: 10,
                offset: 0,
                order: Vec::new(),
                filter: Default::default(),
                projection: None,
                collation: None,
                hint: None,
                with_count: true,
                trim_above: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(page.total, Some(3));
        // A column nobody named takes its database default rather than NULL —
        // the semantics that make refusing a heterogeneous paste the right call.
        let note_idx = page.columns.iter().position(|c| c.name == "note").unwrap();
        assert!(page
            .rows
            .iter()
            .all(|r| r[note_idx] == serde_json::json!("unset")));
        // ...while an explicit JSON null really is a SQL NULL.
        let qty_idx = page.columns.iter().position(|c| c.name == "qty").unwrap();
        assert!(page.rows.iter().any(|r| r[qty_idx].is_null()));

        // A key the table does not have is refused by name, and nothing lands.
        let err = insert_rows_inner(
            &NoopSink,
            &state,
            "test-conn".to_string(),
            None,
            "widget".to_string(),
            r#"{"name":"delta","nmae":"typo"}"#.to_string(),
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("nmae"), "{err}");

        let _ = std::fs::remove_file(&path);
    }

    /// End-to-end exercise of the whole view lifecycle against a real
    /// (file-backed) SQLite database, through the same `_inner` cores the MCP
    /// tools call.
    ///
    /// SQLite is the ideal driver for this: no server, no fixtures, and it takes
    /// the *hardest* path in `build_view_ddl` — it has neither `CREATE OR
    /// REPLACE VIEW` nor `ALTER VIEW`, so every change is a drop-and-recreate
    /// whose statement order matters (emit them the other way round and the
    /// second statement destroys what the first just built).
    ///
    /// Its own temp file, deliberately not the one
    /// `sqlite_inner_data_path_end_to_end` uses: the two run concurrently in one
    /// process and would fight over it.
    #[tokio::test]
    async fn sqlite_view_lifecycle_end_to_end() {
        use crate::commands::view::{
            drop_view_inner, get_any_view_definition_inner, save_any_view_inner, ViewSaveRequest,
        };
        use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};

        let path = std::env::temp_dir().join("huginndb_mcp_view_lifecycle_test.db");
        let _ = std::fs::remove_file(&path);
        let opts = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE widget (id INTEGER PRIMARY KEY, name TEXT NOT NULL, ok INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO widget (name, ok) VALUES ('alpha', 1), ('beta', 0)")
            .execute(&pool)
            .await
            .unwrap();

        let state = AppState::new();
        state.connections.write().insert(
            "test-conn".to_string(),
            ActivePool::bare(DbPool::Sqlite(pool)),
        );

        let request =
            |name: &str, query: &str, rename_from: Option<&str>, preview: bool| ViewSaveRequest {
                connection_id: "test-conn".to_string(),
                schema: None,
                name: name.to_string(),
                query: query.to_string(),
                rename_from: rename_from.map(str::to_string),
                view_on: None,
                preview,
            };

        // A table is not a view: `describe_table`'s view half stays absent, and
        // that is an answer rather than an error.
        assert!(
            get_any_view_definition_inner(&state, "test-conn", None, "widget")
                .await
                .unwrap()
                .is_none()
        );

        // Create. `original` is absent, so this is a plain CREATE — one
        // statement, no drop-and-recreate.
        let created = save_any_view_inner(
            &NoopSink,
            &state,
            &request(
                "ok_widgets",
                "SELECT id, name FROM widget WHERE ok = 1",
                None,
                false,
            ),
        )
        .await
        .unwrap();
        assert!(created.applied);
        assert!(!created.drop_and_recreate);
        assert_eq!(created.statements.len(), 1);

        // The body reads back, stripped of its `CREATE VIEW ... AS` header.
        let body = get_any_view_definition_inner(&state, "test-conn", None, "ok_widgets")
            .await
            .unwrap()
            .expect("the view exists");
        assert_eq!(
            body.query.as_deref(),
            Some("SELECT id, name FROM widget WHERE ok = 1")
        );
        // SQL drivers fill only `query` — no Mongo fields leak in.
        assert!(body.view_on.is_none() && body.pipeline.is_none());

        // And it is a working relation, not just a catalog row.
        let rows = query::execute_with_state(
            &NoopSink,
            &state,
            "test-conn",
            "SELECT COUNT(*) AS n FROM ok_widgets",
        )
        .await
        .unwrap();
        assert_eq!(rows.rows.len(), 1);

        // Preview a redefinition: statements are built, nothing runs.
        let preview = save_any_view_inner(
            &NoopSink,
            &state,
            &request("ok_widgets", "SELECT id FROM widget", None, true),
        )
        .await
        .unwrap();
        assert!(!preview.applied);
        assert!(
            preview.drop_and_recreate,
            "SQLite always drops and recreates"
        );
        assert_eq!(preview.statements.len(), 2);
        assert!(preview.statements[0].starts_with("DROP VIEW"));
        assert!(
            preview.statements[1].starts_with("CREATE VIEW"),
            "order is load-bearing: recreating before dropping destroys the new view"
        );
        // The database is untouched by a dry run.
        assert_eq!(
            get_any_view_definition_inner(&state, "test-conn", None, "ok_widgets")
                .await
                .unwrap()
                .and_then(|b| b.query)
                .as_deref(),
            Some("SELECT id, name FROM widget WHERE ok = 1")
        );

        // Apply the same change: what was previewed is what runs.
        let applied = save_any_view_inner(
            &NoopSink,
            &state,
            &request("ok_widgets", "SELECT id FROM widget", None, false),
        )
        .await
        .unwrap();
        assert!(applied.applied);
        assert_eq!(applied.statements, preview.statements);
        assert_eq!(
            get_any_view_definition_inner(&state, "test-conn", None, "ok_widgets")
                .await
                .unwrap()
                .and_then(|b| b.query)
                .as_deref(),
            Some("SELECT id FROM widget")
        );

        // Rename, preserving the body. The caller supplies only the old and new
        // names — the tool reads the definition itself.
        save_any_view_inner(
            &NoopSink,
            &state,
            &request(
                "widget_ids",
                "SELECT id FROM widget",
                Some("ok_widgets"),
                false,
            ),
        )
        .await
        .unwrap();
        assert!(
            get_any_view_definition_inner(&state, "test-conn", None, "ok_widgets")
                .await
                .unwrap()
                .is_none(),
            "the old name is gone"
        );
        assert_eq!(
            get_any_view_definition_inner(&state, "test-conn", None, "widget_ids")
                .await
                .unwrap()
                .and_then(|b| b.query)
                .as_deref(),
            Some("SELECT id FROM widget")
        );

        // Renaming something absent is an error, not a silent create under the
        // new name.
        assert!(save_any_view_inner(
            &NoopSink,
            &state,
            &request("whatever", "SELECT 1", Some("no_such_view"), false),
        )
        .await
        .is_err());

        // Drop, and it is gone.
        drop_view_inner(&NoopSink, &state, "test-conn", None, "widget_ids")
            .await
            .unwrap();
        assert!(
            get_any_view_definition_inner(&state, "test-conn", None, "widget_ids")
                .await
                .unwrap()
                .is_none()
        );

        let _ = std::fs::remove_file(&path);
    }

    /// The MCP Bundle manifest must list exactly the tools the router serves.
    ///
    /// `mcpb/manifest.json` is what an MCPB-aware client (and Anthropic's
    /// directory review) reads to describe this extension before ever starting
    /// it, so a tool added here and forgotten there makes the bundle lie about
    /// itself — silently, and in the one place nobody re-reads. Nothing links
    /// the two files, so this test is the link.
    #[test]
    fn the_mcpb_manifest_lists_exactly_the_tools_we_serve() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../mcpb/manifest.json");
        let raw = std::fs::read_to_string(path).expect("mcpb/manifest.json");
        let manifest: serde_json::Value = serde_json::from_str(&raw).expect("valid JSON");
        let mut declared: Vec<String> = manifest["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .map(|t| t["name"].as_str().expect("tool name").to_string())
            .collect();
        declared.sort();

        let mut served: Vec<String> = Huginn::tool_router()
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        served.sort();

        assert_eq!(
            declared, served,
            "mcpb/manifest.json's tool list has drifted from the router"
        );
    }

    /// Every tool must carry a human-readable title and an explicit
    /// `readOnlyHint`.
    ///
    /// Nothing in the type system enforces this — `annotations` is optional on
    /// `Tool`, so a new tool compiles fine with none and simply tells clients
    /// nothing about whether it writes. The cost is not cosmetic: a client's
    /// auto-approval mode and its permission rules read these hints, so an
    /// unannotated read gets treated with the same suspicion as a DELETE, and
    /// an unannotated write gets no more friction than a SELECT. Same family as
    /// the unenforced steps convention #49 records — the test is the enforcement.
    #[test]
    fn every_tool_declares_a_title_and_a_read_only_hint() {
        for tool in Huginn::tool_router().list_all() {
            let name = &tool.name;
            assert!(
                tool.title.as_deref().is_some_and(|t| !t.trim().is_empty()),
                "{name}: needs a human-readable title"
            );
            let annotations = tool
                .annotations
                .as_ref()
                .unwrap_or_else(|| panic!("{name}: needs annotations"));
            assert!(
                annotations.read_only_hint.is_some(),
                "{name}: must say whether it modifies anything"
            );
            assert!(
                annotations.open_world_hint.is_some(),
                "{name}: must say whether its domain is closed"
            );
        }
    }

    /// The seven write tools must never advertise themselves as read-only, and
    /// must each state whether they are destructive — the half of the contract
    /// a client uses to decide how loudly to ask.
    #[test]
    fn the_write_tools_are_annotated_as_writes() {
        let tools = Huginn::tool_router().list_all();
        for name in WRITE_TOOLS {
            let tool = tools
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("tool {name} missing from tool_router"));
            let a = tool.annotations.as_ref().expect("annotated");
            assert_eq!(
                a.read_only_hint,
                Some(false),
                "{name}: writes are not read-only"
            );
            assert!(
                a.destructive_hint.is_some(),
                "{name}: must state whether it destroys or only adds"
            );
        }
        // And the two that only ever add must not be lumped in with the ones
        // that overwrite or remove: `destructive_hint` defaults to true when it
        // is absent, so saying "false" out loud is the whole point.
        for name in ["insert_row", "create_index"] {
            let tool = tools.iter().find(|t| t.name == name).unwrap();
            assert_eq!(
                tool.annotations.as_ref().unwrap().destructive_hint,
                Some(false),
                "{name}: additive"
            );
        }
    }

    /// The two statement tools are annotated as the constants they now are:
    /// `run_query` reads, `run_write` writes. Neither depends on any
    /// connection's policy, which is the property that keeps them honest for a
    /// client that caches `tools/list` at startup.
    #[test]
    fn the_two_statement_tools_are_annotated_as_constants() {
        let tools = Huginn::tool_router().list_all();
        let ann = |name: &str| {
            tools
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("{name} missing"))
                .annotations
                .clone()
                .expect("annotated")
        };
        assert_eq!(ann("run_query").read_only_hint, Some(true));
        assert_eq!(ann("run_write").read_only_hint, Some(false));
        assert_eq!(ann("run_write").destructive_hint, Some(true));
    }

    /// `--read-only` takes every write tool off the surface rather than leaving
    /// eight tools that can only answer with a refusal.
    ///
    /// It is also the *only* input allowed to vary the surface: it is a process
    /// argument, so unlike a per-connection policy it cannot change under a
    /// client that cached `tools/list` at startup. See `disable_write_tools`.
    #[test]
    fn read_only_mode_removes_the_write_tools() {
        let normal = huginn_with_policy("t-ann", McpWritePolicy::Full, false);
        for name in WRITE_TOOLS {
            assert!(
                normal.tool_router.get(name).is_some(),
                "{name} should be offered when writes are possible"
            );
        }

        let killed = huginn_with_policy("t-ann", McpWritePolicy::Full, true);
        for name in WRITE_TOOLS {
            assert!(
                killed.tool_router.get(name).is_none(),
                "{name} must not be offered under --read-only"
            );
        }
        // The read half survives, or the flag would leave nothing usable.
        assert!(killed.tool_router.get("run_query").is_some());
    }

    /// Regression test for issue #83: the write tools' input schemas must
    /// stay free of `$ref`/`$defs` and bare-boolean subschemas, since at
    /// least one MCP client's `tools/list` ingestion chokes on those shapes
    /// and silently drops every tool for the session — even though the
    /// server itself considers the schema valid (rmcp only checks the root
    /// is `type: object`).
    #[test]
    fn write_tool_schemas_avoid_ref_and_bare_boolean_subschemas() {
        let tools = Huginn::tool_router().list_all();
        for name in [
            "insert_row",
            "update_cell",
            "delete_rows",
            "save_view",
            "drop_view",
            "create_index",
            "drop_index",
            // Nested `writes: [{sql, expect_rows}]` — the shape that reaches
            // for `$ref` without `#[schemars(inline)]`.
            "run_writes",
            // Not a write, but a list argument, checked for the same shapes.
            "run_queries",
            // Optional string/boolean arguments.
            "run_script",
        ] {
            let tool = tools
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("tool {name} missing from tool_router"));
            assert_eq!(
                tool.input_schema.get("type").and_then(|v| v.as_str()),
                Some("object"),
                "{name}: root schema must stay type:object (rmcp's own invariant)"
            );
            let raw = serde_json::to_string(tool.input_schema.as_ref()).unwrap();
            assert!(
                !raw.contains("\"$ref\""),
                "{name}: schema must not use $ref: {raw}"
            );
            assert!(
                !raw.contains("\"$defs\""),
                "{name}: schema must not use $defs: {raw}"
            );
            assert!(
                !raw.contains("\"items\":true") && !raw.contains("\"items\": true"),
                "{name}: schema must not have a bare-boolean items subschema: {raw}"
            );
            // The other bare-boolean shape schemars can emit, and one the
            // original version of this test did not cover.
            assert!(
                !raw.contains("\"additionalProperties\":true")
                    && !raw.contains("\"additionalProperties\": true"),
                "{name}: schema must not have a bare-boolean additionalProperties: {raw}"
            );
        }
    }

    /// The seven Pulse tools are registered and advertise a sane schema.
    /// Same shape as the write-tool regression test above, run over reads:
    /// `PulseMetrics`/`PulseExplain` are the two new args structs this batch
    /// added, and both are flat (`String`/`i64` fields only), so this pins
    /// down that staying flat keeps schemars from reaching for `$ref`/`$defs`
    /// the way a nested struct would (issue #83).
    #[test]
    fn pulse_tool_schemas_are_registered_and_stay_flat() {
        let tools = Huginn::tool_router().list_all();
        for name in [
            "pulse_health",
            "pulse_metrics",
            "pulse_top_queries",
            "pulse_explain",
            "pulse_storage",
            "pulse_sessions",
            "pulse_index_usage",
        ] {
            let tool = tools
                .iter()
                .find(|t| t.name == name)
                .unwrap_or_else(|| panic!("tool {name} missing from tool_router"));
            assert_eq!(
                tool.input_schema.get("type").and_then(|v| v.as_str()),
                Some("object"),
                "{name}: root schema must stay type:object"
            );
            let raw = serde_json::to_string(tool.input_schema.as_ref()).unwrap();
            assert!(
                !raw.contains("\"$ref\""),
                "{name}: schema must not use $ref: {raw}"
            );
            assert!(
                !raw.contains("\"$defs\""),
                "{name}: schema must not use $defs: {raw}"
            );
        }
    }

    /// The view tools are DDL, and must be refused at `data` as firmly as at
    /// `read-only`.
    ///
    /// Written down because the tempting simplification — "a view is just a
    /// stored query, let `data` manage them" — is a privilege escalation rather
    /// than a convenience: `db::sql::classify` already sends `CREATE OR REPLACE
    /// VIEW` and `DROP VIEW` to `StmtClass::Ddl`, so a `data` connection is
    /// refused those through `run_query`, and a tool that granted them anyway
    /// would hand back exactly what the policy just denied. If this assertion
    /// ever needs changing, that reasoning has to be answered first.
    #[test]
    fn managing_a_view_needs_full_not_data() {
        use crate::state::McpWritePolicy::{Data, Full, ReadOnly};
        assert!(!ReadOnly.allows(needs(StmtClass::Ddl)));
        assert!(!Data.allows(needs(StmtClass::Ddl)));
        assert!(Full.allows(needs(StmtClass::Ddl)));
        // A preview builds statements and executes nothing, so it rides the
        // read tier and is available at every level.
        assert!(ReadOnly.allows(needs(StmtClass::Read)));
    }

    /// Regression guard for the Mongo policy-id trap, at the DDL tier the two
    /// view writes use.
    ///
    /// A MongoDB per-database target is the synthetic `<id>::db::<name>`, which
    /// is never a key in `profiles.json`. `require_verbs` must therefore be
    /// handed the real profile id: called with the resolved target it misses the
    /// lookup, and because `McpWritePolicy` defaults to `ReadOnly` it would
    /// refuse a view change the user had explicitly allowed. Sibling of
    /// `write_policy_is_checked_against_the_real_connection_not_the_mongo_db_binding`
    /// above, which covers the same trap one tier down.
    #[test]
    fn view_writes_check_the_ddl_policy_against_the_profile_not_the_mongo_view() {
        let huginn = huginn_with_policy("mongo-conn", McpWritePolicy::Full, false);

        // The real profile id: `full` admits DDL, so both view writes proceed.
        assert!(huginn
            .require_verbs("mongo-conn", needs(StmtClass::Ddl))
            .is_ok());

        // The resolved per-database id is not a profile id, so a policy lookup
        // against it falls back to ReadOnly and refuses.
        assert!(huginn
            .require_verbs("mongo-conn::db::shop", needs(StmtClass::Ddl))
            .is_err());
    }

    /// A failure the desktop app reports over the bridge must reach the MCP
    /// client exactly as the sidecar's own no-app path would word it. The app
    /// sends its `AppError` already rendered, prefix included; wrapping that
    /// in `InvalidInput` again used to print `invalid input: invalid input: …`.
    #[test]
    fn a_bridged_error_reads_like_the_same_error_raised_locally() {
        let local = crate::error::AppError::InvalidInput(
            "\"payroll\" on connection \"Policy Test\" is not available to the AI".into(),
        );
        // What `bridge::server::handle` puts on the wire.
        let wire = local.to_string();
        let bridged = to_err(crate::error::AppError::bridged(wire.clone()));

        assert_eq!(bridged.message, to_err(local).message);
        assert_eq!(bridged.message, wire);
        assert!(!bridged.message.contains("invalid input: invalid input:"));
    }
}
