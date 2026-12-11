//! What a pool's route to its server does, pinned end to end against an
//! in-process SSH bastion ([`crate::db::ssh::fixture`]).
//!
//! The SSH session itself is tested in `db::ssh`. What was not tested before
//! this file is the *wiring* around it: which server a driver asks the tunnel
//! for, that a per-database view reuses its parent's tunnel instead of logging
//! in again, which profiles are refused before a single SSH login, and that
//! the tunnel goes away with whoever holds it. These tests were written
//! against the code as it stood before the route was given one owner, so they
//! describe behaviour rather than a design; a refactor may change how they
//! call in, never what they assert.
//!
//! No database is needed. The bastion forwards every channel to a port nothing
//! listens on, so a driver gets as far as its first byte through the tunnel
//! and fails there — after the bastion has recorded everything these tests
//! look at.

use crate::db::pool::{open_pool, open_pool_routed, PoolLimits, TunnelRoute};
use crate::db::ssh::fixture::{bastion_forwarding_to, Seen};
use crate::error::AppError;
use crate::state::{
    ActiveConnections, ActivePool, ConnectionProfile, DbPool, Driver, HostKeyPolicy, SshAuth,
    SshTunnel,
};
use crate::testkit;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// A local server that hangs up on every connection the moment it arrives.
///
/// Not a closed port: the bastion would then drop the channel without closing
/// it, and a driver would sit out its whole connect timeout waiting for a
/// greeting. A hang-up reaches the driver as an end of stream at once.
async fn hang_up_port() -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });
    port
}

/// A bastion whose channels all lead to a server that hangs up.
async fn dead_end_bastion() -> (u16, Arc<Seen>) {
    bastion_forwarding_to(hang_up_port().await).await
}

fn tunnel_to(port: u16) -> SshTunnel {
    SshTunnel {
        host: "127.0.0.1".into(),
        port,
        username: "u".into(),
        auth: SshAuth::Password,
        local_port: 0,
        host_key_policy: HostKeyPolicy::AcceptAny,
    }
}

fn tunnelled(driver: Driver, host: &str, bastion_port: u16) -> ConnectionProfile {
    ConnectionProfile {
        driver,
        host: host.into(),
        // Blank: the route must resolve the driver's default before it asks
        // the bastion for anything.
        port: 0,
        ssh_tunnel: Some(tunnel_to(bastion_port)),
        ..testkit::profile("p")
    }
}

fn targets(seen: &Seen) -> Vec<(String, u32)> {
    seen.targets.lock().clone()
}

