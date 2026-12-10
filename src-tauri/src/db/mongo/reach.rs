//! Which collections a parsed MongoDB read reaches — or `None` when that
//! cannot be told for certain (ADR #145).
//!
//! The managed policy refuses free text under a rule that limits relations
//! (D3), because no text check can say which relations a SQL statement
//! touches. A mongosh command is different: [`super::shell::parse`] turns it
//! into a [`ParsedCommand`] — the very structure the executor runs — and that
//! names its collection, plus every other one a pipeline stage pulls in. So a
//! read can be judged collection by collection, like a browse.
//!
//! **Fails closed.** Anything this module does not recognise makes the whole
//! answer `None`, and the caller falls back to D3: a `$lookup` whose `from` is
//! not a plain name, a stage that is not a one-key document, a stage that
//! reports on the server rather than on a collection. The direction it may err
//! in is refusing a read it could have allowed, never the other way.
//!
//! Only reads: a write's reach is its collection, but under a rule that limits
//! columns (ADR #113) the fields it writes would have to be read too, and that
//! is not done here. [`of_command`] answers `None` for every write.

use super::shell::{MongoOp, ParsedCommand};
use mongodb::bson::{Bson, Document};

/// Stages that report on the server, its sessions or its catalogue rather
/// than on the collection they run on: other people's operations
/// (`$currentOp`, `$listSessions`, `$queryStats`), every collection's name
/// (`$listCatalog`, `$listClusterCatalog`). A rule that limits collections
/// cannot vouch for what they return, so their presence makes the reach
/// unknown. Matched by name, case-sensitively, as the server matches them.
const REPORTS_BEYOND_THE_COLLECTION: &[&str] = &[
    "$currentOp",
    "$listSessions",
    "$listLocalSessions",
    "$listCatalog",
    "$listClusterCatalog",
    "$listSampledQueries",
    "$queryStats",
    "$querySettings",
    "$shardedDataDistribution",
];

/// The collections `command` reads, its own first, each once — when it is a
/// read whose reach is known. `None` for a write, and for a read this module
/// cannot vouch for.
pub fn of_command(command: &ParsedCommand) -> Option<Vec<String>> {
    // Exhaustive on purpose: a new operation must say whether it is a read
    // with a known reach before it compiles, because a guess here is a read
    // of a collection the policy hides (convention #49).
    match &command.op {
        MongoOp::Find { .. } | MongoOp::Count { .. } | MongoOp::Distinct { .. } => {
            Some(vec![command.collection.clone()])
        }
        MongoOp::Aggregate { pipeline } => {
            // An aggregation ending in `$out`/`$merge` writes (ADR #93).
            if !command.op.is_read() {
                return None;
            }
            of_pipeline(&command.collection, pipeline)
        }
        MongoOp::InsertOne { .. }
        | MongoOp::InsertMany { .. }
        | MongoOp::UpdateOne { .. }
        | MongoOp::UpdateMany { .. }
        | MongoOp::ReplaceOne { .. }
        | MongoOp::DeleteOne { .. }
        | MongoOp::DeleteMany { .. }
        | MongoOp::CreateIndex { .. }
        | MongoOp::DropIndex { .. }
        | MongoOp::SetIndexHidden { .. }
        | MongoOp::DropCollection
        | MongoOp::RenameCollection { .. } => None,
    }
}

/// The collections a pipeline over `source` reads: `source` first, then every
/// collection a `$lookup`, `$graphLookup` or `$unionWith` names — inside
/// nested pipelines and `$facet` branches too. `None` when any stage is not
/// understood. Write stages are not judged here: whether the pipeline writes
/// is [`MongoOp::verbs`]'s question.
pub fn of_pipeline(source: &str, pipeline: &[Document]) -> Option<Vec<String>> {
    let mut reached = vec![source.to_string()];
    walk(pipeline, &mut reached)?;
    Some(reached)
}

fn walk(stages: &[Document], reached: &mut Vec<String>) -> Option<()> {
    for stage in stages {
        // A stage is a one-key document; anything else the server refuses,
        // and this module does not guess at.
        let mut entries = stage.iter();
        let (name, body) = entries.next()?;
        if entries.next().is_some() {
            return None;
        }
        match name.as_str() {
            "$lookup" => {
                let body = body.as_document()?;
                // `from` may be absent when the sub-pipeline starts from
                // `$documents`; when present it must be a plain name — the
                // `{ db, coll }` form reaches another database.
                if let Some(from) = body.get("from") {
                    add(reached, from.as_str()?);
                }
                if let Some(sub) = body.get("pipeline") {
                    walk(&stages_of(sub)?, reached)?;
                }
            }
            "$graphLookup" => add(reached, body.as_document()?.get("from")?.as_str()?),
            "$unionWith" => match body {
                Bson::String(coll) => add(reached, coll),
                Bson::Document(spec) => {
                    if let Some(coll) = spec.get("coll") {
                        add(reached, coll.as_str()?);
                    }
                    if let Some(sub) = spec.get("pipeline") {
                        walk(&stages_of(sub)?, reached)?;
                    }
                }
                _ => return None,
            },
            "$facet" => {
                for (_, branch) in body.as_document()? {
                    walk(&stages_of(branch)?, reached)?;
                }
            }
            other if REPORTS_BEYOND_THE_COLLECTION.contains(&other) => return None,
            _ => {}
        }
    }
    Some(())
}

