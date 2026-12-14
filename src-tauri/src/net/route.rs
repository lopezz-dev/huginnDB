//! The route a pool takes to its server, with one owner.
//!
//! Until this module the route was decided in nine places. Each driver
//! (`db::pool`, `db::mongo`, `db::mssql`) read `profile.ssh_tunnel` and opened
//! the tunnel itself; a per-database view was handed its parent's local port
//! as a bare number (`TunnelRoute::Through(u16)`) and relied on every teardown
//! path closing it before the parent; `ActivePool._ssh` held the tunnel and
//! `tunnel_port()` lent its port to views, the `mongosh` terminal and the MCP
//! connector; and the endpoint budget built its own key from the tunnel's
//! fields. Every new way of reaching a server would have had to be added to
//! all of them.
//!
//! Now:
//!
//! * [`RouteSpec`] decides the route's shape from the profile. It is the only
//!   reader of the profile's routing fields.
//! * [`open`] brings the route up towards a target and says where to dial.
//! * [`RouteHandle`] keeps it up for as long as anyone holds it. A view holds
//!   a clone of its parent's, so the port it dials can never outlive the
//!   tunnel behind it.
//!
//! A driver computes its target (`host:port`, or the host in a MongoDB URI),
//! applies the rules that only hold for a direct connection through
//! [`RouteSpec::is_direct`], and dials whatever [`open`] returns. It never
//! learns which kind of hop the route went through.

use crate::db::ssh::{self, SshTunnelHandle};
use crate::error::{AppError, AppResult};
use crate::ssh_known_hosts::SharedKnownHosts;
use crate::state::{ConnectionProfile, Driver, SshTunnel};
use crate::vpn::registry::{VpnForward, VpnRegistry};
use std::fmt;
use std::sync::Arc;

/// The shape of the route from this machine to a profile's server.
///
/// The fields are private on purpose: the drivers only ask whether the route
/// is direct and open it, so a new kind of hop changes this file and nothing
/// that dials through it.
#[derive(Debug, Clone)]
pub struct RouteSpec {
    ssh: Option<SshTunnel>,
    /// The name of the VPN profile the route goes through (ADR #149).
    vpn: Option<String>,
}

impl RouteSpec {
    /// The route `profile` connects through. A SQLite file is always reached
    /// directly, whatever the profile carries.
    pub fn for_profile(profile: &ConnectionProfile) -> Self {
        if matches!(profile.driver, Driver::Sqlite) {
            return Self {
                ssh: None,
                vpn: None,
            };
        }
        Self {
            ssh: profile.ssh_tunnel.clone(),
            vpn: profile
                .vpn
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string),
        }
    }

    /// Refuses a route this version cannot take: a VPN *and* an SSH tunnel.
    /// The bastion would be reached through the VPN's local port, and the SSH
    /// hop checks its host key by the bastion's own name, which that would
    /// have to change. Saving a profile asks this too, so the refusal comes
    /// when the person sets it up rather than at every connect.
    pub fn check(&self) -> AppResult<()> {
        if let (Some(_), Some(name)) = (&self.ssh, &self.vpn) {
            return Err(AppError::InvalidInput(format!(
                "a connection cannot go through both the VPN \"{name}\" and an SSH tunnel yet; \
                 choose one"
            )));
        }
        Ok(())
    }

    /// Whether the driver dials its server itself. A driver feature that needs
    /// more than one TCP port to one host — an SRV lookup, a seed list, the
    /// SQL Server Browser — only works on a direct route.
    pub fn is_direct(&self) -> bool {
        self.ssh.is_none() && self.vpn.is_none()
    }

    /// What tells two routes to the same `host:port` apart: the same address
    /// behind two different bastions, or inside two different VPNs, is two
    /// different servers.
    pub fn identity(&self) -> RouteIdentity {
        let vpn = self.vpn.iter().map(|name| HopIdentity::Vpn {
            name: crate::vpn::store::name_key(name),
        });
        let ssh = self.ssh.iter().map(|t| HopIdentity::Ssh {
            host: crate::db::endpoint::normalise_host(&t.host),
            port: t.port,
        });
        RouteIdentity {
            hops: vpn.chain(ssh).collect(),
        }
    }
}

