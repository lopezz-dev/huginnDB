import { describe, expect, it } from "vitest";
import {
  clampManualHeight,
  EDITOR_ONLY_MAX_PX,
  EDITOR_ONLY_MIN_PX,
  MANUAL_MAX_PX,
  MANUAL_MIN_PX,
  pipelineOutput,
  stageCardHeight,
  WITH_OUTPUT_MAX_PX,
  WITH_OUTPUT_MIN_PX,
} from "@/lib/mongo/stageOutput";
import type { PipelineStage } from "@/lib/mongo/pipeline";
import type { StagePreview } from "@/types";

const stage = (id: string, enabled = true): PipelineStage => ({
  id,
  body: "{}",
  enabled,
});
const preview = (index: number): StagePreview => ({
  index,
  skipped: false,
  result: { columns: [], rows: [], row_types: [] } as never,
  error: null,
  truncated: false,
});

describe("pipelineOutput", () => {
  it("is the last stage's preview when every stage is enabled", () => {
    const p = preview(1);
    const out = pipelineOutput(
      [stage("a"), stage("b")],
      new Map([
        ["a", preview(0)],
        ["b", p],
      ]),
    );
    expect(out).toEqual({ stageNumber: 2, preview: p });
  });

  it("skips disabled stages at the end", () => {
    const p = preview(0);
    const out = pipelineOutput(
      [stage("a"), stage("b", false), stage("c", false)],
      new Map([["a", p]]),
    );
    expect(out).toEqual({ stageNumber: 1, preview: p });
  });

  it("has no preview yet before the first run answers", () => {
    expect(pipelineOutput([stage("a")], new Map())).toEqual({
      stageNumber: 1,
      preview: undefined,
    });
  });

  it("is null when no stage is enabled, or there are none", () => {
    expect(pipelineOutput([stage("a", false)], new Map())).toBeNull();
    expect(pipelineOutput([], new Map())).toBeNull();
  });
});

describe("stageCardHeight", () => {
  it("keeps the editor-only bounds when the output column is hidden", () => {
    expect(
      stageCardHeight({ bodyLines: 1, showOutput: false, docs: 50, fields: 14, truncated: true }),
    ).toBe(EDITOR_ONLY_MIN_PX);
    expect(
      stageCardHeight({ bodyLines: 100, showOutput: false, docs: 0, fields: 0, truncated: false }),
    ).toBe(EDITOR_ONLY_MAX_PX);
  });

  it("gives a three-line stage room for its output", () => {
    const h = stageCardHeight({
      bodyLines: 3,
      showOutput: true,
      docs: 3,
      fields: 2,
      truncated: false,
    });
    expect(h).toBeGreaterThanOrEqual(WITH_OUTPUT_MIN_PX);
    expect(h).toBeGreaterThan(
      stageCardHeight({ bodyLines: 3, showOutput: false, docs: 3, fields: 2, truncated: false }),
    );
  });

  it("grows with documents, fields and the truncated footer, up to a ceiling", () => {
    const few = stageCardHeight({ bodyLines: 1, showOutput: true, docs: 3, fields: 2, truncated: false });
    const more = stageCardHeight({ bodyLines: 1, showOutput: true, docs: 4, fields: 2, truncated: false });
    const wider = stageCardHeight({ bodyLines: 1, showOutput: true, docs: 4, fields: 3, truncated: false });
    const cut = stageCardHeight({ bodyLines: 1, showOutput: true, docs: 4, fields: 3, truncated: true });
    expect(more).toBeGreaterThan(few);
    expect(wider).toBeGreaterThan(more);
    expect(cut).toBeGreaterThan(wider);
    expect(
      stageCardHeight({ bodyLines: 1, showOutput: true, docs: 10, fields: 14, truncated: true }),
    ).toBe(WITH_OUTPUT_MAX_PX);
  });

  it("follows a long editor when it needs more than the output", () => {
    const h = stageCardHeight({ bodyLines: 18, showOutput: true, docs: 1, fields: 1, truncated: false });
    expect(h).toBe(18 * 19 + 24);
  });
});

describe("clampManualHeight", () => {
  it("rounds and bounds a dragged height", () => {
    expect(clampManualHeight(10)).toBe(MANUAL_MIN_PX);
    expect(clampManualHeight(5000)).toBe(MANUAL_MAX_PX);
    expect(clampManualHeight(300.6)).toBe(301);
  });
});
