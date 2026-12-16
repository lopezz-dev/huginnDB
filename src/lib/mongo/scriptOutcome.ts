/**
 * What a script tab says about a finished run (ADR #151), as data the tab
 * renders: one status line, its tone, and whether the output was cut. Pure,
 * so the wording rules are tested without a Monaco or a backend.
 */

import type { ScriptOutcome } from "@/types";

export type ScriptTone = "ok" | "error" | "stopped";

export interface ScriptStatus {
  /** i18n key under `script.status.*` and its values. */
  key: "ok" | "failed" | "stopped" | "killed";
  values: { code?: number; ms: number };
  tone: ScriptTone;
}

export function scriptStatus(outcome: ScriptOutcome): ScriptStatus {
  const ms = outcome.durationMs;
  switch (outcome.end.kind) {
    case "exited":
      return outcome.end.code === 0
        ? { key: "ok", values: { ms }, tone: "ok" }
        : { key: "failed", values: { code: outcome.end.code, ms }, tone: "error" };
    case "stopped":
      return { key: "stopped", values: { ms }, tone: "stopped" };
    case "killed":
      return { key: "killed", values: { ms }, tone: "error" };
  }
}

/** The database a run switches to, from the tab's target id: the view's
 *  database, else `null` — a connection bound to one database already lands
 *  there through its URI. */
export function scriptDatabase(databaseOfView: string): string | null {
  return databaseOfView.trim() ? databaseOfView : null;
}
