---
id: 148
type: adr
status: accepted
date: 2026-12-14
tags: [vpn, security, persistence, keychain]
triggered_by_external_trap: true
related: [26, 118, 147]
supersedes: []
superseded_by: null
amends: []
---

# ADR #148: a VPN profile is imported whole, with the files it names inlined, and sealed on disk under a key of its own in the keychain

A real `.ovpn` is a secret as a whole: its private key and its `tls-crypt` key are usually inline, and when they are not, the profile names files next to it that hold them. HuginnDB keeps imported profiles in `vpn_profiles.json` (`crate::vpn::store`), each one sealed with AES-256-GCM (`crate::crypto`, the cipher the app lock's vault already used, now shared) under a random 32-byte key that only the keychain holds, at account `vpn::{id}::key`. The password, when the profile signs in with one, is at `vpn::{id}::password`. Both go through `keychain::{get,set,delete}_password`, so with the app lock on they live in the vault (ADR #118) and are refused while it is locked.

**Decision:** import reads the `.ovpn` in the backend (the frontend passes a path and never sees the text) and folds every file it names into the profile — `ca`, `cert`, `key`, `extra-certs`, `tls-auth`, `tls-crypt`, `tls-crypt-v2`, `crl-verify` — so the profile is self-contained. An `auth-user-pass` file becomes the stored username and password, and the profile keeps a bare `auth-user-pass`. What HuginnDB cannot run is refused at import, with the reason: certificates in the Windows store or on a smart card (`cryptoapicert`, `pkcs11-*`), PKCS#12 bundles, external keys, `askpass` and encrypted private keys. The file holds in clear only what the interface shows: the name, the first remote, whether the profile asks for a username, its static challenge and the username.

**Alternatives rejected:**

- **The whole profile in the keychain.** The Windows Credential Manager holds about 1,280 characters per secret through `keyring`; a real profile is 5–10 KB (gotcha-shaped, and the reason this ADR is `triggered_by_external_trap`). Splitting it over several entries would make one profile several accounts that can drift apart.
- **The profile in clear on disk, next to `profiles.json`.** It carries a private key. Every other secret the app holds is in the keychain or the vault; a VPN key would be the one exception, and it would travel in every backup of the config folder.
- **Keep a path to the `.ovpn` and read it at connect.** A profile that breaks when its folder is moved or synced away is a support case with no visible cause, the files it names may be readable by any process, and the app would have to re-validate it on every connect. Reading once and refusing what will not run gives the error while the person still has the file in front of them.
- **One key for every profile (or the vault's key).** A key per profile makes deleting one profile irreversible for that profile alone: an old copy of the file cannot be opened once its key is gone, while the others keep working. Without the app lock there is no vault key to reuse anyway.

## Context

Issue #373; ADR #147 runs a session in the `huginndb-vpn` agent and left storage to a later change. The store is the first consumer of `vpn::store::VpnStore::unseal`'s output; the agent launcher (the route hop `Hop::Vpn`) is the next, and hands the text and credentials to the agent over its standard input.

## Consequences

- The **name** is what a connection will refer to, and the only thing a shared origin carries about a VPN: each machine imports its own profile and credentials under that name. Names are unique on the machine, compared without case, trimmed, at most 64 characters.
- The cipher binds a profile's ciphertext to its id (aad `huginndb-vpn/v1/{id}`), so a sealed blob copied onto another record does not open.
- Write order is key, password, then file, removing the secrets if the file write fails; delete removes the record first and the secrets after, best effort, since an orphan in the keychain opens nothing.
- A file that cannot be parsed, or one written by a newer format, is a hard error rather than an empty list — the `profiles.json` rule: an empty list would make every connection through a VPN fail with "not found" and the next save would make it true.
- The keychain service is shared with the canary build (ADR #26), but the file is not; accounts are keyed by uuid, so the two never collide, and a canary does not see the installed app's profiles.
- The commands (`commands::vpn`) touch no database: `guard::HUMAN_POLICY` classifies them `none`, and they are not open while the app is locked.
