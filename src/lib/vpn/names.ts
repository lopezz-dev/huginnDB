/**
 * How a connection names its VPN, and how the backend matches that name.
 *
 * A connection stores the VPN *profile's name* (`ConnectionProfile.vpn`), not
 * its id, so a shared origin can carry the reference without the profile
 * (ADR #149). The backend keys its sessions and finds the profile by the name
 * trimmed and lower-cased (`vpn::registry::name_key`); every comparison here
 * goes through the same rule, or the interface would show a connection's VPN
 * as missing while the backend happily connects it.
 */

import type { ConnectionProfile, VpnProfileInfo } from "@/types";

/** The backend's `name_key`: trimmed and lower-cased. */
export function vpnNameKey(name: string): string {
  return name.trim().toLowerCase();
}

/** The profile a VPN name refers to, if this machine has one. */
export function findVpnProfile(
  profiles: readonly VpnProfileInfo[],
  name: string | null | undefined,
): VpnProfileInfo | undefined {
  if (!name) return undefined;
  const key = vpnNameKey(name);
  return profiles.find((p) => vpnNameKey(p.name) === key);
}

/** The connections that go through the VPN `name`, split by whether this
 *  machine may change them: one that came from a shared origin is read-only
 *  here, and keeps whatever name its origin gives it. */
export function connectionsUsingVpn(
  connections: readonly ConnectionProfile[],
  name: string,
): { editable: ConnectionProfile[]; fromOrigin: ConnectionProfile[] } {
  const key = vpnNameKey(name);
  const using = connections.filter((c) => c.vpn && vpnNameKey(c.vpn) === key);
  return {
    editable: using.filter((c) => !c.origin_id),
    fromOrigin: using.filter((c) => !!c.origin_id),
  };
}

/** Whether a profile can connect without asking: one that signs in with a
 *  username needs both the username and a stored password. */
export function vpnCredentialsMissing(profile: VpnProfileInfo): boolean {
  return profile.needsUserPass && (!profile.username || !profile.hasPassword);
}

/** The name to show for a session: the profile's own spelling when this
 *  machine has it, since a session is keyed by whatever spelling the
 *  connection that started it used. */
export function vpnDisplayName(
  profiles: readonly VpnProfileInfo[],
  name: string,
): string {
  return findVpnProfile(profiles, name)?.name ?? name;
}
