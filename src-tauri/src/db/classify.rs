//! Which write tier a single statement needs, across every driver.
//!
//! [`crate::db::sql::classify`] answers for SQL by first-keyword heuristic and
//! [`crate::db::mongo::shell::MongoOp::class`] answers for mongosh by parsing;
//! this module is the one place that picks between them. It exists because the
//! choice used to be made twice, differently, and neither copy was a compile
//! error:
//!
//! * The connector's `run_query` decided "is this Mongo?" by looking the
//!   resolved id up in its **own** connection map. With the desktop app serving
//!   the shared pool that map is empty (see `resolve_mongo_target`), so every
//!   bridged Mongo statement fell through to the SQL classifier. `db.c.find({})`
//!   starts with none of `select`/`with`/`show`/`explain`/`pragma`, so a plain
//!   read came back `DataWrite` and a `read-only` MongoDB connection was refused
//!   its own reads.
//! * `crate::bridge::server`'s `class_of` re-derived the tier with the same
//!   SQL-only classifier, so the app agreed for the same wrong reason.
//!
//! While the mongosh grammar had no DDL that was merely too strict. It stopped
//! being harmless when the grammar gained `createIndex` / `drop` /
//! `renameCollection`: both sides would have tiered those `DataWrite` and handed
//! a `data` connection the schema changes its policy denies — a privilege
//! escalation introduced by a grammar rule rather than by a permission change.
//!
//! The discriminator is the statement **text**, not the pool. That is the one
//! input both enforcement points always have, and it makes the decision pure and
//! testable without a server.

use crate::db::mongo::shell;
use crate::db::sql::{StmtClass, Verbs};

/// Everything `sql` does, whichever grammar it is written in.
///
/// An unparseable `db.…` statement is reported as doing everything, DDL
/// included — the strictest answer. It will fail at parse time anyway when it
/// runs, so the only thing this choice affects is which policies get to *reach*
/// that error, and the safe direction for an authorisation decision is to
/// assume the most.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn verbs_of(sql: &str) -> Verbs {
    if shell::looks_like_mongo(sql) {
        return shell::parse(sql)
            .map(|c| c.op.verbs())
            .unwrap_or(Verbs::ALL);
    }
    crate::db::sql::verbs(sql)
}

/// Why `sql` cannot be read, when it is a `db.…` statement the mongosh grammar
/// rejects — `None` for anything else, SQL included.
///
/// [`verbs_of`] reports such a statement as doing everything, which is the
/// right answer for *authorising* it and the wrong one for *explaining* a
/// refusal: a caller told "this one writes" about a `find` with a regex
/// literal goes looking for a write that is not there. This is what the
/// refusal should say instead.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn mongo_parse_error(sql: &str) -> Option<String> {
    if !shell::looks_like_mongo(sql) {
        return None;
    }
    shell::parse(sql).err().map(|e| match e {
        crate::error::AppError::InvalidInput(detail) => detail,
        other => other.to_string(),
    })
}

/// The tier `sql` requires, whichever grammar it is written in — derived from
/// [`verbs_of`], so a tier and a verb set can never describe the same statement
/// differently.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn classify_statement(sql: &str) -> StmtClass {
    verbs_of(sql).class()
}

