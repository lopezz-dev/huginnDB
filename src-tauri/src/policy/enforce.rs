//! Policy applied to what an AI asks for: every [`BridgeRequest`] mapped onto
//! what it needs, and the discovery results filtered to what the AI may see.

use super::model::{verb_names, ColumnScope, Grant, Subject};
use super::resolve::{Ctx, Need};
use super::{current_user, PolicyState};
use crate::bridge::protocol::BridgeRequest;
use crate::commands::schema::{DatabaseInfo, TableInfo};
use crate::db::sql::Verbs;
use crate::error::{AppError, AppResult};
use crate::state::{AppState, ConnectionProfile};
use serde::Serialize;
use std::sync::Arc;

/// What an AI request needs, variant by variant.
///
/// Exhaustive, with **no `_` arm** (convention #49, ADR #71): a new `BridgeRequest`
/// cannot be added without saying what policy it needs, because the failure
/// mode of a default is an AI reaching a relation its user's role hides.
fn needs_of(request: &BridgeRequest) -> Vec<Need> {
    use BridgeRequest::*;
    let rel = |schema: &Option<String>, name: &str, verbs: Verbs| Need::Relation {
        schema: schema.clone(),
        name: name.to_string(),
        verbs,
    };
    match request {
        // Opening the pool, and the plumbing that only answers about it.
        EnsureConnected { .. } | IsMongo { .. } | ServerVersion { .. } => vec![Need::Endpoint],
        // The AI's own reads in flight (ADR #142): no data, only the
        // connection they run on.
        ListReads { .. } | CancelRead { .. } => vec![Need::Endpoint],
        ResolveMongoTarget { database, .. } => vec![Need::Database(database.clone())],
        // Discovery is allowed and *filtered* ([`filter_databases`],
        // [`filter_tables`]), so the AI never learns a hidden relation's name.
        ListDatabases { .. } | ListTables { .. } => vec![Need::Endpoint],
        GetTableStructure { schema, table, .. } | ListIndexes { schema, table, .. } => {
            vec![rel(schema, table, Verbs::SELECT)]
        }
        GetViewDefinition { schema, view, .. } => vec![rel(schema, view, Verbs::SELECT)],
        FetchTableData { schema, table, .. } => vec![rel(schema, table, Verbs::SELECT)],
        // A row write needs its verb on the relation *and* on each column it
        // writes, when a rule limits those (ADR #113).
        InsertRow {
            schema,
            table,
            values,
            ..
        } => vec![
            rel(schema, table, Verbs::INSERT),
            Need::Columns {
                schema: schema.clone(),
                name: table.clone(),
                verb: Verbs::INSERT,
                columns: insert_columns(values),
            },
        ],
        UpdateCell {
            schema,
            table,
            column,
            ..
        } => vec![
            rel(schema, table, Verbs::UPDATE),
            Need::Columns {
                schema: schema.clone(),
                name: table.clone(),
                verb: Verbs::UPDATE,
                columns: vec![column.clone()],
            },
        ],
        DeleteRows { schema, table, .. } => vec![rel(schema, table, Verbs::DELETE)],
        // Free text: its verbs are whatever the classifier finds in it, and a
        // scoped rule refuses it whatever they are (D3) — except a mongosh
        // read whose collections are known, judged collection by collection
        // (ADR #145). `statement_needs` is the one place that decides which.
        RunStatement { sql, .. } => vec![super::resolve::statement_needs(sql)],
        // Several free-text writes: whatever any of them does.
        RunWriteBatch { writes, .. } => vec![Need::FreeSql(
            crate::commands::write_batch::verbs_of_writes(writes),
        )],
        // A whole script: free text, whatever any statement in it does.
        RunScript { sql, .. } => vec![Need::FreeSql(crate::commands::script::verbs_of_script(sql))],
        // Other people's statements, the server's sessions, its accounts.
        ListUsers { .. }
        | ListPrivileges { .. }
        | PulseHealth { .. }
        | PulseMetrics { .. }
        | PulseTopQueries { .. }
        | PulseStorage { .. }
        | PulseSessions { .. }
        | PulseIndexUsage { .. } => vec![Need::Monitor],
        // A plan is read from text the AI supplies, so it is free SQL too.
        PulseExplain { sample, .. } => vec![
            Need::Monitor,
            Need::FreeSql(crate::db::classify::verbs_of(sample)),
        ],
        // A dry run executes nothing, but names the view it would change.
        PreviewViewChange { schema, name, .. } => vec![rel(schema, name, Verbs::SELECT)],
        ApplyViewChange {
            schema,
            name,
            rename_from,
            ..
        } => {
            let mut needs = vec![rel(schema, name, Verbs::DDL)];
            if let Some(old) = rename_from {
                needs.push(rel(schema, old, Verbs::DDL));
            }
            needs
        }
        DropView { schema, view, .. } => vec![rel(schema, view, Verbs::DDL)],
        CreateMongoIndex { collection, .. } | DropMongoIndex { collection, .. } => {
            vec![rel(&None, collection, Verbs::DDL)]
        }
    }
}

/// The columns an `InsertRow` gives a value to, read the way
/// `bridge::exec::execute` reads them. A `values` that does not parse yields
/// no columns: the executor refuses the same value before writing anything, so
/// there is nothing for the column check to stop.
fn insert_columns(values: &serde_json::Value) -> Vec<String> {
    serde_json::from_value::<Vec<crate::commands::query::RowValue>>(values.clone())
        .map(|rows| rows.into_iter().map(|r| r.column).collect())
        .unwrap_or_default()
}

/// The profile behind a connection id — a per-database view folds to its
/// parent.
///
/// For the AI it is read from disk first, as `bridge::server::check_policy`
/// does, so the sidecar sees a profile edited in the app since it started. For
/// a person it is the app's own memory: this runs on every grid page and cell
/// edit, and the app is what writes `profiles.json` in the first place.
fn profile_for(
    state: &AppState,
    connection_id: &str,
    subject: Subject,
) -> Option<ConnectionProfile> {
    let root = crate::state::parent_connection_id(connection_id);
    let in_memory = || state.profiles.read().iter().find(|p| p.id == root).cloned();
    match subject {
        Subject::Ai => crate::store::load_profiles()
            .ok()
            .and_then(|ps| ps.into_iter().find(|p| p.id == root))
            .or_else(in_memory),
        Subject::Human => in_memory(),
    }
}

