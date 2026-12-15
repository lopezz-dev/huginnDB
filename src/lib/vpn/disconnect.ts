/**
 * Disconnecting a VPN from the interface: close the connections that go
 * through it first, then stop it. Stopping it alone would leave those pools
 * pointing at a forward that no longer exists, and the person would find out
 * from a failed query or, minutes later, the keepalive's "connection lost".
 */

import { disconnectAndClean } from "@/lib/connection/connectFlow";
import { api } from "@/lib/tauri";
import { vpnNameKey } from "@/lib/vpn/names";
import { useConnections } from "@/stores/session/connections";

export async function disconnectVpn(name: string): Promise<void> {
  const key = vpnNameKey(name);
  const { profiles, active } = useConnections.getState();
  const through = profiles.filter(
    (p) => active.has(p.id) && p.vpn && vpnNameKey(p.vpn) === key,
  );
  for (const profile of through) await disconnectAndClean(profile.id);
  // The last pool closing starts the grace period; this ends it now, which is
  // what "Disconnect" asks for.
  await api.stopVpn(name);
}
