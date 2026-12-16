---
id: 153
type: adr
status: accepted
date: 2026-12-16
tags: [ui, ux]
triggered_by_external_trap: false
related: [82, 95, 101]
supersedes: []
superseded_by: null
amends: []
---

# ADR #153: A dialog holding unsaved input asks before any gesture closes it

Every way of closing a dialog without saving it — the scrim, Escape, the corner X, Cancel, and anything that replaces or unmounts its form (picking another profile in the connection rail, a full-screen editor putting the dialog aside) — goes through one function from `useDiscardGuard` (`src/lib/discardGuard.tsx`). A clean form closes as before; a dirty one asks *Discard changes?* through the app's one `ConfirmHost` and stays open unless the user says so. Every dialog is classified as guarded or as having nothing to lose, and a test fails on one that is neither.

**Decision:** one hook per dialog, threaded by the call site into both `<Dialog onOpenChange>` and its Cancel button, with a per-file classification enforced by `src/lib/discardGuard.contract.test.ts`.

**Alternatives rejected:**

- **Guard inside `Dialog`/`DialogContent`** (wrap `onOpenChange` there, or `onInteractOutside`) — the Cancel buttons call the parent's setter directly, so a guard in the primitive sees the scrim and Escape and misses the button the user presses most. It would also make `ui/` import a store (`uiContracts` rule B).
- **Block the scrim click silently when dirty, ask on the rest** — proposed first; the maintainer chose that every gesture asks, so a click that does nothing is never read as a broken dialog.
- **Restorable drafts instead of a question** — saves work without interrupting, but needs a decision on where drafts live and what they may hold (connection forms carry passwords, which never touch disk). Kept for later; it would complement this, not replace it.
- **A static rule in `uiContracts.test.ts` detecting field controls** — most dialogs render their fields from a sub-component, so a scan for `<Input` misses the forms this exists for, and the file's rules require an empty allowlist. A classification, like `guard::HUMAN_POLICY` (ADR #95), is the honest shape.

## Context

Creating a connection and clicking outside the dialog closed it and lost everything typed. No dialog in the app looked at its form before closing: Radix closes on the scrim, Escape and the X, and the three that tracked `dirty` (`PolicyEditorDialog`, `OriginEditorOverlay`, `JsonSchemasSection`) only used it to enable Save.

## Consequences

- A form knows its own baseline: `useConnectionForm` exposes `dirty` against what the last `loadFields` put on screen. A form split across components (Settings) reports per section with `useReportDirty` inside the dialog's `discard.Scope`.
- A gesture inside a section that takes the dialog or the section away (a link that suspends Settings, a jump to another section) asks through `useScopeGuard`, the same `Scope` context — not a per-dialog context of its own. A parent that renders controls into a guarded dialog's `children` reports them with `<ReportDirty>` (`RenameObjectDialog`'s database picker).
- Radix listens for Escape on the document in the capture phase, before Monaco: a dialog hosting an editor calls `escapeOwnedByEditor` (`lib/monaco/escapeOwnedByEditor.ts`) in `onEscapeKeyDown`, so Escape closes Monaco's suggest/find widget instead of asking to discard the dialog.
- A section change asked for from *outside* an open Settings (menus, palette, a shortcut such as the lock key) is parked in `useSettingsDialog.pendingJump` and resolved by `SettingsDialog` through its guard; the dialog's own rail and search results use `jumpTo`, which moves at once after their own question. Callers outside keep calling `openAt`/`openAtPref` and need to know nothing about drafts.
- A field that saves itself (on blur, Enter or a debounce) is not guarded — asking to discard what the user expects to be saved would be the wrong question. It saves on unmount instead (`useCommitOnUnmount`, `src/lib/useCommitOnUnmount.ts`): a removed element is not guaranteed a `blur`, and a cleared debounce timer never fires.
- A question about losing part of a form rather than the whole dialog (leaving the index editor's raw keys for fields) calls `confirmDiscard` with its own message and asks whenever that part would be lost, whatever the form's overall dirtiness.
- Successful saves close through the raw callback, never through the guard — saving is not a discard.
- `confirmDiscard` ignores `ui.confirmDestructive`, for `confirmIrreversible`'s reason: typed input exists nowhere else. It uses its own `ConfirmTone` (`discard`) so `ConfirmHost` says *Keep editing* / *Discard* without the destructive colour.
- A suspend that unmounts a dialog (ADR #101) is a discard and is gated like one at the call site that triggers it.
- A new dialog must be added to `GUARDED` or to `NOTHING_TO_LOSE` with its reason; the test also fails on a guarded file that never calls `useDiscardGuard`. It does not prove each gesture is routed — that remains review.
- **Tabs follow the same rule.** Every user-driven close (the tab's X, its menu, the tab switcher, the palette, the shortcuts) goes through `requestCloseTabs` (`src/lib/tabs/closeTabs.ts`), which asks once per gesture, naming the dirty tabs among those it closes. Which tabs an operation closes comes from `closeReducers` in `stores/session/tabs.ts`, the functions the store itself runs, so the question and the close cannot disagree. A query or script tab is dirty when its non-empty text differs from `AppTab.savedHash` — a hash of what it opened with (saved query, file, history entry, empty seed) or was last saved as; the hash is persisted in `tab_state.json` (`PersistedTab.saved_hash`) so the rule survives a restart. Tabs whose draft lives in a component (structure, view, aggregation, a table tab's insert row, the shared side-editor panel) report through `useReportTabDirty(tabId, source, dirty)` into `stores/session/tabDirty.ts`, keyed by tab *and* source: a table tab has two reporters, and a single flag per tab let one clear the other's. Booleans, not callbacks, so the store never becomes a service locator. Closes the app makes on its own do not ask: a disconnect has saved the tabs and restores them on reconnect, a collection moved to another database leaves its tabs pointing at nothing, an editor closes itself after a successful Apply, and detaching moves a tab rather than losing it. `discardGuard.contract.test.ts` lists the files allowed to close tabs directly.