async fn eventually(what: &str, check: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !check() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Whether something accepts connections on `127.0.0.1:port`.
async fn listening(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

fn dummy_pool() -> DbPool {
    DbPool::Sqlite(
        sqlx::sqlite::SqlitePoolOptions::new()
            .connect_lazy("sqlite::memory:")
            .expect("lazy pool construction does not touch the filesystem"),
    )
}

/// A tunnelled SQL pool asks the bastion for the profile's own server, at the
/// port the driver defaults to when the profile names none — and a pool that
/// fails to open does not leave its tunnel behind.
#[tokio::test]
async fn a_tunnelled_sql_pool_asks_the_bastion_for_its_own_server() {
    for (driver, port) in [(Driver::Postgres, 5432), (Driver::Mysql, 3306)] {
        let (bastion, seen) = dead_end_bastion().await;
        let profile = tunnelled(driver, "db.internal", bastion);

        let opened = open_pool(
            &profile,
            "pw",
            Some("ssh-pw".into()),
            Default::default(),
            PoolLimits::default(),
        )
        .await;

        assert!(
            opened.is_err(),
            "{driver:?}: nothing answers behind the tunnel"
        );
        assert_eq!(seen.logins.load(Ordering::SeqCst), 1, "{driver:?}");
        assert_eq!(
            targets(&seen).first(),
            Some(&("db.internal".to_string(), port)),
            "{driver:?}"
        );
        eventually("the failed pool's tunnel to close", || {
            seen.live.load(Ordering::SeqCst) == 0
        })
        .await;
    }
}

/// SQL Server routes the same way, to the host with any `\INSTANCE` taken off.
#[tokio::test]
async fn a_tunnelled_sql_server_pool_asks_the_bastion_for_its_own_server() {
    let (bastion, seen) = dead_end_bastion().await;
    let profile = tunnelled(Driver::MsSql, "sql.internal", bastion);

    let opened = crate::db::mssql::open_pool(
        &profile,
        "pw",
        TunnelRoute::Dial(Some("ssh-pw".into())),
        Default::default(),
        PoolLimits::default(),
    )
    .await;

    assert!(opened.is_err());
    assert_eq!(seen.logins.load(Ordering::SeqCst), 1);
    assert_eq!(
        targets(&seen).first(),
        Some(&("sql.internal".to_string(), 1433))
    );
}

/// A per-database view reaches its server through the tunnel its parent
/// already holds: a channel more, never a login more.
#[tokio::test]
async fn a_view_rides_its_parents_tunnel_without_logging_in_again() {
    for driver in [Driver::Postgres, Driver::Mysql, Driver::MsSql] {
        let (bastion, seen) = dead_end_bastion().await;
        let parent = tunnelled(driver, "db.internal", bastion);
        let tunnel = crate::db::ssh::open_tunnel(
            parent.ssh_tunnel.as_ref().unwrap(),
            Some("ssh-pw".into()),
            "db.internal",
            parent.effective_port(),
            Default::default(),
        )
        .await
        .unwrap();
        assert_eq!(seen.logins.load(Ordering::SeqCst), 1);

        let view = ConnectionProfile {
            database: "other".into(),
            ..parent.clone()
        };
        let opened = open_pool_routed(
            &view,
            "pw",
            TunnelRoute::Through(tunnel.local_port),
            Default::default(),
            PoolLimits::default(),
        )
        .await;

        assert!(opened.is_err(), "{driver:?}");
        assert_eq!(
            seen.logins.load(Ordering::SeqCst),
            1,
            "{driver:?}: a view must not log in to the bastion"
        );
        assert!(
            !targets(&seen).is_empty(),
            "{driver:?}: the view's connection went through the parent's tunnel"
        );
        drop(tunnel);
    }
}

/// A named SQL Server instance is resolved over UDP, which no tunnel carries:
/// refused before a single login reaches the bastion.
#[tokio::test]
async fn a_named_sql_server_instance_is_refused_before_any_ssh_login() {
    let (bastion, seen) = dead_end_bastion().await;
    let profile = tunnelled(Driver::MsSql, r"sql.internal\ERP", bastion);

    let opened = crate::db::mssql::open_pool(
        &profile,
        "pw",
        TunnelRoute::Dial(Some("ssh-pw".into())),
        Default::default(),
        PoolLimits::default(),
    )
    .await;

    assert!(matches!(opened, Err(AppError::InvalidInput(_))));
    assert_eq!(seen.attempts.load(Ordering::SeqCst), 0);
}

/// A MongoDB seed list names several hosts, which one forwarded port cannot
/// stand in for: refused before a single login reaches the bastion.
#[tokio::test]
async fn a_multi_host_mongo_uri_is_refused_before_any_ssh_login() {
    let (bastion, seen) = dead_end_bastion().await;
    let profile = ConnectionProfile {
        connection_string: Some("mongodb://a.internal:27017,b.internal:27017/app".into()),
        ..tunnelled(Driver::Mongo, "", bastion)
    };

    let opened = open_pool(
        &profile,
        "pw",
        Some("ssh-pw".into()),
        Default::default(),
        PoolLimits::default(),
    )
    .await;

    assert!(matches!(opened, Err(AppError::InvalidInput(_))));
    assert_eq!(seen.attempts.load(Ordering::SeqCst), 0);
}

/// A tunnelled single-host MongoDB pool asks the bastion for the host in its
/// URI, not for the profile's host field.
#[tokio::test]
async fn a_tunnelled_mongo_pool_asks_the_bastion_for_the_host_in_its_uri() {
    let (bastion, seen) = dead_end_bastion().await;
    let profile = ConnectionProfile {
        connection_string: Some("mongodb://mongo.internal:27018/app".into()),
        ..tunnelled(Driver::Mongo, "ignored.internal", bastion)
    };

    // The driver connects lazily, so opening may well succeed; what matters
    // is where its first connection went.
    let opened = open_pool(
        &profile,
        "pw",
        Some("ssh-pw".into()),
        Default::default(),
        PoolLimits::default(),
    )
    .await;

    assert_eq!(seen.logins.load(Ordering::SeqCst), 1);
    eventually("the driver's first connection through the tunnel", || {
        !targets(&seen).is_empty()
    })
    .await;
    assert_eq!(
        targets(&seen).first(),
        Some(&("mongo.internal".to_string(), 27018))
    );
    drop(opened);
}

/// A MongoDB view reuses its parent's client and never opens a pool, so a
/// MongoDB pool asked to share another pool's tunnel is a mistake and says so.
#[tokio::test]
async fn a_mongo_pool_never_shares_another_pools_tunnel() {
    let (bastion, seen) = dead_end_bastion().await;
    let profile = tunnelled(Driver::Mongo, "mongo.internal", bastion);

    let opened = open_pool_routed(
        &profile,
        "pw",
        TunnelRoute::Through(1),
        Default::default(),
        PoolLimits::default(),
    )
    .await;

    assert!(matches!(opened, Err(AppError::InvalidInput(_))));
    assert_eq!(seen.attempts.load(Ordering::SeqCst), 0);
}

/// The connection map tells a view, the `mongosh` terminal and the MCP
/// connector where the parent's tunnel listens; a connection without one, or
/// one that is not open, has nothing to offer.
#[tokio::test]
async fn the_connection_map_hands_out_the_parents_tunnel() {
    let (bastion, _seen) = dead_end_bastion().await;
    let tunnel = crate::db::ssh::open_tunnel(
        &tunnel_to(bastion),
        Some("ssh-pw".into()),
        "db.internal",
        5432,
        Default::default(),
    )
    .await
    .unwrap();
    let port = tunnel.local_port;

    let mut connections = ActiveConnections::default();
    connections.insert(
        "tunnelled".into(),
        ActivePool {
            _ssh: Some(tunnel),
            ..ActivePool::bare(dummy_pool())
        },
    );
    connections.insert("direct".into(), ActivePool::bare(dummy_pool()));

    assert_eq!(connections.tunnel_port("tunnelled"), Some(port));
    assert_eq!(connections.tunnel_port("direct"), None);
    assert_eq!(connections.tunnel_port("closed"), None);
}

/// The tunnel lives exactly as long as the pool that owns it: removing that
/// pool from the map closes the local listener and the bastion session.
#[tokio::test]
async fn closing_the_owning_pool_closes_its_tunnel() {
    let (bastion, seen) = dead_end_bastion().await;
    let tunnel = crate::db::ssh::open_tunnel(
        &tunnel_to(bastion),
        Some("ssh-pw".into()),
        "db.internal",
        5432,
        Default::default(),
    )
    .await
    .unwrap();
    let port = tunnel.local_port;

    let mut connections = ActiveConnections::default();
    connections.insert(
        "p".into(),
        ActivePool {
            _ssh: Some(tunnel),
            ..ActivePool::bare(dummy_pool())
        },
    );
    assert!(listening(port).await);
    assert_eq!(seen.live.load(Ordering::SeqCst), 1);

    drop(connections.remove("p"));

    eventually("the local listener to close", || {
        // `listening` is async; probe synchronously instead.
        std::net::TcpStream::connect(("127.0.0.1", port)).is_err()
    })
    .await;
    eventually("the bastion session to end", || {
        seen.live.load(Ordering::SeqCst) == 0
    })
    .await;
}
