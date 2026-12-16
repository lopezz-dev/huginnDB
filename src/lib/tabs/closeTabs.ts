/**
 * Close tabs the way the user asked to, asking first when any of them holds
 * work that exists nowhere else (ADR #153).
 *
 * Every user-driven close goes through here — the tab's X and middle click,
 * its context menu (close, others, to the right, others in this connection,
 * all), the tab switcher, the command palette and the shortcuts. Closes the app
 * makes on its own do not: a disconnect has already saved the tab list and
 * gives the tabs back on reconnect, a collection moved to another database
 * makes its tabs point at nothing, and a structure or view tab closes itself
 * after a successful Apply.
 *
 * Which tabs an operation closes comes from `closeReducers`, the same
 * functions the store runs, so the question names exactly the tabs that would
 * go. One question per gesture, however many tabs it closes.
 */

import i18n from "i18next";

import { confirmDiscard } from "@/lib/confirmDestructive";
import { tabLeafTitle } from "@/lib/connectionLabel";
import { useConnections } from "@/stores/session/connections";
import { isQueryTabDirty } from "@/lib/tabs/queryBaseline";
import { tabsClosedBy, useTabs, type CloseOp } from "@/stores/session/tabs";
import { isTabReportedDirty, useTabDirty } from "@/stores/session/tabDirty";
import type { AppTab } from "@/types";

/** Whether closing `tab` would lose something. */
export function isTabDirty(tab: AppTab): boolean {
  return isQueryTabDirty(tab) || isTabReportedDirty(tab.id);
}

const RUN: Record<CloseOp, (id?: string) => void> = {
  one: (id) => useTabs.getState().close(id!),
  all: () => useTabs.getState().closeAll(),
  others: (id) => useTabs.getState().closeOthers(id!),
  toRight: (id) => useTabs.getState().closeToRight(id!),
  othersInConnection: (id) => useTabs.getState().closeOthersInConnection(id!),
};

/**
 * The dirty tabs as the question names them: by the name the tab strip shows
 * (`tabLeafTitle` — "Album", not "chinook.db.Album"), with tabs that share a
 * name folded into one entry and a count — two new queries read
 * "query.sql (×2)" rather than "query.sql, query.sql", which named two tabs
 * the user could not tell apart.
 */
export function namesForQuestion(tabs: AppTab[]): string {
  const profiles = useConnections.getState().profiles;
  const counts = new Map<string, number>();
  for (const tab of tabs) {
    const name = tabLeafTitle(profiles, tab);
    counts.set(name, (counts.get(name) ?? 0) + 1);
  }
  return [...counts]
    .map(([name, n]) => (n > 1 ? `${name} (×${n})` : name))
    .join(", ");
}

/**
 * Run `op` (anchored on `id` where it needs one), once the user agrees to
 * lose the unsaved tabs among those it closes. Resolves with whether it ran.
 */
export async function requestCloseTabs(
  op: CloseOp,
  id?: string,
): Promise<boolean> {
  const closing = tabsClosedBy(useTabs.getState(), op, id);
  const dirty = closing.filter(isTabDirty);
  if (dirty.length > 0) {
    const names = namesForQuestion(dirty);
    const ok = await confirmDiscard(
      i18n.t("tabs.discardUnsaved", { count: dirty.length, names }),
    );
    if (!ok) return false;
  }
  RUN[op](id);
  for (const tab of closing) useTabDirty.getState().forget(tab.id);
  return true;
}
