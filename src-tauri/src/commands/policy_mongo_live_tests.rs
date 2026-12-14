//! Free MongoDB reads under a rule that limits collections, against a real
//! server (ADR #145).
//!
//! The unit tests in `policy::resolve` and `db::mongo::reach` show what is
//! decided; these show that the decision holds on the paths that execute —
//! the AI's `bridge::exec::execute` and a person's guard + ad-hoc run — with
//! the server answering.
//!
//! `#[ignore]`d because they need a server. Point them at a **saved
//! HuginnDB profile** (read from this machine's `profiles.json`, its password
//! from the keychain, never printed) and name two collections of its database:
//!
//! ```text
//! HUGINNDB_TEST_MONGO_PROFILE=<profile id>
//! HUGINNDB_TEST_MONGO_VISIBLE=workOrderTask,workOrder   # the rule allows these
//! HUGINNDB_TEST_MONGO_HIDDEN=resource                   # and not this one
//! cargo test --features mcp policy_mongo_live -- --ignored --nocapture
//! ```
//!
//! Only reads are issued. A test whose variables are unset passes without
//! doing anything.

use std::sync::Arc;

use crate::bridge::protocol::BridgeRequest;
use crate::log_bus::{LogEntry, LogSink};
use crate::policy::PolicyState;
use crate::state::{ActivePool, AppState, ConnectionProfile};

struct Quiet;
impl LogSink for Quiet {
    fn log(&self, _: LogEntry) {}
}

struct Setup {
    state: AppState,
    id: String,
    visible: Vec<String>,
    hidden: String,
}

/// The profile's pool, under a policy that gives this machine's user one rule
/// over the profile's endpoint and database, limited to `visible`.
async fn setup() -> Option<Setup> {
    let id = std::env::var("HUGINNDB_TEST_MONGO_PROFILE").ok()?;
    let visible: Vec<String> = std::env::var("HUGINNDB_TEST_MONGO_VISIBLE")
        .ok()?
        .split(',')
        .map(|s| s.trim().to_string())
        .collect();
    let hidden = std::env::var("HUGINNDB_TEST_MONGO_HIDDEN").ok()?;
    let user = crate::policy::current_user();
    assert!(!user.is_empty(), "this machine's user is unknown");

    let profile: ConnectionProfile = crate::store::load_profiles()
        .expect("profiles.json")
        .into_iter()
        .find(|p| p.id == id)
        .expect("the profile id is not saved on this machine");
    assert_eq!(profile.driver, crate::state::Driver::Mongo);
    assert!(
        !profile.database.is_empty(),
        "the profile must name its database"
    );
    let password = crate::commands::connection::resolve_password(&profile).expect("password");

    let policy = serde_json::json!({
        "version": 1,
        "defaultRole": "none",
        "users": { user: "scoped" },
        "roles": {
            "none": {},
            "scoped": { "rules": [{
                "endpoint": { "driver": "mongodb", "host": profile.host, "port": profile.port },
                "databases": [profile.database],
                "relations": { "allow": visible },
                "human": ["select"],
                "ai": ["select"]
            }] }
        }
    });
    let (doc, _) = crate::policy::model::PolicyDoc::parse(&policy.to_string()).unwrap();

    let state = AppState::new();
    let (pool, _tunnel) = crate::db::pool::open_pool(
        &profile,
        &password,
        crate::net::route::RouteSource::Open {
            ssh_secret: None,
            known_hosts: state.known_hosts.clone(),
            vpn: None,
        },
        Default::default(),
    )
    .await
    .expect("connect");
    state.profiles.write().push(profile);
    state
        .connections
        .write()
        .insert(id.clone(), ActivePool::bare(pool));
    *state.policy.write() = PolicyState::Active {
        doc: Arc::new(doc),
        source: "policy_mongo_live_tests".into(),
        warnings: Vec::new(),
    };
    Some(Setup {
        state,
        id,
        visible,
        hidden,
    })
}

fn statement(s: &Setup, sql: String) -> BridgeRequest {
    BridgeRequest::RunStatement {
        connection_id: s.id.clone(),
        policy_id: s.id.clone(),
        sql,
        timeout_secs: Some(30),
        query_id: None,
    }
}

/// The AI's path: `bridge::exec::execute`, policy first, then the read.
async fn ai(s: &Setup, sql: String) -> Result<serde_json::Value, String> {
    crate::bridge::exec::execute(&s.state, &Quiet, &statement(s, sql))
        .await
        .map_err(|e| e.to_string())
}

/// A person's path: the query editor's guard, then the ad-hoc run.
async fn person(s: &Setup, sql: String) -> Result<usize, String> {
    crate::commands::guard::free_sql(&s.state, &s.id, &sql).map_err(|e| e.to_string())?;
    crate::commands::query::execute_with_state(&Quiet, &s.state, &s.id, &sql)
        .await
        .map(|r| r.rows.len())
        .map_err(|e| e.to_string())
}

#[tokio::test]
#[ignore]
async fn policy_mongo_live_reads_on_visible_collections_run() {
    let Some(s) = setup().await else { return };
    let (first, second) = (&s.visible[0], s.visible.get(1).unwrap_or(&s.visible[0]));

    assert!(!crate::policy::free_read_blocked(&s.state, &s.id));
    assert!(crate::policy::free_sql_blocked(&s.state, &s.id));

    let count = format!("db.{first}.countDocuments({{}})");
    let value = ai(&s, count.clone()).await.expect("AI count");
    println!("AI   {count} -> {value}");
    let rows = person(&s, count.clone()).await.expect("person count");
    println!("you  {count} -> {rows} row(s)");

    let find = format!("db.{first}.find({{}}).limit(3)");
    ai(&s, find.clone()).await.expect("AI find");
    assert!(person(&s, find).await.expect("person find") <= 3);

    let join = format!(
        "db.{first}.aggregate([{{ $limit: 2 }}, {{ $lookup: {{ from: \"{second}\", as: \"j\", pipeline: [{{ $limit: 1 }}] }} }}])"
    );
    ai(&s, join.clone())
        .await
        .expect("AI join between visible collections");
    person(&s, join)
        .await
        .expect("person join between visible collections");
}

#[tokio::test]
#[ignore]
async fn policy_mongo_live_what_reaches_a_hidden_collection_is_refused() {
    let Some(s) = setup().await else { return };
    let (first, hidden) = (&s.visible[0], &s.hidden);

    for sql in [
        format!("db.{hidden}.countDocuments({{}})"),
        format!("db.{first}.aggregate([{{ $unionWith: \"{hidden}\" }}])"),
        format!(
            "db.{first}.aggregate([{{ $facet: {{ a: [{{ $lookup: {{ from: \"{hidden}\", as: \"h\", pipeline: [] }} }}] }} }}])"
        ),
    ] {
        let err = ai(&s, sql.clone()).await.expect_err(&sql);
        println!("AI   {sql}\n     -> {err}");
        assert!(err.contains(hidden.as_str()), "{err}");
        let err = person(&s, sql.clone()).await.expect_err(&sql);
        assert!(err.contains(hidden.as_str()), "{err}");
    }

    // What the walk cannot vouch for stays free SQL, refused under this rule.
    let catalogue = format!("db.{first}.aggregate([{{ $listCatalog: {{}} }}])");
    let err = ai(&s, catalogue.clone()).await.expect_err(&catalogue);
    println!("AI   {catalogue}\n     -> {err}");
    assert!(err.contains("free-form"), "{err}");
}
