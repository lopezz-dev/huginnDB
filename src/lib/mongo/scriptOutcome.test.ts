import { describe, expect, it } from "vitest";

import { scriptDatabase, scriptStatus } from "@/lib/mongo/scriptOutcome";
import type { ScriptOutcome } from "@/types";

function outcome(end: ScriptOutcome["end"]): ScriptOutcome {
  return { stdout: "", stderr: "", end, truncated: false, durationMs: 42 };
}

describe("scriptStatus", () => {
  it("reads a clean exit as success", () => {
    expect(scriptStatus(outcome({ kind: "exited", code: 0 }))).toEqual({
      key: "ok",
      values: { ms: 42 },
      tone: "ok",
    });
  });

  it("reads any other exit code as a failure that names the code", () => {
    expect(scriptStatus(outcome({ kind: "exited", code: 1 }))).toEqual({
      key: "failed",
      values: { code: 1, ms: 42 },
      tone: "error",
    });
  });

  it("keeps a Stop apart from a failure", () => {
    expect(scriptStatus(outcome({ kind: "stopped" })).tone).toBe("stopped");
    expect(scriptStatus(outcome({ kind: "killed" })).tone).toBe("error");
  });
});

describe("scriptDatabase", () => {
  it("is the view's database, and null for a bound connection", () => {
    expect(scriptDatabase("shop")).toBe("shop");
    expect(scriptDatabase("")).toBeNull();
  });
});
