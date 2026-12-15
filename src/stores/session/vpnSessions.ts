/**
 * The VPN sessions running in this app (ADR #149), as the backend reports
 * them: seeded from `vpn_status` when a window starts and kept current by the
 * `huginndb://vpn-state` event (`lib/bridges/vpn-bridge.ts`). The backend
 * owns sessions — one agent per profile, shared by every connection through
 * it — so nothing here starts or stops one; it only mirrors what the
 * backend said, keyed the way the backend keys them (`vpnNameKey`).
 *
 * A session that went down is dropped: the status bar shows live sessions,
 * and the reason a session ended reaches the person as a notification.
 */

import { create } from "zustand";
import { vpnNameKey } from "@/lib/vpn/names";
import type { VpnSessionInfo } from "@/types";

interface VpnSessionsState {
  /** `vpnNameKey(name)` -> the session's latest state. */
  sessions: Record<string, VpnSessionInfo>;
  /** Add what `vpn_status` returned for sessions no event has reported yet:
   *  the bridge listens first and asks second, so an event that arrived in
   *  between is newer than the answer. */
  seed: (list: readonly VpnSessionInfo[]) => void;
  /** Record one state change. Returns the state it replaced, if any, so the
   *  bridge can tell a transition from a repeat. */
  apply: (info: VpnSessionInfo) => VpnSessionInfo | undefined;
}

export const useVpnSessions = create<VpnSessionsState>((set, get) => ({
  sessions: {},
  seed: (list) =>
    set((s) => {
      const sessions = { ...s.sessions };
      for (const info of list) {
        const key = vpnNameKey(info.name);
        if (info.state !== "down" && !(key in sessions)) sessions[key] = info;
      }
      return { sessions };
    }),
  apply: (info) => {
    const key = vpnNameKey(info.name);
    const previous = get().sessions[key];
    set((s) => {
      const sessions = { ...s.sessions };
      if (info.state === "down") delete sessions[key];
      else sessions[key] = info;
      return { sessions };
    });
    return previous;
  },
}));

/** The first session waiting on an answer from the person, if any. */
export function pendingVpnChallenge(
  sessions: Record<string, VpnSessionInfo>,
): Extract<VpnSessionInfo, { state: "needs_response" }> | undefined {
  for (const session of Object.values(sessions)) {
    if (session.state === "needs_response") return session;
  }
  return undefined;
}
