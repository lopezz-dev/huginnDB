/**
 * Whether a query or script tab holds text that exists nowhere else — the
 * rule closing a tab asks about (ADR #153).
 *
 * A tab remembers a hash of the text it was born with or last saved as
 * (`AppTab.savedHash`): a saved query, a file, a history entry, or the empty
 * seed of a new tab. It is dirty when its text differs from that — so a saved
 * query reopened and closed untouched never asks, and a new tab with something
 * typed always does. Empty text is never dirty: closing it loses nothing.
 *
 * A hash rather than the text: it is persisted with the tab in
 * `tab_state.json`, where a second copy of a body capped at 64 KB
 * (`MAX_QUERY_BYTES`) would be pure weight, and comparing is all it is for.
 */

import i18n from "i18next";

import type { AppTab } from "@/types";

/** FNV-1a, 32-bit, as hex. Collisions only cost a missing question about
 *  one edit in four billion, which is not worth a crypto dependency. */
export function hashText(text: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}

/** The text a brand-new query tab is seeded with — a tab persisted by a
 *  version without `savedHash` holding just this is not dirty. */
function isNewTabSeed(text: string): boolean {
  return text.trim() === i18n.t("query.newTabPlaceholder").trim();
}

export function isQueryTabDirty(
  tab: Pick<AppTab, "kind" | "query" | "savedHash">,
): boolean {
  if (tab.kind !== "query" && tab.kind !== "script") return false;
  const text = tab.query ?? "";
  if (text.trim() === "") return false;
  // Persisted before tabs carried a baseline: anything but the seed counts.
  if (tab.savedHash === undefined) return !isNewTabSeed(text);
  return hashText(text) !== tab.savedHash;
}