/// Whether `sql` is a whole-relation `UPDATE`/`DELETE` with no predicate, in
/// either grammar — the footgun the MCP connector refuses at every tier.
///
/// Mongo was exempt from this guard while it lived only in [`crate::db::sql`],
/// so `db.users.deleteMany({})` was accepted at `data` while `DELETE FROM users`
/// was refused everywhere. Same operation, same blast radius, opposite answers.
#[cfg_attr(not(feature = "mcp"), allow(dead_code))]
pub fn is_unfiltered_write(sql: &str) -> bool {
    if shell::looks_like_mongo(sql) {
        return shell::parse(sql)
            .map(|c| c.op.is_unfiltered_write())
            .unwrap_or(false);
    }
    crate::db::sql::is_unfiltered_write(sql)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mongo_reads_are_reads() {
        for sql in [
            "db.users.find({})",
            "db.users.findOne({_id: 1})",
            "db.users.aggregate([{$match: {a: 1}}])",
            "db.users.countDocuments({})",
            "db.users.distinct(\"city\")",
        ] {
            assert_eq!(classify_statement(sql), StmtClass::Read, "{sql}");
        }
    }

    /// What a refusal of an unreadable `db.…` statement says: the parser's
    /// reason, never "this one writes". The tier stays the strictest.
    #[test]
    fn an_unreadable_mongo_statement_reports_why_not_that_it_writes() {
        for (sql, reason) in [
            ("db.c.find({}).toArray()", "toArray"),
            ("db.c.estimatedDocumentCount()", "estimatedDocumentCount"),
            ("db.c.find({ a: /x/i })", "unexpected character"),
            ("db.c.find({ d: ISODate('2024-01-01') })", "invalid date"),
            ("db.getCollectionNames()", "db.<collection>.<method>"),
        ] {
            let err = mongo_parse_error(sql).unwrap_or_else(|| panic!("{sql} parsed"));
            assert!(err.contains(reason), "{sql}: {err}");
            assert_eq!(classify_statement(sql), StmtClass::Ddl, "{sql}");
        }
    }

    #[test]
    fn a_readable_or_sql_statement_has_no_parse_error() {
        assert_eq!(mongo_parse_error("db.c.find({})"), None);
        assert_eq!(mongo_parse_error("db.c.insertOne({a: 1})"), None);
        assert_eq!(mongo_parse_error("SELECT 1"), None);
        assert_eq!(mongo_parse_error("DELETE FROM t"), None);
    }

    #[test]
    fn mongo_dml_is_data_write() {
        for sql in [
            "db.users.insertOne({a: 1})",
            "db.users.insertMany([{a: 1}])",
            "db.users.updateOne({a: 1}, {$set: {b: 2}})",
            "db.users.updateMany({a: 1}, {$set: {b: 2}})",
            "db.users.replaceOne({a: 1}, {a: 2})",
            "db.users.deleteOne({a: 1})",
            "db.users.deleteMany({a: 1})",
        ] {
            assert_eq!(classify_statement(sql), StmtClass::DataWrite, "{sql}");
        }
    }

    /// The escalation guard: every operation the grammar gained must land on the
    /// `full` tier, not on `data`.
    #[test]
    fn mongo_ddl_is_ddl() {
        for sql in [
            "db.users.createIndex({createdAt: -1})",
            "db.users.dropIndex(\"createdAt_-1\")",
            "db.users.hideIndex(\"createdAt_-1\")",
            "db.users.unhideIndex(\"createdAt_-1\")",
            "db.users.drop()",
            "db.users.renameCollection(\"clients\")",
        ] {
            assert_eq!(classify_statement(sql), StmtClass::Ddl, "{sql}");
        }
    }

    /// A leading comment must not change the tier, and this is the enforcement
    /// point where that mattered most.
    ///
    /// `looks_like_mongo` used to test the raw prefix, so a commented Mongo
    /// statement answered "not Mongo" and fell through to the SQL classifier —
    /// which has never heard of `deleteMany`. The whole-collection delete
    /// therefore slipped past `is_unfiltered_write`, the one guard the MCP
    /// connector refuses at every tier, while the identical statement without
    /// the comment was refused. Both halves of the decision now skip trivia
    /// through the same helper.
    #[test]
    fn a_leading_comment_does_not_change_the_tier() {
        for (bare, noted) in [
            (
                "db.users.find({})",
                "// read
db.users.find({})",
            ),
            (
                "db.users.updateOne({a: 1}, {$set: {b: 2}})",
                "/* touch up */ db.users.updateOne({a: 1}, {$set: {b: 2}})",
            ),
            (
                "db.users.drop()",
                "// gone
db.users.drop()",
            ),
        ] {
            assert_eq!(
                classify_statement(bare),
                classify_statement(noted),
                "{noted}"
            );
        }
    }

    #[test]
    fn a_leading_comment_does_not_hide_an_unfiltered_write() {
        for sql in [
            "db.users.deleteMany({})",
            "// housekeeping
db.users.deleteMany({})",
            "/* housekeeping */ db.users.deleteMany({})",
        ] {
            assert!(is_unfiltered_write(sql), "{sql}");
        }
        // And the guard still lets a predicated write through, commented or not.
        assert!(!is_unfiltered_write(
            "// scoped
db.users.deleteMany({a: 1})"
        ));
    }

    #[test]
    fn unparseable_mongo_falls_to_the_strictest_tier() {
        assert_eq!(classify_statement("db.users.explode()"), StmtClass::Ddl);
        assert_eq!(classify_statement("db.users."), StmtClass::Ddl);
    }

    /// A `db.` prefix is what routes to the Mongo grammar, so a SQL statement
    /// must not be able to acquire one by accident. Nothing in SQL starts that
    /// way, and these are the near misses.
    #[test]
    fn sql_still_goes_to_the_sql_classifier() {
        assert_eq!(
            classify_statement("SELECT * FROM db.users"),
            StmtClass::Read
        );
        assert_eq!(
            classify_statement("  select 1"),
            StmtClass::Read,
            "leading whitespace"
        );
        assert_eq!(
            classify_statement("UPDATE t SET a = 1 WHERE id = 1"),
            StmtClass::DataWrite
        );
        assert_eq!(classify_statement("DROP TABLE t"), StmtClass::Ddl);
        assert_eq!(classify_statement("TRUNCATE TABLE t"), StmtClass::Ddl);
        assert_eq!(classify_statement("SELECT a INTO t FROM u"), StmtClass::Ddl);
    }

    #[test]
    fn unfiltered_write_spans_both_grammars() {
        assert!(is_unfiltered_write("db.users.deleteMany({})"));
        assert!(is_unfiltered_write(
            "db.users.updateMany({}, {$set: {a: 1}})"
        ));
        assert!(is_unfiltered_write("DELETE FROM users"));

        assert!(!is_unfiltered_write("db.users.deleteMany({a: 1})"));
        assert!(!is_unfiltered_write(
            "db.users.updateMany({a: 1}, {$set: {b: 2}})"
        ));
        // The documented opt-in: a predicate that is trivially true.
        assert!(!is_unfiltered_write(
            "db.users.deleteMany({_id: {$exists: true}})"
        ));
        assert!(!is_unfiltered_write("DELETE FROM users WHERE 1=1"));
        // Scope-unambiguous by construction, and already behind `full` — the
        // SQL guard leaves `DROP TABLE` alone for the same reason.
        assert!(!is_unfiltered_write("db.users.drop()"));
        assert!(!is_unfiltered_write("db.users.deleteOne({})"));
    }

    #[test]
    fn verbs_route_by_grammar_and_agree_with_the_tier() {
        use crate::db::sql::Verbs;

        assert_eq!(verbs_of("db.t.deleteOne({_id: 1})"), Verbs::DELETE);
        assert_eq!(verbs_of("DELETE FROM t WHERE id = 1"), Verbs::DELETE);
        // An unparseable mongosh statement is assumed to do everything.
        assert_eq!(verbs_of("db.t.frobnicate({})"), Verbs::ALL);
        for sql in [
            "SELECT 1",
            "UPDATE t SET a = 1 WHERE id = 1",
            "DROP TABLE t",
            "db.t.find({})",
            "db.t.insertOne({})",
            "db.t.drop()",
            "db.t.frobnicate({})",
        ] {
            assert_eq!(classify_statement(sql), verbs_of(sql).class(), "{sql}");
        }
    }
}
