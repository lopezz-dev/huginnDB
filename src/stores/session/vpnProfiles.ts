/**
 * The VPN profiles this machine has imported (issue #373, ADR #148), and the
 * operations on them that every surface shares: Settings → VPN, the
 * connection dialog's Network tab and the credentials prompt all read and
 * change profiles through here, so the rule that a rename carries the
 * connections using the profile along lives in one place.
 *
 * What a profile holds — its text, keys and password — stays in the backend;
 * this store only ever sees `VpnProfileInfo`.
 */

import { create } from "zustand";
import { api } from "@/lib/tauri";
import { connectionsUsingVpn, findVpnProfile } from "@/lib/vpn/names";
import { useConnections } from "@/stores/session/connections";
import type { VpnProfileInfo } from "@/types";

interface VpnProfilesState {
  profiles: VpnProfileInfo[];
  /** Whether `profiles` has been read at least once. */
  loaded: boolean;
  refresh: () => Promise<VpnProfileInfo[]>;
  /** `profiles`, read from the backend the first time it is needed. */
  ensureLoaded: () => Promise<VpnProfileInfo[]>;
  import: (path: string, name: string) => Promise<VpnProfileInfo>;
  /** Renames the profile and points every connection this machine may edit at
   *  the new name; returns how many were updated. Connections from a shared
   *  origin keep the old name — the caller warns about them first. */
  rename: (id: string, name: string) => Promise<number>;
  remove: (id: string) => Promise<void>;
  setCredentials: (
    id: string,
    username: string,
    password?: string,
  ) => Promise<VpnProfileInfo>;
  forgetPassword: (id: string) => Promise<VpnProfileInfo>;
}

function replace(list: VpnProfileInfo[], next: VpnProfileInfo): VpnProfileInfo[] {
  return list.map((p) => (p.id === next.id ? next : p));
}

export const useVpnProfiles = create<VpnProfilesState>((set, get) => ({
  profiles: [],
  loaded: false,
  refresh: async () => {
    const profiles = await api.listVpnProfiles();
    set({ profiles, loaded: true });
    return profiles;
  },
  ensureLoaded: async () =>
    get().loaded ? get().profiles : get().refresh(),
  import: async (path, name) => {
    const imported = await api.importVpnProfile(path, name);
    await get().refresh();
    return imported;
  },
  rename: async (id, name) => {
    const before = get().profiles.find((p) => p.id === id);
    const renamed = await api.renameVpnProfile(id, name);
    set((s) => ({ profiles: replace(s.profiles, renamed) }));
    if (!before) return 0;
    const connections = useConnections.getState();
    const { editable } = connectionsUsingVpn(connections.profiles, before.name);
    // One save per connection, each with its own refresh: a rename is rare
    // and a handful of connections at most use one VPN, so a batch command is
    // not worth its surface. A failure stops here and reports; the profile is
    // already renamed, and the connections not yet updated show the name as
    // missing, which the Network tab lets the person fix.
    for (const connection of editable) {
      await connections.save({ ...connection, vpn: renamed.name });
    }
    return editable.length;
  },
  remove: async (id) => {
    await api.deleteVpnProfile(id);
    set((s) => ({ profiles: s.profiles.filter((p) => p.id !== id) }));
  },
  setCredentials: async (id, username, password) => {
    const next = await api.setVpnCredentials(id, username, password);
    set((s) => ({ profiles: replace(s.profiles, next) }));
    return next;
  },
  forgetPassword: async (id) => {
    const next = await api.forgetVpnPassword(id);
    set((s) => ({ profiles: replace(s.profiles, next) }));
    return next;
  },
}));

/** The profile a connection's `vpn` names, as the backend has it now: read
 *  afresh rather than from the cached list, because another window may have
 *  set or forgotten its credentials since. */
export async function vpnProfileNamed(
  name: string,
): Promise<VpnProfileInfo | undefined> {
  return findVpnProfile(await useVpnProfiles.getState().refresh(), name);
}
