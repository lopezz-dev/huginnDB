---
id: 149
type: adr
status: accepted
date: 2026-12-14
tags: [vpn, connections, mcp]
triggered_by_external_trap: false
related: [18, 146, 147, 148]
supersedes: []
superseded_by: null
amends: []
---

# ADR #149: one VPN agent per profile, shared by every connection through it, kept up for a grace period, and only in the app

A connection names the VPN profile it goes through (`ConnectionProfile::vpn`, a name, ADR #148). The route (`net::route`, ADR #146) treats that as one more kind of hop: not direct, identified as `via VPN <name>`, and opened by asking the app's `vpn::registry::VpnRegistry` for a local port towards the connection's `host:port`. The registry keeps **one** `huginndb-vpn` agent (ADR #147) per VPN, started by the first connection that needs it and shared by every later one; each connection holds a `VpnForward` inside its `RouteHandle`, and dropping it closes that port. When the last forward of a VPN is dropped the session stays up for a **grace period of two minutes**, then the agent is stopped.

**Decision:** the registry lives in `AppState::vpn`, a slot only the desktop app fills at startup. `RouteSource::Open` carries it as `Option<Arc<VpnRegistry>>`; the MCP connector running on its own passes `None`, and a route through a VPN is refused there with a message that says to open the app. With the app open and the connector bridge on, the call already runs in the app (`bridge::exec`), so it uses the app's session.

**Alternatives rejected:**

- **One agent per connection** — every connection, and every database view, would be its own OpenVPN session: a one-time code typed once per tab, as many sessions as the server allows per user (often one), and a sign-in per view.
- **Stop the agent as soon as nothing uses it** — closing a connection and opening it again, or the idle reaper closing a view a moment before the person expands another database, would ask for a new code each time. Two minutes covers those, and is short enough that a VPN nobody uses does not stay up for the rest of the day.
- **Let the MCP connector start its own agent** — it has no one to ask for a one-time code, and two agents for the same profile from the same machine fight over a server that allows one session per user. Doing it right (the connector asking in the chat, one agent per machine shared by both processes) is its own design.
- **A VPN and an SSH tunnel in one route** — the bastion would be dialled through the VPN's local port, and the SSH hop checks the bastion's host key by its own name. Refused for now by `RouteSpec::check`, at save and at connect, instead of half-supported.

## Consequences

- The person is asked for a one-time code once per session, not per connection: the agent's `NeedsResponse` reaches every window as `huginndb://vpn-state`, and the answer comes back through `answer_vpn_challenge`. `stop_vpn` is also how a person declines; the connection waiting on it fails with "was stopped".
- A user is counted from the moment a connection asks for the VPN, before the tunnel is up, so the grace timer of an earlier user cannot stop a session another connection is waiting for. Each time the count reaches zero an epoch is bumped, so a timer started before the session was used again does nothing.
- A session that goes down (refused sign-in, network, agent exit) is forgotten at once; the connections through it fail, the keepalive raises the lost-connection prompt, and reconnecting starts a new session.
- A profile that signs in with a username and has no stored password fails at connect with a message saying so; asking for it in place is the interface's job.
- Features that need a direct route (SRV lookup, seed lists, the SQL Server Browser) do not work through a VPN, as through SSH.
- The agent is found next to the app's executable, where the installer puts it, or at `HUGINNDB_VPN_PATH` in a development build. Shipping it is a separate change.