/// A route's [`RouteSpec::identity`]: comparable, hashable and printable.
/// Empty for a direct connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct RouteIdentity {
    hops: Vec<HopIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum HopIdentity {
    Ssh { host: String, port: u16 },
    Vpn { name: String },
}

impl fmt::Display for RouteIdentity {
    /// The part of an endpoint's label after `host:port`: nothing for a direct
    /// connection, ` via bastion:22` for a tunnelled one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for hop in &self.hops {
            match hop {
                HopIdentity::Ssh { host, port } => write!(f, " via {host}:{port}")?,
                HopIdentity::Vpn { name } => write!(f, " via VPN {name}")?,
            }
        }
        Ok(())
    }
}

/// Where the route comes from.
pub enum RouteSource {
    /// Bring the route up from scratch, authenticating every hop.
    Open {
        /// Password or key passphrase for the SSH hop, if the profile has one.
        ssh_secret: Option<String>,
        known_hosts: SharedKnownHosts,
        /// The app's VPN sessions. `None` in a process that cannot bring a
        /// VPN up — the MCP connector on its own — which refuses a route
        /// through one instead of starting an agent nobody can answer.
        vpn: Option<Arc<VpnRegistry>>,
    },
    /// Ride a route another pool already holds — a per-database view on its
    /// parent's. No hop is opened and nobody logs in again.
    Share(RouteHandle),
}

/// What [`open`] hands back: where the driver dials, and what keeps that
/// address reachable.
pub struct OpenedRoute {
    pub host: String,
    pub port: u16,
    /// `None` for a direct connection: there is nothing to keep up.
    pub handle: Option<RouteHandle>,
}

/// Keeps a route up. Cloning it shares the route, and the route closes when
/// the last clone is dropped.
#[derive(Clone)]
pub struct RouteHandle(Arc<Held>);

struct Held {
    /// The local port the route forwards to `target`.
    local_port: u16,
    /// Where the route leads, so a pool sharing it can be refused if it wants
    /// somewhere else.
    target: (String, u16),
    _hop: HeldHop,
}

/// What keeps the local port open.
enum HeldHop {
    Ssh { _tunnel: SshTunnelHandle },
    Vpn { _forward: VpnForward },
}

impl RouteHandle {
    /// The local port a driver dials to go through this route. When a profile
    /// pinned a local port that was taken, this is the one bound instead.
    pub fn local_port(&self) -> u16 {
        self.0.local_port
    }
}

impl fmt::Debug for RouteHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RouteHandle")
            .field("local_port", &self.0.local_port)
            .field("target", &self.0.target)
            .finish()
    }
}

