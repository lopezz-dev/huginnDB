//! Editing and deleting documents by the `_id` the grid shows, against a real
//! server (ADR #154).
//!
//! The unit tests in `values` and `query` show which BSON values a displayed
//! `_id` could be and which one a write picks; these show that the server
//! agrees — that the document a write reaches is the one whose `_id` has that
//! type, for an `ObjectId`, a string of 24 hex digits, an integer and a UUID.
//!
//! `#[ignore]`d because they need a server they may **write to**: each test
//! creates its own collection (`huginndb_id_test_<n>`) in the URI's database,
//! and drops it at the end. Point them at a throwaway server, never a real one:
//!
//! ```text
//! HUGINNDB_TEST_MONGO_URI=mongodb://127.0.0.1:27099/huginndb_test
//! cargo test --features mcp id_live -- --ignored --nocapture
//! ```
//!
//! A test whose variable is unset passes without doing anything.

use std::str::FromStr;
use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use mongodb::bson::{doc, oid::ObjectId, Bson, Document, Uuid};
use serde_json::Value;

use super::query::{apply_paste, build_filter, delete_rows, unset_field, update_cell, PasteSet};
use super::values::bson_to_json;
use crate::commands::query::{ColumnFilter, FilterOp};
use crate::state::MongoConn;

const HEX: &str = "507f1f77bcf86cd799439011";
const UUID: &str = "6c4dd3a4-1c9d-4f5a-9c9f-1d0f6c4dd3a4";

/// A connection to the test server and a fresh, empty collection on it.
async fn setup(suffix: &str) -> Option<(MongoConn, mongodb::Collection<Document>, String)> {
    let uri = std::env::var("HUGINNDB_TEST_MONGO_URI").ok()?;
    let client = mongodb::Client::with_uri_str(&uri).await.expect("client");
    let database = client
        .default_database()
        .expect("the URI must name its database")
        .name()
        .to_string();
    let name = format!("huginndb_id_test_{suffix}");
    let coll = client.database(&database).collection::<Document>(&name);
    coll.drop().await.expect("drop a leftover collection");
    let conn = MongoConn {
        client,
        database: Some(database),
        sockets: Arc::new(AtomicU32::new(0)),
    };
    Some((conn, coll, name))
}

/// The four `_id` types the grid has to address, as stored.
fn ids() -> Vec<Bson> {
    vec![
        Bson::ObjectId(ObjectId::from_str(HEX).unwrap()),
        Bson::String("65f1c2d3e4b5a60718293a4b".into()),
        Bson::Int32(42),
        Bson::from(Uuid::parse_str(UUID).unwrap()),
    ]
}

async fn field_of(coll: &mongodb::Collection<Document>, id: &Bson, field: &str) -> Option<Bson> {
    coll.find_one(doc! { "_id": id.clone() })
        .await
        .unwrap()
        .and_then(|d| d.get(field).cloned())
}

#[tokio::test]
#[ignore = "needs a throwaway MongoDB server: HUGINNDB_TEST_MONGO_URI"]
async fn id_live_each_id_type_is_edited_unset_and_deleted_by_its_display() {
    let Some((conn, coll, name)) = setup("types").await else {
        return;
    };
    for id in ids() {
        coll.insert_one(doc! { "_id": id, "note": "old", "extra": 1 })
            .await
            .unwrap();
    }

    for id in ids() {
        // What the grid holds for the row, and sends back unchanged.
        let shown = bson_to_json(&id);
        let n = update_cell(&conn, &name, &shown, "note", Some("new"), Some("string"))
            .await
            .unwrap();
        assert_eq!(n, 1, "update by {shown} reached nothing");
        assert_eq!(
            field_of(&coll, &id, "note").await,
            Some(Bson::String("new".into()))
        );

        let n = unset_field(&conn, &name, &shown, "extra").await.unwrap();
        assert_eq!(n, 1, "unset by {shown} reached nothing");
        assert_eq!(field_of(&coll, &id, "extra").await, None);

        // The page reload filter finds it by the same display (and the trimmed
        // row's load-back, which is this filter with `eq`).
        let filter = build_filter(
            &[ColumnFilter {
                column: "_id".into(),
                op: FilterOp::Eq,
                value: shown.clone(),
                value2: Value::Null,
                values: Vec::new(),
            }],
            None,
            &[],
        );
        assert_eq!(coll.count_documents(filter).await.unwrap(), 1, "{shown}");
    }

    let shown: Vec<Value> = ids().iter().map(bson_to_json).collect();
    let n = delete_rows(&conn, &name, &shown).await.unwrap();
    assert_eq!(n, 4);
    assert_eq!(coll.count_documents(doc! {}).await.unwrap(), 0);
    coll.drop().await.unwrap();
}

#[tokio::test]
#[ignore = "needs a throwaway MongoDB server: HUGINNDB_TEST_MONGO_URI"]
async fn id_live_a_string_id_is_not_mistaken_for_the_object_id_it_looks_like() {
    let Some((conn, coll, name)) = setup("string").await else {
        return;
    };
    // Only the string exists: before ADR #154 the write was sent to
    // ObjectId(HEX), matched nothing, and the cell could not be saved.
    coll.insert_one(doc! { "_id": HEX, "note": "old" })
        .await
        .unwrap();
    let shown = Value::from(HEX);
    assert_eq!(
        update_cell(&conn, &name, &shown, "note", Some("new"), Some("string"))
            .await
            .unwrap(),
        1
    );
    let sets = [PasteSet {
        id: &shown,
        field: "pasted",
        value: Some("yes"),
        type_hint: Some("string"),
    }];
    let pasted = apply_paste(&conn, &name, &sets, &[]).await.unwrap();
    assert_eq!(pasted.updated, 1);
    assert_eq!(
        field_of(&coll, &Bson::String(HEX.into()), "pasted").await,
        Some(Bson::String("yes".into()))
    );
    assert_eq!(delete_rows(&conn, &name, &[shown]).await.unwrap(), 1);

    // With both present, nothing is written and the refusal says why.
    let oid = Bson::ObjectId(ObjectId::from_str(HEX).unwrap());
    coll.insert_one(doc! { "_id": HEX, "note": "s" })
        .await
        .unwrap();
    coll.insert_one(doc! { "_id": oid.clone(), "note": "o" })
        .await
        .unwrap();
    let err = update_cell(
        &conn,
        &name,
        &Value::from(HEX),
        "note",
        Some("x"),
        Some("string"),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("ambiguous"), "{err}");
    let err = delete_rows(&conn, &name, &[Value::from(HEX)])
        .await
        .unwrap_err();
    assert!(err.to_string().contains("ambiguous"), "{err}");
    assert_eq!(coll.count_documents(doc! {}).await.unwrap(), 2);
    // Extended JSON still names one of them exactly.
    let typed = serde_json::json!({ "$oid": HEX });
    assert_eq!(delete_rows(&conn, &name, &[typed]).await.unwrap(), 1);
    assert_eq!(
        field_of(&coll, &Bson::String(HEX.into()), "note").await,
        Some(Bson::String("s".into()))
    );
    coll.drop().await.unwrap();
}