/// The database a request is addressed to: the `::db::` part of a
/// per-database view, else the profile's own, if it names one.
fn database_of<'a>(
    connection_id: &'a str,
    profile: Option<&'a ConnectionProfile>,
) -> Option<&'a str> {
    crate::state::split_database_view(connection_id)
        .map(|(_, db)| db)
        .or_else(|| {
            profile
                .map(|p| p.database.as_str())
                .filter(|db| !db.is_empty())
        })
}

/// The active document, or `Ok(None)` when the machine is unmanaged, or the
/// refusal when the policy is pending or broken.
///
/// Pending and broken block **everything** for either subject: which
/// endpoints the policy would have governed is unknowable, so no connection
/// can be assumed to be outside it (§5.4). For a person that means the app
/// opens and its settings work, but no connection reads or writes until the
/// policy is read — the wording says so, since they see it in a locked panel.
fn active(state: &AppState, subject: Subject) -> AppResult<Option<Arc<super::model::PolicyDoc>>> {
    let who = match subject {
        Subject::Ai => "the AI is",
        Subject::Human => "reading and changing data is",
    };
    match &*state.policy.read() {
        PolicyState::Unmanaged => Ok(None),
        PolicyState::Active { doc, .. } => Ok(Some(doc.clone())),
        PolicyState::Pending { source } => Err(AppError::InvalidInput(format!(
            "your organization's HuginnDB policy is still being read from {source}; {who} \
             paused until it is. Try again in a moment."
        ))),
        PolicyState::Broken { source, error } => Err(AppError::InvalidInput(format!(
            "your organization's HuginnDB policy could not be applied, so {who} blocked on \
             every connection ({source}: {error}). Ask your administrator to fix it."
        ))),
    }
}

/// Whether the policy lets this person have HuginnDB download a tool (the
/// `mongosh` of the Terminal, ADR #109). Unmanaged: yes. A policy that is
/// pending or broken blocks, like everything else it governs; an active one
/// follows the person's role (`allowToolDownloads`, off unless the role says
/// so). The refusal is the sentence the interface shows.
pub fn tool_downloads(state: &AppState) -> AppResult<()> {
    match &*state.policy.read() {
        PolicyState::Unmanaged => Ok(()),
        PolicyState::Pending { source } => Err(AppError::InvalidInput(format!(
            "your organization's HuginnDB policy is still being read from {source}; downloading              tools is paused until it is. Try again in a moment."
        ))),
        PolicyState::Broken { source, error } => Err(AppError::InvalidInput(format!(
            "your organization's HuginnDB policy could not be applied, so downloading tools is              blocked ({source}: {error}). Ask your administrator to fix it."
        ))),
        PolicyState::Active { doc, .. } => {
            let (name, role) = doc.role_for(current_user());
            if role.allow_tool_downloads {
                Ok(())
            } else {
                Err(AppError::InvalidInput(format!(
                    "your organization's HuginnDB policy does not let the role \"{name}\"                      download tools; install mongosh yourself or ask your administrator                      (allowToolDownloads)."
                )))
            }
        }
    }
}

/// What the organization's policy asks of the app lock for this person
/// (ADR #120). Settings and the lock read it; the backend enforces it in
/// `app_lock` and `commands::vault`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LockPolicy {
    /// The role whose `appLock` this is; `None` when there is no active
    /// policy.
    pub role: Option<String>,
    /// The lock must be on.
    pub required: bool,
    /// Turning the lock off is allowed. False when it is required, and while
    /// the policy is pending or broken: what it would ask is unknowable, and
    /// failing closed means keeping the lock that is there.
    pub may_disable: bool,
    pub max_idle_minutes: Option<u32>,
    pub lock_with_session: Option<bool>,
    /// Reserved for Windows Hello; nothing reads it yet.
    pub allow_windows_hello: bool,
}

pub fn app_lock(state: &AppState) -> LockPolicy {
    match &*state.policy.read() {
        PolicyState::Unmanaged => LockPolicy {
            may_disable: true,
            allow_windows_hello: true,
            ..LockPolicy::default()
        },
        PolicyState::Pending { .. } | PolicyState::Broken { .. } => LockPolicy::default(),
        PolicyState::Active { doc, .. } => {
            let (name, role) = doc.role_for(current_user());
            let rule = role.app_lock.clone().unwrap_or_default();
            LockPolicy {
                role: Some(name.to_string()),
                required: rule.required,
                may_disable: !rule.required,
                max_idle_minutes: rule.max_idle_minutes,
                lock_with_session: rule.lock_with_session,
                allow_windows_hello: rule.allow_windows_hello.unwrap_or(true),
            }
        }
    }
}

impl LockPolicy {
    /// The idle timeout that applies: the person's, capped by the policy.
    /// The person's "never" (0) becomes the policy's maximum.
    pub fn idle_minutes(&self, chosen: u32) -> u32 {
        match self.max_idle_minutes {
            Some(max) if chosen == 0 || chosen > max => max,
            _ => chosen,
        }
    }

    /// Whether the app locks with the session: the policy's answer when it
    /// gives one, the person's otherwise. Read only by `session_watch`, which
    /// has no watcher on macOS.
    #[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
    pub fn with_session(&self, chosen: bool) -> bool {
        self.lock_with_session.unwrap_or(chosen)
    }
}

/// Refuse `request` unless the policy lets the AI make it. Called at the top
/// of `bridge::exec::execute`, and for `EnsureConnected` where that is
/// intercepted before it.
pub fn enforce(state: &AppState, request: &BridgeRequest) -> AppResult<()> {
    let connection_id = crate::bridge::server::connection_id_of(request);
    for need in needs_of(request) {
        require(state, &connection_id, &need, Subject::Ai)?;
    }
    Ok(())
}

/// Refuse unless `subject` may do what `need` says on `connection_id`.
///
/// The one entry point both subjects share. The AI reaches it through
/// [`enforce`]; a person through the app's own commands (`commands::guard`),
/// which know what they are about to do and name it directly.
pub fn require(
    state: &AppState,
    connection_id: &str,
    need: &Need,
    subject: Subject,
) -> AppResult<()> {
    let Some(doc) = active(state, subject)? else {
        return Ok(());
    };
    let profile = profile_for(state, connection_id, subject);
    let ctx = Ctx {
        doc: &doc,
        user: current_user(),
        profile: profile.as_ref(),
        database: database_of(connection_id, profile.as_ref()),
        subject,
    };
    ctx.decide(need).map_err(AppError::InvalidInput)
}

