/**
 * A section change asked for from outside while Settings is open is parked
 * for the dialog's discard guard rather than applied — moving unmounts the
 * section on screen, which may hold an unsaved draft (ADR #153).
 */

import { beforeEach, describe, expect, it } from "vitest";

import { useSettingsDialog } from "@/components/settings/useSettingsDialog";
import type { PrefId } from "@/lib/prefId";

const settings = () => useSettingsDialog.getState();
const pref = "editor.wordWrap" as PrefId;

beforeEach(() => {
  useSettingsDialog.setState({
    open: false,
    section: "general",
    highlightPrefId: null,
    suspendedAt: null,
    pendingJump: null,
  });
});

describe("jumps from outside Settings", () => {
  it("opens a closed Settings on the section straight away", () => {
    settings().openAt("security");
    expect(settings()).toMatchObject({ open: true, section: "security", pendingJump: null });
  });

  it("parks a jump to another section while Settings is open", () => {
    settings().openAt("jsonSchemas");
    settings().openAt("security");
    expect(settings().section).toBe("jsonSchemas");
    expect(settings().pendingJump).toEqual({ section: "security", prefId: null });
  });

  it("parks a pref jump too, keeping the pref to highlight", () => {
    settings().openAt("general");
    settings().openAtPref("editor", pref);
    expect(settings().section).toBe("general");
    expect(settings().pendingJump).toEqual({ section: "editor", prefId: pref });
  });

  it("applies a jump within the section on screen at once — nothing unmounts", () => {
    settings().openAt("editor");
    settings().openAtPref("editor", pref);
    expect(settings()).toMatchObject({ highlightPrefId: pref, pendingJump: null });
    settings().openAt();
    expect(settings().pendingJump).toBeNull();
  });

  it("hands the parked jump over once, and closing drops it", () => {
    settings().openAt("general");
    settings().openAt("security");
    expect(settings().takePendingJump()).toEqual({ section: "security", prefId: null });
    expect(settings().takePendingJump()).toBeNull();

    settings().openAt("vpn");
    settings().setOpen(false);
    expect(settings().pendingJump).toBeNull();
  });

  it("jumpTo moves at once, for the dialog after its own guard", () => {
    settings().openAt("general");
    settings().jumpTo("editor", pref);
    expect(settings()).toMatchObject({ section: "editor", highlightPrefId: pref });
  });
});
