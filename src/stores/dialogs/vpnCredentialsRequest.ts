/**
 * Pending state for the VPN credentials prompt (`VpnCredentialsHost`): the
 * username and password a VPN profile signs in with. Two callers share it —
 * a connect through a profile that has none stored (ADR #149 leaves asking
 * for them to the interface) and Settings → VPN's "Credentials" action — so
 * neither builds its own dialog. Same shape as `passwordRequest.ts`: a store
 * the caller awaits, a host rendered once per window, one prompt at a time,
 * and a promise that is always answered (`null` when dismissed or busy).
 *
 * The host stores what is typed (`useVpnProfiles.setCredentials`) before it
 * resolves, so a failure to save is shown in the prompt rather than after it
 * closed; what the caller gets back is the profile as the backend now has it.
 */

import { create } from "zustand";
import type { VpnProfileInfo } from "@/types";

export interface VpnCredentialsAsk {
  profile: VpnProfileInfo;
  /** `connect`: a connect is waiting, so a password is required. `edit`: from
   *  Settings, where an empty password keeps the stored one. */
  purpose: "connect" | "edit";
}

interface PendingAsk extends VpnCredentialsAsk {
  resolve: (saved: VpnProfileInfo | null) => void;
}

interface VpnCredentialsRequestState {
  current: PendingAsk | null;
  request: (ask: VpnCredentialsAsk) => Promise<VpnProfileInfo | null>;
  resolve: (saved: VpnProfileInfo | null) => void;
}

export const useVpnCredentialsRequest = create<VpnCredentialsRequestState>(
  (set, get) => ({
    current: null,
    request: (ask) =>
      new Promise((resolve) => {
        if (get().current) {
          resolve(null);
          return;
        }
        set({ current: { ...ask, resolve } });
      }),
    resolve: (saved) => {
      get().current?.resolve(saved);
      set({ current: null });
    },
  }),
);
