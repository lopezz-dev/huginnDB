/**
 * Every dialog decides, once and in writing, whether closing it can throw away
 * something the user typed — ADR #153.
 *
 * Not in `uiContracts.test.ts`, whose rules are only written when their
 * allowlist can be empty. This one cannot be: a dialog that only confirms, or
 * only shows text, has nothing to lose, and asking "discard changes?" there
 * would be noise. So it is a *classification*, the shape the backend already
 * uses for `guard::HUMAN_POLICY` (ADR #95): every file that renders a
 * `DialogContent` is listed either as `GUARDED` — and then it must actually
 * call `useDiscardGuard` — or in `NOTHING_TO_LOSE` with the reason why. A new
 * dialog fails here until its author has made that call, which is the whole
 * point: the protection stays app-wide after the PR that introduced it.
 *
 * The test reads the file for `useDiscardGuard`, not whether every gesture is
 * routed through it; that part is the reviewer's, and `discardGuard.test.tsx`
 * covers the hook itself. Field controls are not detected statically on
 * purpose — most dialogs render their fields from a sub-component, so a scan
 * for `<Input` would miss the very forms this exists for.
 */

import { describe, expect, it } from "vitest";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, relative, sep } from "node:path";

const ROOT = "src/components";

/** Dialogs holding input that only the user can reproduce. */
const GUARDED = [
  "aggregation/dialogs/SaveViewDialog.tsx",
  "connection/dialogs/ConnectionDialog.tsx",
  "connection/dialogs/EnvironmentEditorDialog.tsx",
  "grid/dialogs/BulkUpdateDialog.tsx",
  "grid/dialogs/CellEditor.tsx",
  "grid/dialogs/ImportFileDialog.tsx",
  "grid/dialogs/InsertDocumentDialog.tsx",
  "grid/dialogs/InsertRowsDialog.tsx",
  "indexes/dialogs/IndexEditorDialog.tsx",
  "jsonSchema/dialogs/InferSchemaDialog.tsx",
  "origins/OriginEditorOverlay.tsx",
  "query/dialogs/SaveQueryDialog.tsx",
  "schema/dialogs/DatabaseVisibilityDialog.tsx",
  "schema/dialogs/NamePromptDialog.tsx",
  "settings/dialogs/PolicyEditorDialog.tsx",
  "settings/dialogs/SettingsDialog.tsx",
  "shell/dialogs/FeedbackDialog.tsx",
] as const;

/** Dialogs where closing loses nothing worth a question, and why. */
const NOTHING_TO_LOSE: Record<string, string> = {
  "aggregation/dialogs/ExportPipelineDialog.tsx":
    "shows the pipeline as code to copy; the only input is the language picked",
  "common/ConfirmDialog.tsx": "a yes/no question — dismissing it is the no",
  "common/ConfirmHost.tsx": "the confirm dialog itself, including this one's",
  "connection/ConnectionsTree.tsx":
    "picks connections from a list that reopening shows again in one click",
  "connection/PasswordPromptHost.tsx":
    "a credential prompt: dismissing it is how the connect is cancelled",
  "connection/VpnChallengeHost.tsx":
    "a one-time code prompt: dismissing it cancels the sign-in",
  "connection/VpnCredentialsHost.tsx":
    "a credential prompt: dismissing it cancels the sign-in",
  "connection/dialogs/AdHocDriverDialog.tsx":
    "one choice of driver, nothing typed",
  "connection/dialogs/CliConnectChoiceDialog.tsx":
    "one choice between two ways to connect",
  "connection/dialogs/ExportEnvironmentDialog.tsx":
    "export options that are re-picked in seconds",
  "connection/dialogs/ExportProfilesDialog.tsx":
    "export options that are re-picked in seconds",
  "connection/dialogs/ImportEnvironmentDialog.tsx":
    "reads a file the user still has; reopening reads it again",
  "connection/dialogs/ImportProfilesDialog.tsx":
    "reads a file the user still has; reopening reads it again",
  "grid/SideEditorPanel.tsx":
    "the dialog here is the side panel's own save-or-discard question",
  "grid/dialogs/PasteCellsDialog.tsx":
    "confirms a paste whose source is still on the clipboard",
  "jsonSchema/dialogs/ExportJsonSchemasDialog.tsx":
    "export options that are re-picked in seconds",
  "jsonSchema/dialogs/ImportJsonSchemasDialog.tsx":
    "reads a file the user still has; reopening reads it again",
  "lock/dialogs/MasterPasswordDialog.tsx":
    "a master-password prompt: dismissing it is the cancel",
  "schema/StructureEditorTab.tsx":
    "the dialog here confirms applying the tab's changes; the edits stay in the tab",
  "schema/dialogs/ExportDatabaseDialog.tsx":
    "export options that are re-picked in seconds",
  "schema/dialogs/ImportSqlDialog.tsx":
    "runs a file the user still has; nothing is typed",
  "settings/dialogs/CaptureShortcutDialog.tsx":
    "captures one key chord; pressing it again is the whole input",
  "settings/dialogs/GrantScriptDialog.tsx":
    "shows a generated script to copy",
  "settings/dialogs/ImportVsCodeThemeDialog.tsx":
    "picks a file the user still has",
  "shell/dialogs/DocsDialog.tsx": "read-only documentation",
  "shell/dialogs/WhatsNewDialog.tsx": "read-only release notes",
};