/// Run `f` against the policy context for `connection_id`: `unmanaged` when
/// there is no policy, `blocked` when it is pending or broken.
///
/// `blocked` is its own argument on purpose. The first version returned the
/// unmanaged answer for both, which was harmless for the AI — [`enforce`] had
/// refused the request before any filter ran — and would have shown a person
/// every table on a machine whose policy share was down.
fn with_ctx<T>(
    state: &AppState,
    connection_id: &str,
    subject: Subject,
    unmanaged: T,
    blocked: T,
    f: impl FnOnce(&Ctx<'_>) -> T,
) -> T {
    let doc = match active(state, subject) {
        Ok(Some(doc)) => doc,
        Ok(None) => return unmanaged,
        Err(_) => return blocked,
    };
    let profile = profile_for(state, connection_id, subject);
    let ctx = Ctx {
        doc: &doc,
        user: current_user(),
        profile: profile.as_ref(),
        database: database_of(connection_id, profile.as_ref()),
        subject,
    };
    f(&ctx)
}

/// The databases `subject` may see.
pub fn filter_databases_for(
    state: &AppState,
    connection_id: &str,
    databases: Vec<DatabaseInfo>,
    subject: Subject,
) -> Vec<DatabaseInfo> {
    let hide_all = Some(vec![false; databases.len()]);
    let keep: Option<Vec<bool>> = with_ctx(state, connection_id, subject, None, hide_all, |ctx| {
        Some(
            databases
                .iter()
                .map(|d| ctx.database_visible(&d.name))
                .collect(),
        )
    });
    retain_marked(databases, keep)
}

/// The databases the AI may see.
pub fn filter_databases(
    state: &AppState,
    connection_id: &str,
    databases: Vec<DatabaseInfo>,
) -> Vec<DatabaseInfo> {
    filter_databases_for(state, connection_id, databases, Subject::Ai)
}

/// `items` without the ones `keep` marks false; all of them when there is no
/// policy to filter by.
fn retain_marked<T>(items: Vec<T>, keep: Option<Vec<bool>>) -> Vec<T> {
    match keep {
        None => items,
        Some(keep) => items
            .into_iter()
            .zip(keep)
            .filter_map(|(item, k)| k.then_some(item))
            .collect(),
    }
}

/// The tables and views `subject` may see.
pub fn filter_tables_for(
    state: &AppState,
    connection_id: &str,
    tables: Vec<TableInfo>,
    subject: Subject,
) -> Vec<TableInfo> {
    let hide_all = Some(vec![false; tables.len()]);
    let keep: Option<Vec<bool>> = with_ctx(state, connection_id, subject, None, hide_all, |ctx| {
        Some(
            tables
                .iter()
                .map(|t| {
                    let schema = (!t.schema.is_empty()).then_some(t.schema.as_str());
                    ctx.relation_visible(schema, &t.name)
                })
                .collect(),
        )
    });
    retain_marked(tables, keep)
}

/// The tables and views the AI may see.
pub fn filter_tables(
    state: &AppState,
    connection_id: &str,
    tables: Vec<TableInfo>,
) -> Vec<TableInfo> {
    filter_tables_for(state, connection_id, tables, Subject::Ai)
}

/// Whether a free-text read is withheld from the AI on this connection, so
/// the AI panel can leave `run_query` out of its catalogue instead of offering
/// a tool that always refuses (gotcha #74: absence beats present-but-refused).
/// Over MCP the tool list cannot vary per connection (ADRs #58, #59), so there
/// the call is refused instead. On MongoDB a scoped rule that grants reading
/// leaves it open, each read judged by the collections it names (ADR #145).
pub fn free_read_blocked(state: &AppState, connection_id: &str) -> bool {
    with_ctx(state, connection_id, Subject::Ai, false, true, |ctx| {
        ctx.free_read_blocked()
    })
}

/// Whether free text of any kind is withheld from the AI on this connection:
/// what the panel's `pulse_explain` needs, since the statement it plans is
/// text the model supplies and no [`Need::MongoRead`] stands in for it.
pub fn free_sql_blocked(state: &AppState, connection_id: &str) -> bool {
    with_ctx(state, connection_id, Subject::Ai, false, true, |ctx| {
        ctx.free_sql_blocked()
    })
}

/// Whether the AI may reach this connection at all — what the MCP
/// `list_connections` tool filters by, so a model is not shown connections it
/// will be refused on.
// Used by the MCP `list_connections` tool only, which the `mcp` feature gates.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn reachable_by_ai(state: &AppState, profile: &ConnectionProfile) -> bool {
    match active(state, Subject::Ai) {
        Err(_) => false,
        Ok(None) => true,
        Ok(Some(doc)) => Ctx {
            doc: &doc,
            user: current_user(),
            profile: Some(profile),
            database: None,
            subject: Subject::Ai,
        }
        .decide(&Need::Endpoint)
        .is_ok(),
    }
}

/// The ceiling the policy puts on how many rows one MCP tool call returns for
/// this person (`mcpMaxRows` on their role), or `None` when it sets none.
///
/// A pending or broken policy answers `None` rather than failing closed: it
/// already refuses every AI read in [`enforce`], so there are no rows for a
/// ceiling to bound. The number is applied by [`crate::state::mcp_max_rows`].
// Read by the MCP sidecar only, which the `mcp` feature gates.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn mcp_max_rows(state: &AppState) -> Option<u32> {
    match &*state.policy.read() {
        PolicyState::Active { doc, .. } => doc.role_for(current_user()).1.mcp_max_rows,
        _ => None,
    }
}

