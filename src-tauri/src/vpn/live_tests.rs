//! A real pool through a real VPN: the `huginndb-vpn` agent, an OpenVPN
//! server, and a Postgres reachable only inside the tunnel.
//!
//! `#[ignore]`d because it needs all three. Build the agent
//! (`src-tauri/vpn-agent`, see CONTRIBUTING), start a throwaway server and a
//! database bound to an address inside the tunnel, then run
//!
//! ```text
//! HUGINNDB_VPN_PATH=…/huginndb-vpn(.exe)
//! HUGINNDB_TEST_VPN_OVPN=…/client.ovpn          # the profile, as exported
//! HUGINNDB_TEST_VPN_USER=… HUGINNDB_TEST_VPN_PASS=…   # if it signs in
//! HUGINNDB_TEST_VPN_CODE=…                      # if it asks for a code
//! HUGINNDB_TEST_VPN_PG=10.8.0.1:5499            # Postgres inside the VPN
//! HUGINNDB_TEST_VPN_PG_USER=… HUGINNDB_TEST_VPN_PG_PASS=…
//! cargo test vpn_live -- --ignored --nocapture
//! ```
//!
//! The registry's own tests use a fake agent; this one is what shows the
//! route, the agent and a driver agree on the wire.

use super::ovpn;
use super::registry::{Notifier, Profiles, VpnRegistry, VpnSessionInfo};
use crate::db::pool::{open_pool, PoolLimits};
use crate::error::AppResult;
use crate::net::route::RouteSource;
use crate::state::{ConnectionProfile, Driver};
use huginndb_vpn_protocol::{Level, Secret, Start, UserPass, VpnState, PROTOCOL_VERSION};
use std::sync::{Arc, OnceLock, Weak};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The profile from a file, read the way an import reads it.
struct FileProfile(Start);

impl Profiles for FileProfile {
    fn start(&self, _: &str) -> AppResult<Start> {
        Ok(self.0.clone())
    }
}

/// Answers the code the server asks for, as a person would.
struct Answers {
    code: Option<String>,
    registry: OnceLock<Weak<VpnRegistry>>,
}

impl Notifier for Answers {
    fn state(&self, info: &VpnSessionInfo) {
        eprintln!("[vpn_live] {}: {:?}", info.name, info.state);
        if let VpnState::NeedsResponse { challenge_id, .. } = info.state {
            let code = self
                .code
                .clone()
                .expect("the server asked for HUGINNDB_TEST_VPN_CODE");
            let registry = self.registry.get().and_then(Weak::upgrade).unwrap();
            registry.answer(&info.name, challenge_id, code).unwrap();
        }
    }
    fn log(&self, name: &str, level: Level, text: &str) {
        eprintln!("[vpn_live] {name} {level:?}: {text}");
    }
}

#[tokio::test]
#[ignore = "needs the agent, an OpenVPN server and Postgres inside it (see module doc)"]
async fn vpn_live_a_postgres_pool_dials_through_the_vpn() {
    let (Some(path), Some(target)) = (env("HUGINNDB_TEST_VPN_OVPN"), env("HUGINNDB_TEST_VPN_PG"))
    else {
        eprintln!("[vpn_live] HUGINNDB_TEST_VPN_OVPN / HUGINNDB_TEST_VPN_PG not set; skipped");
        return;
    };
    let text = std::fs::read_to_string(&path).unwrap();
    let dir = std::path::Path::new(&path).parent();
    let imported = ovpn::import(&text, dir, &|p| std::fs::read(p)).unwrap();
    let user_pass = match (env("HUGINNDB_TEST_VPN_USER"), env("HUGINNDB_TEST_VPN_PASS")) {
        (Some(username), Some(password)) => Some(UserPass {
            username,
            password: Secret::new(password),
        }),
        _ => None,
    };
    let start = Start {
        version: PROTOCOL_VERSION,
        ovpn: Secret::new(imported.text.as_str()),
        user_pass,
    };

    let answers = Arc::new(Answers {
        code: env("HUGINNDB_TEST_VPN_CODE"),
        registry: OnceLock::new(),
    });
    let registry = VpnRegistry::new(
        Box::new(super::agent::ProcessLauncher),
        Box::new(FileProfile(start)),
        answers.clone(),
        tokio::runtime::Handle::current(),
    );
    answers.registry.set(Arc::downgrade(&registry)).unwrap();

    let (host, port) = target.rsplit_once(':').unwrap();
    let profile = ConnectionProfile {
        driver: Driver::Postgres,
        host: host.into(),
        port: port.parse().unwrap(),
        database: "postgres".into(),
        username: env("HUGINNDB_TEST_VPN_PG_USER").unwrap_or_else(|| "postgres".into()),
        vpn: Some("Live".into()),
        ..crate::testkit::profile("vpn-live")
    };
    let password = env("HUGINNDB_TEST_VPN_PG_PASS").unwrap_or_default();
    let route = || RouteSource::Open {
        ssh_secret: None,
        known_hosts: Default::default(),
        vpn: Some(registry.clone()),
    };

    let (pool, held) = open_pool(&profile, &password, route(), PoolLimits::probe())
        .await
        .expect("a pool through the VPN");
    crate::db::exec::ping(&pool)
        .await
        .expect("a query through the VPN");
    let first_port = held.as_ref().unwrap().local_port();

    // A second connection rides the same session: no second agent, no
    // second code.
    let (second, held_second) = open_pool(&profile, &password, route(), PoolLimits::probe())
        .await
        .unwrap();
    crate::db::exec::ping(&second).await.unwrap();
    assert_ne!(held_second.as_ref().unwrap().local_port(), first_port);
    assert_eq!(registry.status().len(), 1);

    // Closing both leaves the session up for the grace period.
    crate::db::pool::close_pool(
        &pool,
        crate::db::pool::PoolOwnership::Owned,
        crate::db::pool::CLOSE_TIMEOUT,
    )
    .await;
    crate::db::pool::close_pool(
        &second,
        crate::db::pool::PoolOwnership::Owned,
        crate::db::pool::CLOSE_TIMEOUT,
    )
    .await;
    drop((held, held_second));
    assert!(matches!(registry.status()[0].state, VpnState::Up { .. }));

    registry.stop("Live").unwrap();
    for _ in 0..50 {
        if registry.status().is_empty() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the session did not stop: {:?}", registry.status());
}
