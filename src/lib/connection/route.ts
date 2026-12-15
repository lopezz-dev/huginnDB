/**
 * The route a connection takes to its server, as the connection dialog's
 * Network tab chooses it: directly, through an SSH tunnel or through a VPN.
 * v1 cannot combine a tunnel and a VPN (`net::route` refuses both at save),
 * so it is one choice, not two switches.
 *
 * Nothing is stored under this name: a profile keeps `ssh_tunnel` and `vpn`
 * as it always did, and the choice is read back from them, which is how a
 * connection saved before the Network tab existed opens with "SSH tunnel"
 * chosen and every field it had.
 */

import type { ConnectionProfile } from "@/types";

export type ConnectionRoute = "direct" | "ssh" | "vpn";

/** The route a stored profile takes. A tunnel wins over a VPN name only for
 *  a profile no released version could have saved (the backend refuses
 *  both), and it is the route such a profile would have taken before VPNs. */
export function initialRoute(
  profile: Pick<ConnectionProfile, "ssh_tunnel" | "vpn">,
): ConnectionRoute {
  if (profile.ssh_tunnel) return "ssh";
  if (profile.vpn && profile.vpn.trim()) return "vpn";
  return "direct";
}
