/**
 * Wires the backend's `huginndb://vpn-state` event (`commands::vpn`, ADR #149)
 * into `stores/session/vpnSessions.ts`, after seeding the store from
 * `vpn_status` so a window opened while a VPN is up shows it.
 *
 * It also tells the person what they did not ask to see: a VPN that dropped
 * and is reconnecting, one that came back, and one that ended for any reason
 * other than being stopped. The one-time-code prompt is not raised here —
 * `VpnChallengeHost` reads the store.
 *
 * Mount once at App startup (`useBridge`).
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import i18n from "@/lib/i18n";
import { notify } from "@/lib/notify";
import { api } from "@/lib/tauri";
import { vpnDisplayName, vpnNameKey } from "@/lib/vpn/names";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";
import { useVpnSessions } from "@/stores/session/vpnSessions";
import type { VpnDownReason, VpnSessionInfo } from "@/types";

const VPN_STATE_EVENT = "huginndb://vpn-state";

const reconnectGroup = (name: string) => `vpn-reconnecting:${vpnNameKey(name)}`;

/** The sentence for why a session ended, or `null` when the person ended it. */
export function vpnDownMessage(reason: VpnDownReason): string | null {
  switch (reason.kind) {
    case "stopped":
      return null;
    case "auth_failed":
      return i18n.t("vpn.down.authFailed", { message: reason.message });
    case "invalid_profile":
      return i18n.t("vpn.down.invalidProfile", { message: reason.message });
    case "unsupported":
      return i18n.t("vpn.down.unsupported", { message: reason.message });
    case "failed":
      return reason.message;
  }
}

function report(info: VpnSessionInfo, previous: VpnSessionInfo | undefined) {
  const group = reconnectGroup(info.name);
  const name = vpnDisplayName(useVpnProfiles.getState().profiles, info.name);
  if (info.state === "reconnecting") {
    if (previous?.state === "reconnecting") return;
    notify.warning(i18n.t("vpn.reconnectingTitle", { name }), {
      description: info.reason,
      group,
    });
    return;
  }
  if (info.state === "up") {
    if (previous?.state !== "reconnecting") return;
    notify.dismissGroup(group);
    notify.success(i18n.t("vpn.restoredTitle", { name }));
    return;
  }
  if (info.state === "down") {
    notify.dismissGroup(group);
    const message = vpnDownMessage(info.reason);
    // Only a session that had come up: one that never did failed a connect,
    // and that connect reports its own error with the same reason.
    const wasUp = previous?.state === "up" || previous?.state === "reconnecting";
    if (message === null || !wasUp) return;
    notify.error(i18n.t("vpn.downTitle", { name }), {
      description: message,
    });
  }
}

export async function startVpnBridge(): Promise<UnlistenFn> {
  const unlisten = await listen<VpnSessionInfo>(VPN_STATE_EVENT, (event) => {
    // The profile list gives a session its display name; a window that has
    // not opened Settings or the Network tab yet has not read it.
    void useVpnProfiles.getState().ensureLoaded().catch(() => undefined);
    const previous = useVpnSessions.getState().apply(event.payload);
    report(event.payload, previous);
  });
  try {
    useVpnSessions.getState().seed(await api.vpnStatus());
  } catch {
    // No registry in this process, or locked: nothing is running to show.
  }
  return unlisten;
}
