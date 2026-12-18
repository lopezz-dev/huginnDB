/**
 * @vitest-environment jsdom
 *
 * The arrive-here highlight of a preference row: a jump scrolls the row into
 * view and lights it for `FLASH_MS`, then lets go.
 *
 * Both halves were broken for as long as the jump existed and no test noticed,
 * because the effect consumed the request (`clearHighlight()`) and scheduled
 * the scroll and the timer in the same place: clearing the request changed the
 * effect's own dependency, so its cleanup cancelled both on the next render.
 * A jump to a row below the fold left it below the fold, and the ring stayed
 * until the section unmounted. Found in the canary while checking PR #394.
 */
import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import "@/lib/i18n";
import { PrefRow } from "./PrefRow";
import { useSettingsDialog } from "@/components/settings/useSettingsDialog";

const scrollIntoView = vi.fn();

function row() {
  return document.querySelector<HTMLElement>('[data-pref-id="editor.fontSize"]')!;
}

function renderRow() {
  return render(
    <PrefRow label="Font size" prefId="editor.fontSize">
      <input />
    </PrefRow>,
  );
}

beforeEach(() => {
  vi.useFakeTimers();
  scrollIntoView.mockClear();
  Element.prototype.scrollIntoView = scrollIntoView;
  useSettingsDialog.setState({ highlightPrefId: null });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("PrefRow arrive-here highlight", () => {
  it("scrolls the row into view and lights it on a jump", () => {
    renderRow();
    act(() => useSettingsDialog.setState({ highlightPrefId: "editor.fontSize" }));
    expect(useSettingsDialog.getState().highlightPrefId).toBeNull();
    expect(row().className).toContain("animate-brand-flash");

    act(() => vi.advanceTimersToNextFrame());
    expect(scrollIntoView).toHaveBeenCalledTimes(1);
  });

  it("lets go of the ring once FLASH_MS has passed", () => {
    renderRow();
    act(() => useSettingsDialog.setState({ highlightPrefId: "editor.fontSize" }));
    act(() => vi.advanceTimersByTime(1599));
    expect(row().className).toContain("animate-brand-flash");
    act(() => vi.advanceTimersByTime(1));
    expect(row().className).not.toContain("animate-brand-flash");
    expect(row().className).not.toContain("ring-brand");
  });

  it("ignores a jump to another row", () => {
    renderRow();
    act(() => useSettingsDialog.setState({ highlightPrefId: "editor.wordWrap" }));
    act(() => vi.advanceTimersToNextFrame());
    expect(row().className).not.toContain("animate-brand-flash");
    expect(scrollIntoView).not.toHaveBeenCalled();
  });
});
