/**
 * Open a script tab (ADR #151): a `mongosh` script, run once by the backend.
 *
 * `connectionId` is the tab's target as every other tab holds it — a
 * per-database view id (`<parent>::db::<db>`) when the script was opened on a
 * database node, else the connection itself. The run splits it back into the
 * top-level connection `mongosh` signs in as and the database it switches to.
 *
 * Never deduplicated: two scripts on the same database are two pieces of
 * work, like two query tabs.
 */

import i18n from "i18next";
import { open as openFileDialog } from "@tauri-apps/plugin-dialog";

import { api } from "@/lib/tauri";
import { useTabs } from "@/stores/session/tabs";

export interface OpenScriptTabOptions {
  /** The script. Omitted means a new, empty one. */
  script?: string;
  /** Tab title; the file's name when it came from one. */
  title?: string;
}

/** Returns the new tab's id. */
export function openScriptTab(connectionId: string, opts: OpenScriptTabOptions = {}): string {
  return useTabs.getState().open({
    kind: "script",
    title: opts.title ?? i18n.t("tabs.mongoScriptFileName"),
    connectionId,
    query: opts.script ?? "",
  });
}

/** The file name at the end of `path`, whichever separator it uses. */
export function fileNameOf(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

/**
 * Ask for a `.js` / `.mongodb` file and read it. `null` when the person
 * cancels. The file is only read: running the tab never writes it back.
 *
 * `t` is passed in for the reason `pickAndSplitSqlFile` takes it: the caller's
 * live `t` follows a language change made in this session.
 */
export async function pickScriptFile(
  t: (key: string) => string,
): Promise<{ title: string; script: string } | null> {
  const picked = await openFileDialog({
    multiple: false,
    directory: false,
    title: t("schema.openScript.pickTitle"),
    filters: [{ name: "mongosh", extensions: ["js", "mongodb"] }],
  });
  if (typeof picked !== "string" || !picked) return null;
  const script = await api.readTextFile(picked);
  return { title: fileNameOf(picked), script };
}