/// A sub-pipeline: an array of stage documents, or `None`.
fn stages_of(value: &Bson) -> Option<Vec<Document>> {
    value
        .as_array()?
        .iter()
        .map(|stage| stage.as_document().cloned())
        .collect()
}

fn add(reached: &mut Vec<String>, collection: &str) {
    if !reached.iter().any(|c| c == collection) {
        reached.push(collection.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::mongo::shell::parse;

    fn reach(text: &str) -> Option<Vec<String>> {
        of_command(&parse(text).expect("parses"))
    }

    #[test]
    fn a_find_count_or_distinct_reaches_its_collection() {
        let one = Some(vec!["workOrderTask".to_string()]);
        assert_eq!(
            reach(
                r#"db.workOrderTask.countDocuments({ no: "SCARA", status: "Open", deleted: false, quantity: { $gt: 0 } })"#
            ),
            one
        );
        assert_eq!(
            reach(r#"db.workOrderTask.find({ status: "Open" }).limit(5)"#),
            one
        );
        assert_eq!(reach(r#"db.workOrderTask.distinct("status")"#), one);
    }

    #[test]
    fn an_aggregation_without_joins_reaches_its_source() {
        assert_eq!(
            reach(
                r#"db.t.aggregate([{ $match: { a: 1 } }, { $group: { _id: "$b", n: { $sum: 1 } } }])"#
            ),
            Some(vec!["t".to_string()])
        );
    }

    #[test]
    fn joins_add_every_collection_they_name_nested_ones_included() {
        assert_eq!(
            reach(
                r#"db.t.aggregate([
                    { $lookup: { from: "u", localField: "a", foreignField: "b", as: "x",
                                 pipeline: [{ $lookup: { from: "v", as: "y", pipeline: [] } }] } },
                    { $graphLookup: { from: "w", startWith: "$a", connectFromField: "a",
                                      connectToField: "b", as: "g" } },
                    { $unionWith: { coll: "z", pipeline: [{ $unionWith: "u" }] } },
                    { $facet: { left: [{ $lookup: { from: "f", as: "q", pipeline: [] } }], right: [] } }
                ])"#
            ),
            Some(["t", "u", "v", "w", "z", "f"].map(String::from).to_vec())
        );
    }

    #[test]
    fn a_lookup_over_documents_names_no_extra_collection() {
        assert_eq!(
            reach(
                r#"db.t.aggregate([{ $lookup: { as: "x", pipeline: [{ $documents: [{ a: 1 }] }] } }])"#
            ),
            Some(vec!["t".to_string()])
        );
    }

    #[test]
    fn what_it_cannot_vouch_for_is_unknown() {
        // Another database.
        assert_eq!(
            reach(
                r#"db.t.aggregate([{ $lookup: { from: { db: "other", coll: "u" }, as: "x", pipeline: [] } }])"#
            ),
            None
        );
        // A `from` that is not a string.
        assert_eq!(
            reach(r#"db.t.aggregate([{ $graphLookup: { from: 1, as: "g" } }])"#),
            None
        );
        // A malformed stage.
        assert_eq!(
            reach(r#"db.t.aggregate([{ $match: {}, $limit: 1 }])"#),
            None
        );
        // A stage that reports on the server.
        assert_eq!(reach(r#"db.t.aggregate([{ $listCatalog: {} }])"#), None);
        assert_eq!(
            reach(r#"db.t.aggregate([{ $facet: { a: [{ $currentOp: {} }] } }])"#),
            None
        );
        // A sub-pipeline that is not an array of stages.
        assert_eq!(
            reach(r#"db.t.aggregate([{ $unionWith: { coll: "u", pipeline: 1 } }])"#),
            None
        );
    }

    #[test]
    fn writes_have_no_reach_here() {
        assert_eq!(
            reach(r#"db.t.updateOne({ a: 1 }, { $set: { b: 2 } })"#),
            None
        );
        assert_eq!(reach(r#"db.t.insertOne({ a: 1 })"#), None);
        assert_eq!(reach(r#"db.t.deleteMany({ a: 1 })"#), None);
        assert_eq!(
            reach(r#"db.t.aggregate([{ $match: {} }, { $out: "u" }])"#),
            None
        );
        assert_eq!(
            reach(r#"db.t.aggregate([{ $match: {} }, { $merge: { into: "u" } }])"#),
            None
        );
    }
}
