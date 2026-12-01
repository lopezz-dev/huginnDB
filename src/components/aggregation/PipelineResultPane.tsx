/**
 * The pipeline's whole output under a "Pipeline output" header — the pane both
 * editor modes show it in: beside the editor in text mode, under the stage
 * list in stage mode (the bottom panel, like the query editor's results).
 *
 * One component so the two modes cannot drift apart in what the header says
 * or how an error, an empty pipeline or a truncated sample reads. It only
 * shows; which result *is* the pipeline's output is the caller's call
 * (`pipelineOutput` in stage mode, the text run in text mode).
 */

import { useTranslation } from "react-i18next";
import { PipelineOutput } from "@/components/aggregation/PipelineOutput";
import type { QueryResult } from "@/types";

interface Props {
  result: QueryResult | null;
  error: string | null;
  loading: boolean;
  truncated?: boolean;
  /** Shown in place of the documents when there is nothing to show yet. */
  emptyLabel: string;
  /** Stage mode: which stage the output is read after (1-based). */
  afterStage?: number;
}

export function PipelineResultPane({
  result,
  error,
  loading,
  truncated,
  emptyLabel,
  afterStage,
}: Props) {
  const { t } = useTranslation();
  const rows = result?.rows.length;
  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center gap-2 border-b border-border px-3 py-1 text-3xs uppercase tracking-wider text-muted-foreground">
        <span>{t("aggregation.outputTitle")}</span>
        {afterStage !== undefined && (
          <span className="normal-case tracking-normal">
            {t("aggregation.outputAfterStage", { index: afterStage })}
          </span>
        )}
        {rows !== undefined && !error && (
          <span className="ml-auto rounded-sm bg-muted px-1.5 py-0.5 font-mono normal-case tracking-normal">
            {t("aggregation.stage.docCount", {
              count: rows,
              suffix: truncated ? "+" : "",
            })}
          </span>
        )}
      </div>
      <PipelineOutput
        className="min-h-0 flex-1"
        result={result}
        error={error}
        loading={loading}
        truncated={truncated}
        emptyLabel={emptyLabel}
        noDocumentsLabel={t("aggregation.pipelineNoDocuments")}
      />
    </div>
  );
}
