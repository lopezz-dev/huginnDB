/**
 * Asks for a VPN profile's username and password before a connect needs
 * them, instead of letting the connect fail with "none is saved" (ADR #149
 * leaves asking to the interface).
 *
 * Advisory, like every lock the interface shows (ADR #96): the backend still
 * refuses a profile without credentials, and its message is what the person
 * sees when this could not ask — the profile list unreadable, the prompt
 * dismissed or already open for another connect.
 */

import { vpnCredentialsMissing, vpnNameKey } from "@/lib/vpn/names";
import { useVpnCredentialsRequest } from "@/stores/dialogs/vpnCredentialsRequest";
import { vpnProfileNamed } from "@/stores/session/vpnProfiles";
import { useVpnSessions } from "@/stores/session/vpnSessions";

/** Prompts for the credentials of the VPN `name` when it signs in with a
 *  username and lacks them. Never throws. */
export async function ensureVpnCredentials(name: string): Promise<void> {
  // A session that is already up shares its agent: nothing to sign in to.
  const session = useVpnSessions.getState().sessions[vpnNameKey(name)];
  if (session?.state === "up") return;
  try {
    const profile = await vpnProfileNamed(name);
    if (!profile || !vpnCredentialsMissing(profile)) return;
    await useVpnCredentialsRequest
      .getState()
      .request({ profile, purpose: "connect" });
  } catch {
    // The connect goes ahead and the backend says what is missing.
  }
}