/// What the app's own interface may offer a person, per connection — the
/// frontend half of the people phase. The backend refuses regardless; this is
/// so a control the policy forbids is shown locked, with the reason, instead
/// of being offered and then failing.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyAccess {
    /// `unmanaged` / `pending` / `active` / `broken`.
    pub state: &'static str,
    /// Why everything is locked, when the policy is pending or broken.
    pub reason: Option<String>,
    pub connections: Vec<ConnectionAccess>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionAccess {
    /// As asked: a profile id or a `<parent>::db::<name>` view id.
    pub id: String,
    /// Whether the policy governs this connection at all.
    pub managed: bool,
    /// Whether the person may use it (and, for a view id, its database).
    pub visible: bool,
    /// Free text of any kind: the SQL file import, a view's body, mongosh.
    pub free_sql: bool,
    /// A free-text read: what the query editor needs to open. Wider than
    /// `free_sql` on MongoDB only, where each read is judged by the
    /// collections it names (ADR #145).
    pub free_read: bool,
    /// An upper bound for the connection: a single relation may allow less,
    /// which [`relation_access`] answers.
    pub verbs: Vec<&'static str>,
    pub export: bool,
    pub monitor: bool,
    /// Which columns the person may write, per verb, across the connection —
    /// an upper bound, as `verbs` is.
    pub columns: ColumnScope,
    /// The refusal a locked control shows, when `visible` is false.
    pub reason: Option<String>,
}

/// What a person may do on each relation, in one call per listing or tab.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationAccess {
    pub visible: bool,
    pub verbs: Vec<&'static str>,
    pub export: bool,
    /// Which columns `insert` and `update` may write here; `None` per verb
    /// means every column (ADR #113).
    pub columns: ColumnScope,
}

/// Everything, for a machine or connection the policy does not govern.
fn full_grant() -> Grant {
    Grant {
        verbs: Verbs::ALL,
        export: true,
        monitor: true,
    }
}

fn state_label(state: &AppState) -> &'static str {
    match &*state.policy.read() {
        PolicyState::Unmanaged => "unmanaged",
        PolicyState::Pending { .. } => "pending",
        PolicyState::Active { .. } => "active",
        PolicyState::Broken { .. } => "broken",
    }
}

/// [`PolicyAccess`] for the person using the app.
pub fn access(state: &AppState, connection_ids: &[String]) -> PolicyAccess {
    let label = state_label(state);
    let doc = match active(state, Subject::Human) {
        Ok(doc) => doc,
        Err(e) => {
            let reason = e.to_string();
            return PolicyAccess {
                state: label,
                connections: connection_ids
                    .iter()
                    .map(|id| ConnectionAccess {
                        id: id.clone(),
                        managed: true,
                        visible: false,
                        free_sql: false,
                        free_read: false,
                        verbs: Vec::new(),
                        export: false,
                        monitor: false,
                        columns: ColumnScope::default(),
                        reason: Some(reason.clone()),
                    })
                    .collect(),
                reason: Some(reason),
            };
        }
    };
    let connections = connection_ids
        .iter()
        .map(|id| {
            let Some(doc) = &doc else {
                let full = full_grant();
                return ConnectionAccess {
                    id: id.clone(),
                    managed: false,
                    visible: true,
                    free_sql: true,
                    free_read: true,
                    verbs: verb_names(full.verbs),
                    export: true,
                    monitor: true,
                    columns: ColumnScope::default(),
                    reason: None,
                };
            };
            let profile = profile_for(state, id, Subject::Human);
            connection_access(doc, current_user(), profile.as_ref(), id, Subject::Human)
        })
        .collect();
    PolicyAccess {
        state: label,
        reason: None,
        connections,
    }
}

/// What `user` may do on connection `id` under `doc`, for `subject` — the
/// decision [`access`] makes for the person using the app, open to any
/// document and any user, which is what the policy editor's "view as" preview
/// needs for a draft that is not in force yet.
pub(super) fn connection_access(
    doc: &super::model::PolicyDoc,
    user: &str,
    profile: Option<&ConnectionProfile>,
    id: &str,
    subject: Subject,
) -> ConnectionAccess {
    let ctx = Ctx {
        doc,
        user,
        profile,
        database: database_of(id, profile),
        subject,
    };
    let decided = decide_connection(&ctx, id);
    ConnectionAccess {
        id: id.to_string(),
        managed: !ctx.is_unmanaged(),
        visible: decided.refusal.is_none(),
        free_sql: decided.free_sql,
        free_read: decided.free_read,
        verbs: verb_names(decided.grant.verbs),
        export: decided.grant.export,
        monitor: decided.monitor,
        columns: ctx.database_columns().unwrap_or_default(),
        reason: decided.refusal,
    }
}

/// The connection-level decision [`connection_access`] and [`ai_access`]
/// share, so a person's locked controls and what the MCP connector tells the
/// AI cannot be computed two ways.
struct ConnectionDecision {
    refusal: Option<String>,
    grant: Grant,
    free_sql: bool,
    free_read: bool,
    monitor: bool,
}

fn decide_connection(ctx: &Ctx<'_>, id: &str) -> ConnectionDecision {
    let refusal = ctx.decide(&Need::Endpoint).err().or_else(|| {
        crate::state::split_database_view(id)
            .and_then(|(_, db)| ctx.decide(&Need::Database(db.to_string())).err())
    });
    let open = refusal.is_none();
    ConnectionDecision {
        grant: if open {
            ctx.database_grant().unwrap_or_else(full_grant)
        } else {
            Grant::default()
        },
        free_sql: open && !ctx.free_sql_blocked(),
        free_read: open && !ctx.free_read_blocked(),
        // Server-wide, so not the per-database grant.
        monitor: open && ctx.decide(&Need::Monitor).is_ok(),
        refusal,
    }
}

/// What the managed policy lets the AI do on one connection — what the MCP
/// connector shows in `list_connections` so a model does not try what it
/// will be refused. Advisory: `enforce` still decides every request.
///
/// `None` when no policy is in force on this machine. Verbs are an upper
/// bound over the connection's own database, as [`ConnectionAccess::verbs`]
/// is: one relation may allow less ([`ai_relation_access`]).
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiAccess {
    pub verbs: Verbs,
    /// Free text of any kind, writes included.
    pub free_sql: bool,
    /// A free-text read; wider than `free_sql` on MongoDB only (ADR #145).
    pub free_read: bool,
    /// Pulse, server sessions, users and privileges.
    pub monitor: bool,
}

#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
impl AiAccess {
    /// A pending or broken policy: nothing at all.
    const NOTHING: AiAccess = AiAccess {
        verbs: Verbs::NONE,
        free_sql: false,
        free_read: false,
        monitor: false,
    };
}

