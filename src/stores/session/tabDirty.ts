/**
 * Which open tabs hold an unsaved draft that only a component knows about — a
 * structure edit not yet applied, a view's SQL, a pipeline that is not a saved
 * view yet, a side-editor value, a half-filled insert row. Read by
 * `lib/tabs/closeTabs.ts` before a user-driven close (ADR #153).
 *
 * **Keyed by tab and by source.** One tab can have several reporters: a table
 * tab's insert row and the shared side-editor panel both speak for the same
 * tab id, and a single boolean per tab let one of them clear the other's
 * flag. A tab is dirty while *any* of its sources says so.
 *
 * Booleans, never callbacks: the store records what each source says, it does
 * not hand out functions to call (a store is not a service locator). Query and
 * script tabs are not reported here — their text lives in `useTabs` already
 * and `isQueryTabDirty` reads it there.
 *
 * Memory only, per window. A draft does not survive a restart either, so
 * neither does its flag.
 */

import { create } from "zustand";

/** Who is speaking for a tab: a name per component (`"structure"`,
 *  `"sideEditor"`, `"draftRow"`…), stable for the component's lifetime. */
export type DirtySource = string;

interface TabDirtyState {
  /** tab id → the sources currently reporting it dirty. */
  dirty: Record<string, Record<DirtySource, true>>;
  report: (tabId: string, source: DirtySource, dirty: boolean) => void;
  /** Forget every source of a tab — it has just been closed. */
  forget: (tabId: string) => void;
}

export const useTabDirty = create<TabDirtyState>((set) => ({
  dirty: {},
  report: (tabId, source, dirty) =>
    set((s) => {
      const current = s.dirty[tabId];
      if (dirty === !!current?.[source]) return s;
      const sources = { ...current };
      if (dirty) sources[source] = true;
      else delete sources[source];
      const next = { ...s.dirty };
      if (Object.keys(sources).length > 0) next[tabId] = sources;
      else delete next[tabId];
      return { dirty: next };
    }),
  forget: (tabId) =>
    set((s) => {
      if (!s.dirty[tabId]) return s;
      const next = { ...s.dirty };
      delete next[tabId];
      return { dirty: next };
    }),
}));

/** Whether any source reports `tabId` dirty. */
export function isTabReportedDirty(tabId: string): boolean {
  return !!useTabDirty.getState().dirty[tabId];
}