function walk(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) walk(path, out);
    else if (/\.tsx$/.test(entry) && !/\.test\.tsx$/.test(entry)) out.push(path);
  }
  return out;
}

/** Comments stripped, so a docstring naming the hook does not count. */
function code(path: string): string {
  return readFileSync(path, "utf8")
    .replace(/\/\*[\s\S]*?\*\//g, "")
    .replace(/^[ \t]*\/\/.*$/gm, "");
}

const rel = (p: string) => relative(ROOT, p).split(sep).join("/");

const DIALOGS = walk(ROOT)
  .filter((p) => !rel(p).startsWith("ui/"))
  .filter((p) => /<DialogContent\b/.test(code(p)))
  .map(rel)
  .sort();

describe("every dialog says whether closing it can lose input (ADR #153)", () => {
  it("each file rendering a DialogContent is classified", () => {
    const classified = new Set<string>([
      ...GUARDED,
      ...Object.keys(NOTHING_TO_LOSE),
    ]);
    expect(DIALOGS.filter((d) => !classified.has(d))).toEqual([]);
  });

  it("no file is in both lists, and none is listed that no longer exists", () => {
    const guarded = new Set<string>(GUARDED);
    expect(Object.keys(NOTHING_TO_LOSE).filter((d) => guarded.has(d))).toEqual(
      [],
    );
    const present = new Set(DIALOGS);
    expect(
      [...GUARDED, ...Object.keys(NOTHING_TO_LOSE)].filter(
        (d) => !present.has(d),
      ),
    ).toEqual([]);
  });

  it("every guarded dialog calls useDiscardGuard", () => {
    expect(
      GUARDED.filter((d) => !/\buseDiscardGuard\(/.test(code(join(ROOT, d)))),
    ).toEqual([]);
  });
});

/**
 * The same decision for closing tabs: a component closing a workspace tab goes
 * through `requestCloseTabs` (`lib/tabs/closeTabs.ts`), which asks about
 * unsaved work, unless it is listed here with the reason it may not ask.
 */
const CLOSES_TABS_DIRECTLY: Record<string, string> = {
  "components/schema/StructureEditorTab.tsx":
    "closes its own tab after a successful Apply — the edits are on the server",
  "components/schema/ViewEditorTab.tsx":
    "closes its own tab after a successful Apply — the edits are on the server",
  "components/shell/WorkspaceTab.tsx":
    "detaching moves the tab to its own window; nothing is lost",
};

function walkAll(dir: string, out: string[] = []): string[] {
  for (const entry of readdirSync(dir)) {
    const path = join(dir, entry);
    if (statSync(path).isDirectory()) walkAll(path, out);
    else if (/\.tsx?$/.test(entry) && !/\.test\.tsx?$/.test(entry)) out.push(path);
  }
  return out;
}

describe("closing a tab asks about unsaved work (ADR #153)", () => {
  it("only the listed files close tabs without requestCloseTabs", () => {
    const direct = /useTabs(?:\.getState\(\)|\(\s*\(s\)\s*=>\s*s)\.(?:close|closeAll|closeOthers|closeToRight|closeOthersInConnection)\b/;
    const offenders = [...walkAll("src/components"), ...walkAll("src/lib"), "src/App.tsx"]
      .map((p) => relative("src", p).split(sep).join("/"))
      .filter((p) => p !== "lib/tabs/closeTabs.ts")
      .filter((p) => direct.test(code(join("src", p))))
      .filter((p) => !(p in CLOSES_TABS_DIRECTLY));
    expect(offenders).toEqual([]);
  });
});