#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn ai_access(state: &AppState, profile: &ConnectionProfile) -> Option<AiAccess> {
    let doc = match active(state, Subject::Ai) {
        Ok(None) => return None,
        Ok(Some(doc)) => doc,
        Err(_) => return Some(AiAccess::NOTHING),
    };
    let ctx = Ctx {
        doc: &doc,
        user: current_user(),
        profile: Some(profile),
        database: database_of(&profile.id, Some(profile)),
        subject: Subject::Ai,
    };
    let decided = decide_connection(&ctx, &profile.id);
    Some(AiAccess {
        verbs: decided.grant.verbs,
        free_sql: decided.free_sql,
        free_read: decided.free_read,
        monitor: decided.monitor,
    })
}

/// What the managed policy lets the AI do on one relation, with the columns
/// it may write resolved against the relation's real `columns` — names, never
/// the rule's patterns, so nothing a rule hides is spelled out. `None` when no
/// policy is in force.
///
/// Every answer is asked of [`require`], the function [`enforce`] runs on each
/// AI request, verb by verb and column by column: what this says the AI may
/// do and what a request is then allowed cannot come from two computations.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiRelationAccess {
    pub verbs: Verbs,
    /// The columns an insert may give a value to, when that is fewer than all
    /// of them; `None` when every column is allowed or `insert` is not.
    pub insert_columns: Option<Vec<String>>,
    /// The same for an update.
    pub update_columns: Option<Vec<String>>,
}

#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn ai_relation_access(
    state: &AppState,
    connection_id: &str,
    schema: Option<&str>,
    name: &str,
    columns: &[String],
) -> Option<AiRelationAccess> {
    match active(state, Subject::Ai) {
        Ok(None) => return None,
        Ok(Some(_)) => {}
        Err(_) => {
            return Some(AiRelationAccess {
                verbs: Verbs::NONE,
                insert_columns: None,
                update_columns: None,
            })
        }
    }
    let allows = |need: Need| require(state, connection_id, &need, Subject::Ai).is_ok();
    let verbs = [
        Verbs::SELECT,
        Verbs::INSERT,
        Verbs::UPDATE,
        Verbs::DELETE,
        Verbs::DDL,
    ]
    .into_iter()
    .filter(|&verb| {
        allows(Need::Relation {
            schema: schema.map(str::to_string),
            name: name.to_string(),
            verbs: verb,
        })
    })
    .fold(Verbs::NONE, |all, v| all | v);
    let writable = |verb: Verbs| -> Option<Vec<String>> {
        if !verbs.contains(verb) {
            return None;
        }
        let allowed: Vec<String> = columns
            .iter()
            .filter(|c| {
                allows(Need::Columns {
                    schema: schema.map(str::to_string),
                    name: name.to_string(),
                    verb,
                    columns: vec![(*c).clone()],
                })
            })
            .cloned()
            .collect();
        (allowed.len() < columns.len()).then_some(allowed)
    };
    Some(AiRelationAccess {
        insert_columns: writable(Verbs::INSERT),
        update_columns: writable(Verbs::UPDATE),
        verbs,
    })
}

/// [`RelationAccess`] for each `(schema, name)`, for the person using the app.
pub fn relation_access(
    state: &AppState,
    connection_id: &str,
    relations: &[(Option<String>, String)],
) -> Vec<RelationAccess> {
    let blocked = relations
        .iter()
        .map(|_| RelationAccess {
            visible: false,
            verbs: Vec::new(),
            export: false,
            columns: ColumnScope::default(),
        })
        .collect();
    let everything = || {
        relations
            .iter()
            .map(|_| RelationAccess {
                visible: true,
                verbs: verb_names(Verbs::ALL),
                export: true,
                columns: ColumnScope::default(),
            })
            .collect()
    };
    with_ctx(
        state,
        connection_id,
        Subject::Human,
        everything(),
        blocked,
        |ctx| {
            relations
                .iter()
                .map(|(schema, name)| {
                    let g = ctx
                        .relation_grant(schema.as_deref(), name)
                        .unwrap_or_else(full_grant);
                    RelationAccess {
                        visible: !g.is_empty(),
                        verbs: verb_names(g.verbs),
                        export: g.export && g.verbs.contains(Verbs::SELECT),
                        columns: ctx
                            .relation_columns(schema.as_deref(), name)
                            .unwrap_or_default(),
                    }
                })
                .collect()
        },
    )
}

