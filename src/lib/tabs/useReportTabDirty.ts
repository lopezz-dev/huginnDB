import { useEffect } from "react";

import { useTabDirty, type DirtySource } from "@/stores/session/tabDirty";

/**
 * Tell `requestCloseTabs` whether this component holds an unsaved draft for
 * `tabId` (ADR #153). `source` names the component, so two reporters for one
 * tab — a table tab's insert row and the side-editor panel — never clear each
 * other's flag. Cleared on unmount, so a tab that is gone, or one remounted in
 * a detached window (which reports again), never leaves a stale flag behind.
 */
export function useReportTabDirty(
  tabId: string,
  source: DirtySource,
  dirty: boolean,
): void {
  useEffect(() => {
    useTabDirty.getState().report(tabId, source, dirty);
  }, [tabId, source, dirty]);
  useEffect(
    () => () => useTabDirty.getState().report(tabId, source, false),
    [tabId, source],
  );
}
