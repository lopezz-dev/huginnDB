---
id: 146
type: adr
status: accepted
date: 2026-12-11
tags: [ssh]
triggered_by_external_trap: false
related: [18, 104, 110]
supersedes: []
superseded_by: null
amends: [105]
---

# ADR #146: a pool's route to its server has one owner, and a view holds its parent's route rather than its port

How a pool reaches its server was decided in nine places: each driver opened its own SSH tunnel, a database view was handed its parent's local port as a bare number, and the connection map, the terminal, the MCP connector and the endpoint budget each read the tunnel in their own way. `crate::net::route` now owns that decision. `RouteSpec` decides the route's shape from the profile, `route::open` brings it up towards a target and says where to dial, and `RouteHandle` keeps it up while anyone holds a clone. A driver no longer knows which kind of hop it dials through, so a new way of reaching a server (a VPN, issue #373) is a change to one module instead of nine.

**Decision:** every driver reaches its server through `net::route::open`, a pool keeps its `RouteHandle` in `ActivePool::route`, and a per-database view shares its parent's handle (`RouteSource::Share`) instead of dialling its port (`TunnelRoute::Through(u16)`, now gone).

**Alternatives rejected:**

- Adding the VPN next to `TunnelRoute` in each driver — the plan's first draft. It adds a branch to each of the nine places and leaves the endpoint budget keyed by the tunnel's fields, so the same address behind two VPNs would share one budget.
- Putting the VPN inside `SshTunnel` as one more kind of tunnel — it mixes two methods, and a VPN without SSH would have nowhere to live.
- Views holding a `Weak` reference to the parent's route — identical to the old behaviour, including the gap described below.

## Context

ADR #105 made views ride their parent's tunnel by passing its local port, and made the order of teardown carry the correctness: every path closes views before their parent. That held, but it was a convention guarding a sharp edge. A view kept dialling a number after the parent's tunnel had closed. Once the parent was closed, that port was free for any other process on the machine to bind, and a view that outlived its parent would have sent its database credentials there.

The trigger for doing it now is issue #373, a VPN as a way to reach a server. Built on the old shape, it would have been a second field in each driver and a second port handed to views.

## Consequences

- `RouteSpec`'s fields are private. Drivers ask `is_direct()` (MongoDB's SRV and seed-list rules, SQL Server's named-instance rule) and `identity()` (`db::endpoint::EndpointKey`, whose label it prints). A new kind of hop changes `net/route.rs` and nothing that dials through it.
- `db::pool::open_pool` is the one entry point and takes a `RouteSource`; `open_pool_routed` is gone. MongoDB refuses `RouteSource::Share`, because its views reuse the parent's client and never open a pool.
- `route::open` refuses a shared route that leads somewhere other than the target asked for, so a view cannot silently reach a different server through its parent's tunnel.
- A view now keeps its parent's tunnel up until the view closes too. Closing views first (ADR #104) stays the order every teardown path uses, but it is no longer what keeps a view's port honest.
- `ActiveConnections::route(id)` replaces `tunnel_port(id)`; the `mongosh` terminal reads its local port from it.
- `db/route_tests.rs` pins the wiring end to end against the in-process bastion (`db::ssh::fixture`): the server each driver asks the bastion for, no second login for a view, the refusals that happen before any login, and the tunnel's lifetime. Those tests were written against the code before this change and kept their assertions through it.