/// What Settings → Policy shows: where the policy came from, who this is, and
/// what each connection allows.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyStatus {
    /// `unmanaged` / `pending` / `active` / `broken`.
    pub state: &'static str,
    pub source: Option<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub user: String,
    pub role: Option<String>,
    pub unmanaged_connections: Option<&'static str>,
    pub connections: Vec<ConnectionPolicy>,
    /// Every role the policy defines, for generating its grants. Nothing the
    /// policy file does not already show to whoever can read it.
    pub roles: Vec<RoleInfo>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RoleInfo {
    pub name: String,
    /// The accounts the policy gives this role by name.
    pub members: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionPolicy {
    pub id: String,
    pub name: String,
    /// No rule of the role names this connection.
    pub unmatched: bool,
    /// When unmatched: whether the policy leaves it alone (`allow`) or not.
    pub left_alone: bool,
    /// The database user the policy signs this person in to it as (a rule's
    /// `dbUser`, expanded), if it pins one.
    pub db_user: Option<String>,
    pub rules: Vec<RulePolicy>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RulePolicy {
    pub databases: Option<Vec<String>>,
    pub allow: Option<Vec<String>>,
    pub deny: Vec<String>,
    pub human: Vec<&'static str>,
    /// What the AI effectively gets: `ai ∩ human`.
    pub ai: Vec<&'static str>,
    /// Whether free SQL is available to the AI under this rule.
    pub free_sql: bool,
    /// Whether free-text *reads* are: as `free_sql`, plus a scoped rule that
    /// grants reading on MongoDB, where each read is judged by the
    /// collections it names (ADR #145).
    pub free_read: bool,
    /// The rule's own column limits, as written.
    pub columns: ColumnScope,
}

pub fn status(state: &AppState) -> PolicyStatus {
    let user = current_user().to_string();
    let (state_label, source, error, warnings, doc) = match &*state.policy.read() {
        PolicyState::Unmanaged => ("unmanaged", None, None, Vec::new(), None),
        PolicyState::Pending { source } => {
            ("pending", Some(source.clone()), None, Vec::new(), None)
        }
        PolicyState::Broken { source, error } => (
            "broken",
            Some(source.clone()),
            Some(error.clone()),
            Vec::new(),
            None,
        ),
        PolicyState::Active {
            doc,
            source,
            warnings,
        } => (
            "active",
            Some(source.clone()),
            None,
            warnings.clone(),
            Some(doc.clone()),
        ),
    };
    let Some(doc) = doc else {
        return PolicyStatus {
            state: state_label,
            source,
            error,
            warnings,
            user,
            role: None,
            unmanaged_connections: None,
            connections: Vec::new(),
            roles: Vec::new(),
        };
    };
    let profiles = state.profiles.read().clone();
    let connections = profiles
        .iter()
        .filter(|p| !p.ephemeral)
        .map(|p| {
            let ctx = Ctx {
                doc: &doc,
                user: &user,
                profile: Some(p),
                database: None,
                subject: Subject::Human,
            };
            let rules: Vec<RulePolicy> = ctx
                .endpoint_rules()
                .into_iter()
                .map(|r| {
                    let ai = r.ai_grant();
                    RulePolicy {
                        databases: r.databases.clone(),
                        allow: r.relations.allow.clone(),
                        deny: r.relations.deny.clone(),
                        human: r.human_grant().names(),
                        ai: ai.names(),
                        // What `Ctx::free_sql_blocked` decides: an unscoped rule
                        // that grants reading. It said "any grant" before, so an
                        // insert-only rule was shown with free SQL it did not have.
                        free_sql: !r.is_scoped() && ai.verbs.contains(Verbs::SELECT),
                        // What `Ctx::free_read_blocked` decides.
                        free_read: ai.verbs.contains(Verbs::SELECT)
                            && (!r.is_scoped() || p.driver == crate::state::Driver::Mongo),
                        columns: ColumnScope {
                            insert: r.columns.insert.clone(),
                            update: r.columns.update.clone(),
                        },
                    }
                })
                .collect();
            ConnectionPolicy {
                id: p.id.clone(),
                name: p.name.clone(),
                unmatched: rules.is_empty(),
                left_alone: ctx.is_unmanaged(),
                db_user: super::resolve::pinned_db_user(&doc, &user, p),
                rules,
            }
        })
        .collect();
    PolicyStatus {
        state: state_label,
        source,
        error,
        warnings,
        role: Some(doc.role_for(&user).0.to_string()),
        unmanaged_connections: Some(doc.unmanaged_connections.label()),
        roles: doc
            .roles
            .keys()
            .map(|name| RoleInfo {
                name: name.clone(),
                members: doc
                    .users
                    .iter()
                    .filter(|(_, r)| *r == name)
                    .map(|(u, _)| u.clone())
                    .collect(),
            })
            .collect(),
        user,
        connections,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Driver;
    use crate::testkit;

    const POLICY: &str = r#"{
        "version": 1,
        "defaultRole": "none",
        "users": {},
        "roles": {
            "none": {},
            "sales": { "rules": [{
                "endpoint": { "host": "erp.local" },
                "databases": ["billing"],
                "relations": { "allow": ["invoices"] },
                "human": ["select", "insert"],
                "ai": ["select", "insert"],
                "columns": { "insert": ["number", "total"] }
            }] }
        }
    }"#;

    /// A state with one ERP profile and the policy above, with the running
    /// account assigned to `sales` so the test does not depend on who runs it.
    fn state_with_policy() -> AppState {
        let state = AppState::new();
        let text = POLICY.replace(
            "\"users\": {}",
            &format!("\"users\": {{ {:?}: \"sales\" }}", current_user_or_test()),
        );
        let (doc, _) = super::super::model::PolicyDoc::parse(&text).unwrap();
        *state.policy.write() = PolicyState::Active {
            doc: Arc::new(doc),
            source: "test".into(),
            warnings: Vec::new(),
        };
        state.profiles.write().push(ConnectionProfile {
            driver: Driver::Mysql,
            host: "erp.local".into(),
            port: 3306,
            database: "billing".into(),
            ..testkit::profile("policy-test-erp")
        });
        state
    }

    /// The account key the test policy names. `current_user` can be empty on
    /// an exotic CI runner, and an empty key is refused by the parser, so the
    /// empty case gets the default role instead — the test then checks refusals
    /// only. Real runs always have a name.
    fn current_user_or_test() -> String {
        let u = current_user();
        if u.is_empty() {
            "nobody-at-all".into()
        } else {
            u.to_string()
        }
    }

    fn fetch(table: &str) -> BridgeRequest {
        BridgeRequest::FetchTableData {
            connection_id: "policy-test-erp".into(),
            policy_id: "policy-test-erp".into(),
            schema: None,
            table: table.into(),
            limit: 10,
            offset: 0,
            with_count: None,
        }
    }

    #[test]
    fn unmanaged_state_enforces_nothing() {
        let state = AppState::new();
        assert!(enforce(&state, &fetch("anything")).is_ok());
        assert!(!free_read_blocked(&state, "x"));
    }

    #[test]
    fn a_broken_or_pending_policy_blocks_every_ai_request() {
        let state = AppState::new();
        *state.policy.write() = PolicyState::Broken {
            source: "\\\\srv\\it\\huginn.json".into(),
            error: "cannot read".into(),
        };
        let err = enforce(&state, &fetch("invoices")).unwrap_err().to_string();
        assert!(err.contains("could not be applied"), "{err}");
        assert!(free_read_blocked(&state, "x"));
        assert!(!reachable_by_ai(&state, &testkit::profile("x")));

        *state.policy.write() = PolicyState::Pending {
            source: "share".into(),
        };
        assert!(enforce(&state, &fetch("invoices")).is_err());
    }

    #[test]
    fn requests_are_checked_against_the_role() {
        if current_user().is_empty() {
            return;
        }
        let state = state_with_policy();
        assert!(enforce(&state, &fetch("invoices")).is_ok());
        assert!(enforce(&state, &fetch("payroll")).is_err());
        let run = BridgeRequest::RunStatement {
            connection_id: "policy-test-erp".into(),
            policy_id: "policy-test-erp".into(),
            sql: "SELECT * FROM payroll".into(),
            timeout_secs: None,
            query_id: None,
        };
        let err = enforce(&state, &run).unwrap_err().to_string();
        assert!(err.contains("free-form queries are disabled"), "{err}");
        assert!(free_read_blocked(&state, "policy-test-erp"));
        let users = BridgeRequest::ListUsers {
            connection_id: "policy-test-erp".into(),
        };
        assert!(enforce(&state, &users).is_err());
    }

    #[test]
    fn a_row_write_is_checked_column_by_column() {
        if current_user().is_empty() {
            return;
        }
        let state = state_with_policy();
        let insert = |values: serde_json::Value| BridgeRequest::InsertRow {
            connection_id: "policy-test-erp".into(),
            policy_id: "policy-test-erp".into(),
            schema: None,
            table: "invoices".into(),
            pk_column: None,
            values,
        };
        let row = |cols: &[&str]| {
            serde_json::Value::Array(
                cols.iter()
                    .map(|c| serde_json::json!({ "column": c, "value": "1" }))
                    .collect(),
            )
        };
        assert!(enforce(&state, &insert(row(&["number", "total"]))).is_ok());
        let err = enforce(&state, &insert(row(&["number", "secret"])))
            .unwrap_err()
            .to_string();
        assert!(err.contains("column secret"), "{err}");
        // `values` the executor cannot read is refused there, before writing.
        assert!(enforce(&state, &insert(serde_json::json!("garbage"))).is_ok());

        let access = relation_access(&state, "policy-test-erp", &[(None, "invoices".into())]);
        assert_eq!(
            access[0].columns.insert,
            Some(vec!["number".to_string(), "total".to_string()])
        );
        assert_eq!(access[0].columns.update, Some(Vec::new()));
    }

    #[test]
    fn discovery_only_shows_what_the_ai_may_reach() {
        if current_user().is_empty() {
            return;
        }
        let state = state_with_policy();
        let table = |name: &str| TableInfo {
            schema: "billing".into(),
            name: name.into(),
            kind: "table".into(),
            row_count: None,
            size_bytes: None,
        };
        let kept = filter_tables(
            &state,
            "policy-test-erp",
            vec![table("invoices"), table("payroll")],
        );
        assert_eq!(
            kept.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
            ["invoices"]
        );

        let db = |name: &str| DatabaseInfo { name: name.into() };
        let kept = filter_databases(&state, "policy-test-erp", vec![db("billing"), db("hr")]);
        assert_eq!(
            kept.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["billing"]
        );
    }

    #[test]
    fn the_status_describes_each_connection() {
        if current_user().is_empty() {
            return;
        }
        let state = state_with_policy();
        let status = status(&state);
        assert_eq!(status.state, "active");
        assert_eq!(status.role.as_deref(), Some("sales"));
        let erp = status
            .connections
            .iter()
            .find(|c| c.id == "policy-test-erp")
            .unwrap();
        assert!(!erp.unmatched);
        assert_eq!(erp.rules[0].ai, ["select", "insert"]);
        assert!(!erp.rules[0].free_sql);
    }

    #[test]
    fn a_blocked_policy_shows_a_person_nothing() {
        let state = AppState::new();
        state.profiles.write().push(testkit::profile("any"));
        *state.policy.write() = PolicyState::Broken {
            source: "share".into(),
            error: "cannot read".into(),
        };
        let table = TableInfo {
            schema: "public".into(),
            name: "t".into(),
            kind: "table".into(),
            row_count: None,
            size_bytes: None,
        };
        // The first version returned the unmanaged answer here, which would
        // have listed every table on a machine whose policy share was down.
        assert!(filter_tables_for(&state, "any", vec![table], Subject::Human).is_empty());
        assert!(with_ctx(&state, "any", Subject::Human, false, true, |c| c
            .free_read_blocked()));
        let err = require(&state, "any", &Need::Endpoint, Subject::Human)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("reading and changing data is blocked"),
            "{err}"
        );

        let access = access(&state, &["any".to_string()]);
        assert_eq!(access.state, "broken");
        assert!(access.reason.is_some());
        assert!(!access.connections[0].visible);
        assert!(access.connections[0].verbs.is_empty());
        let rel = relation_access(&state, "any", &[(None, "t".into())]);
        assert!(!rel[0].visible);
    }

    #[test]
    fn an_unmanaged_machine_offers_a_person_everything() {
        let state = AppState::new();
        let access = access(&state, &["whatever".to_string()]);
        assert_eq!(access.state, "unmanaged");
        let c = &access.connections[0];
        assert!(c.visible && c.free_sql && c.export && c.monitor && !c.managed);
        assert_eq!(c.verbs, ["select", "insert", "update", "delete", "ddl"]);
    }

    #[test]
    fn a_person_is_offered_what_their_role_allows() {
        if current_user().is_empty() {
            return;
        }
        let state = state_with_policy();
        let access = access(&state, &["policy-test-erp".to_string()]);
        let c = &access.connections[0];
        assert!(c.managed && c.visible);
        // The rule names relations, so free SQL is off for people too.
        assert!(!c.free_sql);
        assert_eq!(c.verbs, ["select", "insert"]);
        assert!(!c.export && !c.monitor);

        let rel = relation_access(
            &state,
            "policy-test-erp",
            &[(None, "invoices".into()), (None, "payroll".into())],
        );
        assert!(rel[0].visible);
        assert_eq!(rel[0].verbs, ["select", "insert"]);
        assert!(!rel[1].visible);
        assert!(require(
            &state,
            "policy-test-erp",
            &Need::Relation {
                schema: None,
                name: "invoices".into(),
                verbs: Verbs::DELETE,
            },
            Subject::Human,
        )
        .is_err());
    }

    /// A state whose active policy gives the running account `role`, with
    /// `allowToolDownloads` set as asked.
    fn state_allowing_downloads(allow: Option<bool>) -> AppState {
        let state = AppState::new();
        let flag = match allow {
            Some(v) => format!(r#", "allowToolDownloads": {v}"#),
            None => String::new(),
        };
        let text = format!(
            r#"{{ "version": 1, "defaultRole": "r", "users": {{ {user:?}: "r" }},
                 "roles": {{ "r": {{ "rules": []{flag} }} }} }}"#,
            user = current_user_or_test(),
        );
        let (doc, _) = super::super::model::PolicyDoc::parse(&text).unwrap();
        *state.policy.write() = PolicyState::Active {
            doc: Arc::new(doc),
            source: "test".into(),
            warnings: Vec::new(),
        };
        state
    }

    /// A state whose active policy gives the running account a role with
    /// `appLock` set to `lock` (raw JSON), or none.
    fn state_with_app_lock(lock: Option<&str>) -> AppState {
        let state = AppState::new();
        let field = lock.map_or(String::new(), |l| format!(r#", "appLock": {l}"#));
        let text = format!(
            r#"{{ "version": 1, "defaultRole": "r", "users": {{ {user:?}: "r" }},
                 "roles": {{ "r": {{ "rules": []{field} }} }} }}"#,
            user = current_user_or_test(),
        );
        let (doc, _) = super::super::model::PolicyDoc::parse(&text).unwrap();
        *state.policy.write() = PolicyState::Active {
            doc: Arc::new(doc),
            source: "test".into(),
            warnings: Vec::new(),
        };
        state
    }

    #[test]
    fn without_a_policy_the_lock_is_the_persons_to_decide() {
        let lock = app_lock(&AppState::new());
        assert!(!lock.required);
        assert!(lock.may_disable);
        assert_eq!(lock.idle_minutes(0), 0, "never stays never");
        assert!(!lock.with_session(false));
    }

    #[test]
    fn a_role_can_require_the_lock_and_bound_it() {
        let lock = app_lock(&state_with_app_lock(Some(
            r#"{ "required": true, "maxIdleMinutes": 10, "lockWithSession": true }"#,
        )));
        assert!(lock.required);
        assert!(!lock.may_disable, "a required lock cannot be turned off");
        assert_eq!(lock.role.as_deref(), Some("r"));
        assert_eq!(lock.idle_minutes(0), 10, "never becomes the maximum");
        assert_eq!(lock.idle_minutes(30), 10, "longer is capped");
        assert_eq!(lock.idle_minutes(5), 5, "shorter is the person's");
        assert!(lock.with_session(false), "the policy decides");
    }

    #[test]
    fn a_role_without_app_lock_leaves_it_to_the_person() {
        let lock = app_lock(&state_with_app_lock(None));
        assert!(!lock.required);
        assert!(lock.may_disable);
        assert!(lock.allow_windows_hello);
    }

    #[test]
    fn a_pending_or_broken_policy_keeps_the_lock_that_is_there() {
        let state = AppState::new();
        *state.policy.write() = PolicyState::Broken {
            source: "test".into(),
            error: "unreadable".into(),
        };
        let lock = app_lock(&state);
        assert!(!lock.may_disable, "fails closed: the lock stays");
        assert!(!lock.required, "but what it would require is unknowable");
    }

    #[test]
    fn app_lock_fields_are_checked() {
        let parse = |lock: &str| {
            super::super::model::PolicyDoc::parse(&format!(
                r#"{{ "version": 1, "defaultRole": "r", "roles": {{ "r": {{ "appLock": {lock} }} }} }}"#
            ))
        };
        assert!(
            parse(r#"{ "required": true, "maxIdleMinute": 5 }"#).is_err(),
            "typo"
        );
        assert!(parse(r#"{ "maxIdleMinutes": 0 }"#).is_err(), "zero minutes");
        let (_, warnings) = parse(r#"{ "maxIdleMinutes": 5 }"#).unwrap();
        assert!(
            warnings.iter().any(|w| w.contains("appLock.required")),
            "{warnings:?}"
        );
        assert!(parse(r#"{ "required": true, "allowWindowsHello": false }"#).is_ok());
    }

    /// A state whose active policy gives the running account a role with
    /// `mcpMaxRows` set to `cap` (raw JSON), or none.
    fn state_with_mcp_max_rows(cap: Option<&str>) -> AppState {
        let state = AppState::new();
        let field = cap.map_or(String::new(), |c| format!(r#", "mcpMaxRows": {c}"#));
        let text = format!(
            r#"{{ "version": 1, "defaultRole": "r", "users": {{ {user:?}: "r" }},
                 "roles": {{ "r": {{ "rules": []{field} }} }} }}"#,
            user = current_user_or_test(),
        );
        let (doc, _) = super::super::model::PolicyDoc::parse(&text).unwrap();
        *state.policy.write() = PolicyState::Active {
            doc: Arc::new(doc),
            source: "test".into(),
            warnings: Vec::new(),
        };
        state
    }

    #[test]
    fn a_role_can_cap_the_mcp_row_limit() {
        assert_eq!(mcp_max_rows(&AppState::new()), None, "unmanaged");
        assert_eq!(mcp_max_rows(&state_with_mcp_max_rows(None)), None);
        assert_eq!(mcp_max_rows(&state_with_mcp_max_rows(Some("50"))), Some(50));
        let zero = super::super::model::PolicyDoc::parse(
            r#"{ "version": 1, "defaultRole": "r", "roles": { "r": { "mcpMaxRows": 0 } } }"#,
        );
        assert!(zero.is_err(), "a zero ceiling is a typo, not a policy");
    }

    #[test]
    fn downloading_a_tool_is_free_without_a_policy() {
        assert!(tool_downloads(&AppState::new()).is_ok());
    }

    #[test]
    fn under_a_policy_a_role_must_allow_downloading_a_tool() {
        // Off unless the role says so — a managed machine does not fetch an
        // executable because nobody thought to forbid it.
        let silent = tool_downloads(&state_allowing_downloads(None)).unwrap_err();
        assert!(
            silent.to_string().contains("allowToolDownloads"),
            "{silent}"
        );
        assert!(tool_downloads(&state_allowing_downloads(Some(false))).is_err());
        assert!(tool_downloads(&state_allowing_downloads(Some(true))).is_ok());
    }

    #[test]
    fn a_pending_or_broken_policy_blocks_downloading_a_tool() {
        let state = AppState::new();
        *state.policy.write() = PolicyState::Pending {
            source: "share".into(),
        };
        assert!(tool_downloads(&state).is_err());
        *state.policy.write() = PolicyState::Broken {
            source: "share".into(),
            error: "unreadable".into(),
        };
        assert!(tool_downloads(&state).is_err());
    }
}
