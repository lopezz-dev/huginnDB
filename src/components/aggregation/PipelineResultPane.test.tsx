/**
 * @vitest-environment jsdom
 *
 * The whole-pipeline output pane, shared by text mode and stage mode's bottom
 * panel: what its header says and how an empty result reads. The documents
 * themselves are `PipelineOutput`'s, covered next door.
 */
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import i18n from "@/lib/i18n";
import { PipelineResultPane } from "./PipelineResultPane";
import type { QueryResult } from "@/types";

vi.mock("@/lib/tauri", () => ({
  api: { updatePreferences: () => Promise.resolve() },
}));

const empty = { columns: ["_id"], rows: [], row_types: [] } as unknown as QueryResult;

afterEach(cleanup);

describe("PipelineResultPane", () => {
  it("names the stage the output is read after, and counts the documents", () => {
    render(
      <PipelineResultPane
        result={empty}
        error={null}
        loading={false}
        truncated
        afterStage={3}
        emptyLabel="pending"
      />,
    );
    expect(screen.getByText(i18n.t("aggregation.outputTitle"))).toBeTruthy();
    expect(
      screen.getByText(i18n.t("aggregation.outputAfterStage", { index: 3 })),
    ).toBeTruthy();
    expect(
      screen.getByText(
        i18n.t("aggregation.stage.docCount", { count: 0, suffix: "+" }),
      ),
    ).toBeTruthy();
  });

  it("speaks about the pipeline, not a stage, when nothing comes out", () => {
    render(
      <PipelineResultPane
        result={empty}
        error={null}
        loading={false}
        emptyLabel="pending"
      />,
    );
    expect(
      screen.getByText(i18n.t("aggregation.pipelineNoDocuments")),
    ).toBeTruthy();
    expect(screen.queryByText(i18n.t("aggregation.noDocuments"))).toBeNull();
  });

  it("shows the error instead of a count", () => {
    render(
      <PipelineResultPane
        result={null}
        error="stage 2: unknown operator"
        loading={false}
        emptyLabel="pending"
      />,
    );
    expect(screen.getByText("stage 2: unknown operator")).toBeTruthy();
    expect(screen.queryByText(/docs/)).toBeNull();
  });

  it("shows the caller's placeholder before the first run", () => {
    render(
      <PipelineResultPane
        result={null}
        error={null}
        loading={false}
        emptyLabel="Every stage is off"
      />,
    );
    expect(screen.getByText("Every stage is off")).toBeTruthy();
  });
});
