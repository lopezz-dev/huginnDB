/**
 * Pure rules about what the stage editor shows, kept out of the components so
 * both the stage cards and the tab's result panel read the same answer.
 *
 * - `pipelineOutput` — which preview *is* the pipeline's output in stage mode.
 * - `stageCardHeight` — how tall a stage card is when the user has not sized
 *   it by hand.
 */

import type { PipelineStage } from "@/lib/mongo/pipeline";
import type { StagePreview } from "@/types";

export interface PipelineOutputRef {
  /** 1-based position of the stage whose output the pipeline ends with. */
  stageNumber: number;
  /** Its preview — absent until the first run answers. */
  preview: StagePreview | undefined;
}

/**
 * The pipeline's output is the output of its **last enabled** stage.
 *
 * Not simply the last stage: a disabled stage is left out of every request
 * (`preview_stages` answers it with `skipped`), so a pipeline whose final card
 * is switched off ends one stage earlier. `null` when no stage is enabled —
 * there is no pipeline to have an output, and the caller says so rather than
 * showing an empty result.
 */
export function pipelineOutput(
  stages: PipelineStage[],
  previews: ReadonlyMap<string, StagePreview>,
): PipelineOutputRef | null {
  for (let i = stages.length - 1; i >= 0; i--) {
    const stage = stages[i];
    if (!stage.enabled) continue;
    return { stageNumber: i + 1, preview: previews.get(stage.id) };
  }
  return null;
}

/** Editor line height plus Monaco's top/bottom padding (8 + 8) and a margin. */
const EDITOR_LINE_PX = 19;
const EDITOR_PAD_PX = 24;
/** A document card in `DocumentListView`: its header plus one line per
 *  top-level field — the same estimate that list uses before it measures. */
const DOC_HEADER_PX = 28;
const FIELD_LINE_PX = 20;
const OUTPUT_PAD_PX = 16;
/** The "sample truncated" footer under the documents. */
const TRUNCATED_FOOTER_PX = 22;

/** Without an output column the card only has to fit its editor. */
export const EDITOR_ONLY_MIN_PX = 120;
export const EDITOR_ONLY_MAX_PX = 420;
/** With one, it has to show a few documents even for a three-line `$limit`. */
export const WITH_OUTPUT_MIN_PX = 220;
export const WITH_OUTPUT_MAX_PX = 480;
/** Bounds for a height the user drags by hand. */
export const MANUAL_MIN_PX = 120;
export const MANUAL_MAX_PX = 1200;

export interface StageHeightInput {
  /** Lines in the stage body. */
  bodyLines: number;
  /** Whether the card shows its output column. */
  showOutput: boolean;
  /** Documents in the stage's preview (0 when there is none yet). */
  docs: number;
  /** Top-level fields in the preview's columns — each is a line per card. */
  fields: number;
  /** The preview hit the sample limit, so a footer says so. */
  truncated: boolean;
}

/**
 * The automatic height of a stage card: whichever half needs more room.
 *
 * It used to be the editor alone, so the output beside a three-line `$limit`
 * was squeezed into 120 px whatever it held. The output's need is estimated
 * the way `DocumentListView` estimates a card before measuring it — a header
 * plus a line per top-level field — and capped, since the documents scroll
 * inside the pane and the user can always drag the card taller.
 */
export function stageCardHeight({
  bodyLines,
  showOutput,
  docs,
  fields,
  truncated,
}: StageHeightInput): number {
  const editor = bodyLines * EDITOR_LINE_PX + EDITOR_PAD_PX;
  if (!showOutput) return clamp(editor, EDITOR_ONLY_MIN_PX, EDITOR_ONLY_MAX_PX);
  const output =
    docs * (DOC_HEADER_PX + Math.max(1, fields) * FIELD_LINE_PX) +
    OUTPUT_PAD_PX +
    (truncated ? TRUNCATED_FOOTER_PX : 0);
  return clamp(Math.max(editor, output), WITH_OUTPUT_MIN_PX, WITH_OUTPUT_MAX_PX);
}

/** Keep a dragged height inside sane bounds. */
export function clampManualHeight(px: number): number {
  return clamp(Math.round(px), MANUAL_MIN_PX, MANUAL_MAX_PX);
}

function clamp(v: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, v));
}