/// Bring `spec` up towards `host:port` and say where to dial.
///
/// A direct route opens nothing and returns the target itself. A shared route
/// opens nothing either, and is refused if it leads somewhere other than
/// `host:port`: a view dialing its parent's tunnel to reach a different server
/// would reach the wrong one without noticing.
pub async fn open(
    spec: &RouteSpec,
    source: RouteSource,
    host: &str,
    port: u16,
) -> AppResult<OpenedRoute> {
    if spec.is_direct() {
        return Ok(OpenedRoute {
            host: host.to_string(),
            port,
            handle: None,
        });
    }
    spec.check()?;
    let handle = match source {
        RouteSource::Share(handle) => {
            let (to_host, to_port) = &handle.0.target;
            if to_host != host || *to_port != port {
                return Err(AppError::InvalidInput(format!(
                    "a pool for {host}:{port} cannot share a route to {to_host}:{to_port}"
                )));
            }
            handle
        }
        RouteSource::Open {
            ssh_secret,
            known_hosts,
            vpn,
        } => {
            let (local_port, hop) = match (&spec.ssh, &spec.vpn) {
                (Some(tunnel), _) => {
                    let ssh = ssh::open_tunnel(tunnel, ssh_secret, host, port, known_hosts).await?;
                    (ssh.local_port, HeldHop::Ssh { _tunnel: ssh })
                }
                (None, Some(name)) => {
                    let registry = vpn.ok_or_else(|| {
                        AppError::Vpn(format!(
                            "this connection goes through the VPN \"{name}\", which only the \
                             HuginnDB app can bring up; open the app, with the connector \
                             bridge on, and try again"
                        ))
                    })?;
                    let forward = registry.forward(name, host, port).await?;
                    (forward.local_port(), HeldHop::Vpn { _forward: forward })
                }
                (None, None) => unreachable!("a direct route returned above"),
            };
            RouteHandle(Arc::new(Held {
                local_port,
                target: (host.to_string(), port),
                _hop: hop,
            }))
        }
    };
    Ok(OpenedRoute {
        host: "127.0.0.1".to_string(),
        port: handle.local_port(),
        handle: Some(handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{HostKeyPolicy, SshAuth};
    use crate::testkit;

    fn tunnel(host: &str, port: u16) -> SshTunnel {
        SshTunnel {
            host: host.into(),
            port,
            username: "u".into(),
            auth: SshAuth::Password,
            local_port: 0,
            host_key_policy: HostKeyPolicy::AcceptAny,
        }
    }

    #[test]
    fn a_sqlite_file_is_always_reached_directly() {
        let profile = ConnectionProfile {
            driver: Driver::Sqlite,
            ssh_tunnel: Some(tunnel("bastion", 22)),
            ..testkit::profile("p")
        };
        assert!(RouteSpec::for_profile(&profile).is_direct());
    }

    #[test]
    fn the_identity_names_the_bastion_as_the_endpoint_label_always_has() {
        let direct = RouteSpec::for_profile(&testkit::profile("p"));
        assert_eq!(direct.identity().to_string(), "");

        let tunnelled = RouteSpec::for_profile(&ConnectionProfile {
            ssh_tunnel: Some(tunnel(" Bastion.Example ", 2222)),
            ..testkit::profile("p")
        });
        assert_eq!(
            tunnelled.identity().to_string(),
            " via bastion.example:2222"
        );
        assert_ne!(direct.identity(), tunnelled.identity());
    }

    #[tokio::test]
    async fn a_direct_route_dials_the_target_and_holds_nothing() {
        let spec = RouteSpec::for_profile(&testkit::profile("p"));
        let opened = open(
            &spec,
            RouteSource::Open {
                ssh_secret: None,
                known_hosts: Default::default(),
                vpn: None,
            },
            "db.internal",
            5432,
        )
        .await
        .unwrap();
        assert_eq!((opened.host.as_str(), opened.port), ("db.internal", 5432));
        assert!(opened.handle.is_none());
    }

    fn through_vpn(name: &str) -> ConnectionProfile {
        ConnectionProfile {
            vpn: Some(name.into()),
            ..testkit::profile("p")
        }
    }

    #[test]
    fn a_vpn_route_is_not_direct_and_names_the_vpn() {
        let spec = RouteSpec::for_profile(&through_vpn(" Office "));
        assert!(!spec.is_direct());
        assert_eq!(spec.identity().to_string(), " via VPN office");
        // The same server inside two VPNs is two servers.
        assert_ne!(
            spec.identity(),
            RouteSpec::for_profile(&through_vpn("Lab")).identity()
        );
        // A blank name is no VPN at all.
        assert!(RouteSpec::for_profile(&through_vpn("  ")).is_direct());
    }

    #[test]
    fn a_vpn_and_an_ssh_tunnel_together_are_refused() {
        let both = RouteSpec::for_profile(&ConnectionProfile {
            ssh_tunnel: Some(tunnel("bastion", 22)),
            ..through_vpn("Office")
        });
        let err = both.check().unwrap_err().to_string();
        assert!(
            err.contains("both the VPN \"Office\" and an SSH tunnel"),
            "{err}"
        );
        assert!(RouteSpec::for_profile(&through_vpn("Office"))
            .check()
            .is_ok());
    }

    #[tokio::test]
    async fn a_process_without_vpn_sessions_refuses_a_vpn_route() {
        let spec = RouteSpec::for_profile(&through_vpn("Office"));
        let err = open(
            &spec,
            RouteSource::Open {
                ssh_secret: None,
                known_hosts: Default::default(),
                vpn: None,
            },
            "10.0.0.5",
            5432,
        )
        .await
        .err()
        .unwrap()
        .to_string();
        assert!(err.contains("only the HuginnDB app can bring up"), "{err}");
    }
}
