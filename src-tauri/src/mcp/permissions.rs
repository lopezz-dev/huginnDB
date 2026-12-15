//! What the connector tells the AI it may do, before it tries.
//!
//! The managed policy decides ([`crate::policy::ai_access`],
//! [`crate::policy::ai_relation_access`]); this module only crosses that
//! answer with the connection's MCP write policy and shapes it for
//! `list_connections` and `describe_table`. It is **advisory**:
//! `Huginn::require_verbs` and `bridge::exec::execute` refuse on their own,
//! whatever this says (as the app's own locks are, ADR #96). What it saves is
//! the call a model would otherwise spend finding out.
//!
//! Every field appears only when the policy narrows what `write_policy`
//! already says, so a machine without a policy — or a connection the policy
//! leaves alone — pays no tokens for it. Nothing here names a rule's patterns
//! or its `deny` list: connection-level answers are verbs and yes/no, and a
//! relation's writable columns are resolved against its real columns.

use crate::db::sql::Verbs;
use crate::policy::model::verb_names;
use crate::policy::{AiAccess, AiRelationAccess};
use crate::state::McpWritePolicy;
use serde::Serialize;

/// The `policy_limits` of one connection in `list_connections`.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct ConnectionLimits {
    /// What the AI may do here once the policy and the write policy are both
    /// applied, when that is less than `write_policy` alone promises. An upper
    /// bound: one table may allow less (`describe_table` says so).
    #[serde(skip_serializing_if = "Option::is_none")]
    can: Option<Vec<&'static str>>,
    /// Which free-form statements `run_query` and friends accept, when not all.
    #[serde(skip_serializing_if = "Option::is_none")]
    free_queries: Option<FreeQueries>,
    /// `false` when the Pulse tools, `running_queries`, `list_users` and
    /// `list_privileges` are refused; absent when they are open.
    #[serde(skip_serializing_if = "is_true")]
    monitor: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum FreeQueries {
    /// No free text at all: only the table tools.
    None,
    /// MongoDB reads only, each judged by the collections it names.
    MongoReads,
}

fn is_true(b: &bool) -> bool {
    *b
}

/// `policy_limits` for a connection, or `None` when the policy narrows
/// nothing beyond `write`.
pub(super) fn connection_limits(
    access: Option<AiAccess>,
    write: McpWritePolicy,
) -> Option<ConnectionLimits> {
    let access = access?;
    let limits = ConnectionLimits {
        can: narrowed(access.verbs, write),
        free_queries: if !access.free_read {
            Some(FreeQueries::None)
        } else if !access.free_sql {
            Some(FreeQueries::MongoReads)
        } else {
            None
        },
        monitor: access.monitor,
    };
    let open = limits.can.is_none() && limits.free_queries.is_none() && limits.monitor;
    (!open).then_some(limits)
}

/// The `policy_limits` of one relation in `describe_table`.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct RelationLimits {
    /// As [`ConnectionLimits`]' `can`, for this relation.
    #[serde(skip_serializing_if = "Option::is_none")]
    can: Option<Vec<&'static str>>,
    /// The columns `insert_row` may give a value to and `update_cell` may
    /// change, per verb, when that is fewer than all of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    writable_columns: Option<WritableColumns>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct WritableColumns {
    #[serde(skip_serializing_if = "Option::is_none")]
    insert: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<Vec<String>>,
}

/// `policy_limits` for a relation, or `None` when the policy narrows nothing
/// beyond `write`.
pub(super) fn relation_limits(
    access: Option<AiRelationAccess>,
    write: McpWritePolicy,
) -> Option<RelationLimits> {
    let access = access?;
    let effective = access.verbs.intersection(write.verbs());
    // A column list for a verb the AI cannot use here would only be noise.
    let columns =
        |verb: Verbs, list: Option<Vec<String>>| list.filter(|_| effective.contains(verb));
    let insert = columns(Verbs::INSERT, access.insert_columns);
    let update = columns(Verbs::UPDATE, access.update_columns);
    let limits = RelationLimits {
        can: narrowed(access.verbs, write),
        writable_columns: (insert.is_some() || update.is_some())
            .then_some(WritableColumns { insert, update }),
    };
    (limits.can.is_some() || limits.writable_columns.is_some()).then_some(limits)
}

