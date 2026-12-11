---
id: 147
type: adr
status: accepted
date: 2026-12-11
tags: [vpn, security, build]
triggered_by_external_trap: false
related: [18, 146]
supersedes: []
superseded_by: null
amends: []
---

# ADR #147: a VPN runs in a helper process that embeds the OpenVPN 3 core and publishes local forwards, with no system adapter

HuginnDB reaches a server behind an OpenVPN VPN (issue #373) without installing a network adapter, asking for administrator rights or touching the machine's routes. A helper binary, `huginndb-vpn`, runs one session with the OpenVPN 3 core compiled for an *external* tunnel: the core hands IP packets to a userspace TCP/IP stack (smoltcp) instead of a network interface, and the agent publishes `127.0.0.1` forwards into it, the same shape as an SSH local forward (ADR #18). The app starts one agent per VPN and speaks to it over its standard input and output (crate `huginndb-vpn-protocol`). Only HuginnDB's own connections use the VPN; the rest of the machine never sees it.

**Decision:** the VPN is a child process built from `src-tauri/vpn-agent` (OpenVPN 3.11.8 as a pinned git submodule, used under MPL-2.0, with OpenSSL, asio, lz4 and xxhash from vcpkg), outside the Cargo workspace and with its own CI job; the app never links it.

**Alternatives rejected:**

- Driving the operating system's VPN client (OpenVPN Connect, the community `openvpn` with a TAP/Wintun adapter, or the user's FortiClient) — it needs an installed driver and administrator rights, routes the whole machine (or a subnet of it) through the VPN, and leaves HuginnDB depending on software it does not ship and cannot see into. It is what the issue's reporter does today by hand.
- Linking the core into the app — a crash in third-party C++ would take the app and every open connection down with it, and every app build (and every contributor) would need vcpkg and a C++ toolchain. As a process, a crash ends one VPN session; the app sees standard output close and reports it.
- The vcpkg `openvpn3` port — it is 3.10, built against mbedTLS, and pulls the AGPL-only option set. Vendoring the release as a submodule keeps the version and the licence choice ours.
- Spawning the community `openvpn` 2.x binary — it has no userspace tunnel at all; it cannot run without an adapter.
- WireGuard (boringtun) instead — the issue is about the OpenVPN servers people already have; a second protocol can be a second agent later, behind the same protocol crate.

## Context

Issue #373 asked to connect through a VPN without leaving HuginnDB. ADR #146 made the route a pool dials through one module, so a VPN is one more kind of hop rather than a change to every driver. The spike on `spike/vpn-openvpn3` proved the shape on Windows against a real OpenVPN server: the tunnel up in under a second, HTTP through it, a static one-time-code challenge, no adapter, no elevation.

## Consequences

- **Secrets travel over standard input only.** The `.ovpn` (which may embed a private key), the password and every one-time code are written to the agent's stdin, never put in an argument or an environment variable, which other processes on the machine can read. `huginndb_vpn_protocol::Secret` wipes them on drop and never prints them through `Debug`.
- **Standard output is the protocol and nothing else.** The agent duplicates fd 1 for itself at startup and points fd 1 at stderr (`output::Output::take_stdout`), so a stray print from the C++ core cannot desynchronise the app. The core's log lines go through `redact::core_log_line`, which withholds a whole line that may carry a secret rather than trimming it.
- **The process is the session.** Its stdin closing means the app is gone: the agent stops and exits, so it can never outlive the app, even when the app is killed. There is no command to reconnect or switch profile; the app starts a new agent.
- **Sign-in decisions** (`session::decide`): a refusal before the tunnel ever came up is final, because retrying would repeat a wrong password against a directory that may lock accounts; a refusal after it was up (an expired auth token) signs in again and asks for a new code; a dynamic challenge is asked of the person, at most three rounds without the tunnel coming up. A sign-in in a web browser (`OPEN_URL`/`WEB_AUTH`/`CR_TEXT`) and certificates outside the profile (external PKI, the Windows certificate store) are refused as unsupported.
- **Host names are resolved inside the VPN** through the DNS servers it pushed (a smoltcp DNS socket), never through the machine's resolver. A VPN that pushes no DNS server can still be used by IP address. IPv6 inside the tunnel is not supported.
- **A short outage is survivable.** While the core reconnects, packets are dropped like a network drops them and TCP retransmits; if the server gives back the same address, connections through the tunnel carry on. Keep-alives every 15 s and a 90 s silence limit bound a dead connection.
- **Build and CI.** The agent is in the workspace's `exclude`, has its own `Cargo.lock` and `target/`, and the `vpn-agent` job in `ci.yml` builds it on every platform it ships to, caching vcpkg's installed tree. Its build script initialises the submodule itself when it is missing, so nobody has to remember `git submodule update`. `src-tauri/vpn-agent/THIRD_PARTY.md` lists what the binary contains and what MPL-2.0 asks of us (publish any modified core file; we modify none).
- **Not yet:** the installer does not ship the agent, and the app does not start it. Storing VPN profiles, the route hop (`Hop::Vpn` in `net::route`), the agent's lifetime in the app and the interface come in later changes, each against this ADR.
