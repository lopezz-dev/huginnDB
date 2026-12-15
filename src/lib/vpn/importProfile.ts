/**
 * Importing an OpenVPN profile, the way Settings → VPN and the connection
 * dialog's Network tab both do it: pick the file, name the profile after it,
 * import. The name is the file's own (`office.ovpn` → `office`), made unique
 * against the profiles this machine has, since connections refer to a VPN
 * by name (ADR #149); it can be renamed afterwards.
 */

import { pickOvpnFile } from "@/lib/dialogs";
import { vpnNameKey } from "@/lib/vpn/names";
import { useVpnProfiles } from "@/stores/session/vpnProfiles";
import type { VpnProfileInfo } from "@/types";

/** `office.ovpn` → `office`; a path with no usable stem → `VPN`. */
export function profileNameFromPath(path: string): string {
  const file = path.split(/[\\/]/).pop() ?? "";
  const stem = file.replace(/\.(ovpn|conf)$/i, "").trim();
  return stem || "VPN";
}

/** `name`, or `name (2)`, `name (3)`… — the first not taken. */
export function uniqueProfileName(name: string, taken: readonly string[]): string {
  const keys = new Set(taken.map(vpnNameKey));
  if (!keys.has(vpnNameKey(name))) return name;
  for (let n = 2; ; n++) {
    const candidate = `${name} (${n})`;
    if (!keys.has(vpnNameKey(candidate))) return candidate;
  }
}

/** Asks for a file and imports it. `null` when the person cancels the
 *  picker; a refused profile throws with the backend's reason. */
export async function importVpnProfileFromPicker(
  title: string,
): Promise<VpnProfileInfo | null> {
  const path = await pickOvpnFile(title);
  if (!path) return null;
  const store = useVpnProfiles.getState();
  const existing = await store.ensureLoaded();
  const name = uniqueProfileName(
    profileNameFromPath(path),
    existing.map((p) => p.name),
  );
  return store.import(path, name);
}