/// The column names of a `describe_table` answer (`columns[].name`), which
/// the writable-column lists are resolved against.
pub(super) fn column_names(structure: &serde_json::Value) -> Vec<String> {
    structure
        .get("columns")
        .and_then(serde_json::Value::as_array)
        .map(|cols| {
            cols.iter()
                .filter_map(|c| c.get("name").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Add `limits` to a `describe_table` answer as `policy_limits`, beside its
/// columns. An answer that is not an object is left alone.
pub(super) fn attach(structure: &mut serde_json::Value, limits: Option<RelationLimits>) {
    let (Some(limits), Some(obj)) = (limits, structure.as_object_mut()) else {
        return;
    };
    if let Ok(value) = serde_json::to_value(limits) {
        obj.insert("policy_limits".into(), value);
    }
}

/// The verbs left once `write` is applied to `granted`, when that is fewer
/// than `write` alone allows — the case `write_policy` cannot express.
fn narrowed(granted: Verbs, write: McpWritePolicy) -> Option<Vec<&'static str>> {
    let promised = write.verbs();
    let effective = granted.intersection(promised);
    (effective != promised).then(|| verb_names(effective))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn access(verbs: Verbs, free_sql: bool, free_read: bool, monitor: bool) -> AiAccess {
        AiAccess {
            verbs,
            free_sql,
            free_read,
            monitor,
        }
    }

    fn json<T: Serialize>(v: &T) -> String {
        serde_json::to_string(v).unwrap()
    }

    #[test]
    fn nothing_is_shown_without_a_policy_or_when_it_narrows_nothing() {
        assert_eq!(connection_limits(None, McpWritePolicy::Full), None);
        assert_eq!(
            connection_limits(
                Some(access(Verbs::ALL, true, true, true)),
                McpWritePolicy::Data
            ),
            None
        );
        // The write policy already says read-only; a policy granting only
        // `select` adds nothing to that.
        assert_eq!(
            connection_limits(
                Some(access(Verbs::SELECT, true, true, true)),
                McpWritePolicy::ReadOnly
            ),
            None
        );
        assert_eq!(relation_limits(None, McpWritePolicy::Full), None);
    }

    #[test]
    fn a_narrower_policy_is_shown_compactly() {
        let limits = connection_limits(
            Some(access(Verbs::SELECT | Verbs::INSERT, false, false, false)),
            McpWritePolicy::Full,
        )
        .unwrap();
        assert_eq!(
            json(&limits),
            r#"{"can":["select","insert"],"free_queries":"none","monitor":false}"#
        );
        let mongo = connection_limits(
            Some(access(Verbs::ALL, false, true, true)),
            McpWritePolicy::Full,
        )
        .unwrap();
        assert_eq!(json(&mongo), r#"{"free_queries":"mongo_reads"}"#);
    }

    #[test]
    fn a_relation_shows_only_columns_for_verbs_the_ai_can_use() {
        let rel = AiRelationAccess {
            verbs: Verbs::SELECT | Verbs::INSERT | Verbs::UPDATE,
            insert_columns: Some(vec!["number".into(), "total".into()]),
            update_columns: Some(vec![]),
        };
        assert_eq!(
            json(&relation_limits(Some(rel.clone()), McpWritePolicy::Full).unwrap()),
            r#"{"can":["select","insert","update"],"writable_columns":{"insert":["number","total"],"update":[]}}"#
        );
        // Read-only already rules the writes out: no column lists, no `can`.
        assert_eq!(relation_limits(Some(rel), McpWritePolicy::ReadOnly), None);
    }
}
