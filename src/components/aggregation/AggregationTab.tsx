/**
 * The MongoDB aggregation editor — and, because a MongoDB view *is* a stored
 * pipeline, the MongoDB view editor too.
 *
 * `commands/view.rs` rejects MongoDB on purpose: there is no `CREATE VIEW` to
 * diff, so `ViewEditorTab`'s "two SELECT bodies and a DDL preview" model has
 * nothing to work with. This tab is the parallel surface. It opens over a
 * collection as a scratch pipeline, or over an existing view with that view's
 * pipeline already loaded, and "Save as view" / "Update view" is what turns one
 * into the other (`create` / `collMod`).
 *
 * Two modes over one pipeline:
 *
 * - **Stages** — a card per stage, each showing *its own* output (the pipeline
 *   truncated after it). This is the mode that makes a long `$lookup` chain
 *   readable, and it is why the backend has a per-stage preview command rather
 *   than just a "run it" one.
 * - **Text** — the whole array in one editor, with the pipeline's output beside
 *   it. Faster for pasting a pipeline in, or for editing one that is already
 *   understood.
 *
 * The two are the same pipeline, so switching between them is a *conversion*,
 * and it goes through the backend (`formatMongoPipeline`): splitting an array
 * literal into stages needs the relaxed grammar (a stage body is full of
 * commas), and only Rust has a parser for it. The frontend never parses a
 * pipeline — see `lib/mongo/pipeline.ts`.
 *
 * State is local and the tab is not persisted (like the structure and view
 * editors): an editing session, not a browsing one worth restoring.
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Spinner } from "@/components/ui/spinner";
import { notify } from "@/lib/notify";
import { PolicyLockHint } from "@/components/common/PolicyLock";
import { usePolicyLock } from "@/lib/policy/access";
import {
  Braces,
  Code2,
  Database,
  PanelBottom,
  Plus,
  RefreshCw,
  Save,
  Share2,
  Wand2,
} from "lucide-react";
import { Panel, PanelGroup, PanelResizeHandle } from "react-resizable-panels";
import { Button } from "@/components/ui/button";
import { Label } from "@/components/ui/label";
import { Segmented } from "@/components/ui/segmented";
import { Switch } from "@/components/ui/switch";
import { SimpleTooltip } from "@/components/ui/tooltip";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown";
import { PipelineEditor } from "@/components/aggregation/PipelineEditor";
import { PipelineResultPane } from "@/components/aggregation/PipelineResultPane";
import { StageCard } from "@/components/aggregation/StageCard";
import { StageRail } from "@/components/aggregation/StageRail";
import { SaveViewDialog } from "@/components/aggregation/dialogs/SaveViewDialog";
import { ExportPipelineDialog } from "@/components/aggregation/dialogs/ExportPipelineDialog";
import {
  duplicateStage,
  newStage,
  stagesFromBodies,
  toStageInputs,
  type PipelineStage,
} from "@/lib/mongo/pipeline";
import { pipelineOutput } from "@/lib/mongo/stageOutput";
import { api } from "@/lib/tauri";
import type { MongoCompletionEntry } from "@/lib/monaco/monacoMongo";
import {
  tableKey,
  useEnsureSchemaLoaded,
  useSchema,
} from "@/stores/session/schema";
import { useTabs } from "@/stores/session/tabs";
import { cn } from "@/lib/utils";
import type { QueryResult, StagePreview, StructureMode } from "@/types";
import { useReloadable } from "@/lib/useReloadable";
import { useReportTabDirty } from "@/lib/tabs/useReportTabDirty";

interface Props {
  tabId: string;
  connectionId: string;
  /** Database (the explorer's "schema" axis for MongoDB). Display only — the
   *  connection is already scoped to it. */
  schema?: string;
  /** The collection the pipeline reads from. For a view tab this is filled in
   *  from the view's own `viewOn` once it loads. */
  collection?: string;
  /** The view being edited, when the tab was opened from one. */
  view?: string;
  mode: StructureMode;
}

/** How many documents each preview samples. Kept small by default because
 *  every stage runs its own aggregation on every debounce. */
const SAMPLE_SIZES = [5, 10, 25, 50];
const PREVIEW_DEBOUNCE_MS = 500;

/** What the close guard compares (ADR #153): the source plus whichever form of
 *  the pipeline the current editor mode treats as the truth. Stage ids are
 *  left out — they are React keys, minted afresh by every load. */
function pipelineSnapshot(
  editorMode: "stages" | "text",
  source: string,
  stages: PipelineStage[],
  text: string,
): string {
  return JSON.stringify(
    editorMode === "stages"
      ? { source, stages: stages.map(({ body, enabled }) => ({ body, enabled })) }
      : { source, text },
  );
}

export function AggregationTab({
  tabId,
  connectionId,
  schema,
  collection,
  view,
  mode,
}: Props) {
  const { t } = useTranslation();
  const refreshSchema = useSchema((s) => s.refresh);
  const renameTab = useTabs((s) => s.rename);

  const [editorMode, setEditorMode] = useState<"stages" | "text">("stages");
  const [source, setSource] = useState(collection ?? "");
  const [boundView, setBoundView] = useState<string | undefined>(
    mode === "edit" ? view : undefined,
  );
  // Saving a view is DDL (`collMod` / `create`), on the bound view when there
  // is one. Running the pipeline is a read of its source, which the tab's
  // gate has already checked — one that joins other collections is refused by
  // the backend under a rule that limits relations, and says so.
  const saveLock = usePolicyLock(
    connectionId,
    "ddl",
    boundView ? { schema, name: boundView } : null,
  );

  const [stages, setStages] = useState<PipelineStage[]>(() => [
    newStage("$match"),
  ]);
  const [text, setText] = useState("[\n  { $match: {} }\n]");
  const [collapsed, setCollapsed] = useState<Set<string>>(() => new Set());

  /** Each stage card's own output column ("Output per stage"). */
  const [showPreview, setShowPreview] = useState(true);
  /** Stage mode's bottom panel with the whole pipeline's output. Text mode
   *  always shows its output beside the editor, so this only applies there. */
  const [showResult, setShowResult] = useState(true);
  const [sampleSize, setSampleSize] = useState(10);
  const [previewing, setPreviewing] = useState(false);
  /** Previews keyed by **stage id**, never by index. A preview run is aligned
   *  to the stage list as it was when the request left; reorder or delete a
   *  stage while one is in flight and an index-keyed map would paint the wrong
   *  card's output for a beat (ADR #7, one surface over). Keying
   *  by identity means a stale entry simply doesn't match. */
  const [stagePreviews, setStagePreviews] = useState<Map<string, StagePreview>>(
    () => new Map(),
  );
  const [textResult, setTextResult] = useState<QueryResult | null>(null);
  /** A failure that belongs to the pipeline as a whole rather than to one
   *  stage — a bad source collection, a server refusal, a text-mode syntax
   *  error. Per-stage problems ride on their own `StagePreview.error`. */
  const [pipelineError, setPipelineError] = useState<string | null>(null);

  const [saveOpen, setSaveOpen] = useState(false);
  const [saving, setSaving] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [exportText, setExportText] = useState<string | null>(null);
  const [exportError, setExportError] = useState<string | null>(null);

  const [dragIndex, setDragIndex] = useState<number | null>(null);
  const [dropIndex, setDropIndex] = useState<number | null>(null);

  const cardRefs = useRef<(HTMLDivElement | null)[]>([]);

  // Unsaved-draft flag for the close guard (ADR #153). The baseline is the
  // snapshot of what the tab opened with — the scratch default here, replaced
  // by the bound view's pipeline in `load` — and then of each successful save.
  // A mode switch is a conversion, not an edit: a clean pipeline re-baselines
  // on the converted form; one already edited cannot be compared across the
  // two forms, so `null` keeps it dirty until it is saved.
  const [baseline, setBaseline] = useState<string | null>(() =>
    pipelineSnapshot("stages", collection ?? "", stages, text),
  );
  const currentSnapshot = pipelineSnapshot(editorMode, source, stages, text);
  const dirty = currentSnapshot !== baseline;
  useReportTabDirty(tabId, "pipeline", dirty);

  // ---------------------------------------------------------------------
  // Live completion data (collection + field names for the pipeline editor)
  //
  // Nothing here is a new fetch path: `tables` is already loaded eagerly by
  // `useEnsureSchemaLoaded`/`refresh` for the explorer tree, and `columns`
  // (field names, `infer_columns`'s 100-document sample) is the same lazy,
  // session-cached slice `TableRow` populates on expand — reused here, not
  // duplicated. A collection is only ever sampled once per session unless the
  // user refreshes the schema; `$lookup`-referenced collections stay purely
  // on-demand, requested only once the completion provider actually asks.
  // ---------------------------------------------------------------------

  useEnsureSchemaLoaded(connectionId);
  const schemaState = useSchema((s) => s.byConnection[connectionId]);
  const loadColumns = useSchema((s) => s.loadColumns);

  const collections = useMemo(
    () => schemaState?.tables.map((t) => t.name) ?? [],
    [schemaState],
  );

  /** Collections whose fields have already been requested this session, so a
   *  burst of completion requests for the same still-loading collection (one
   *  per keystroke) fires at most one `loadColumns` call — mirrors the guard
   *  `TableRow` already uses (only fetch when the key is absent), plus an
   *  in-flight marker `useSchema` itself doesn't track. */
  const pendingFieldsRef = useRef<Set<string>>(new Set());

  const requestFields = useCallback(
    (name: string) => {
      const key = tableKey(undefined, name);
      if (schemaState?.columns[key] || schemaState?.columnErrors[key]) return;
      if (pendingFieldsRef.current.has(name)) return;
      pendingFieldsRef.current.add(name);
      void loadColumns(connectionId, undefined, name).finally(() => {
        pendingFieldsRef.current.delete(name);
      });
    },
    [connectionId, loadColumns, schemaState],
  );

  const getFields = useCallback(
    (name: string): string[] | undefined =>
      schemaState?.columns[tableKey(undefined, name)]?.map((c) => c.name),
    [schemaState],
  );

  // The source collection is needed almost everywhere in the editor, so it's
  // preloaded as soon as it's known.
  useEffect(() => {
    if (source) requestFields(source);
  }, [source, requestFields]);

  const completion: MongoCompletionEntry = useMemo(
    () => ({
      getCollections: () => collections,
      sourceCollection: () => source,
      getFields,
      requestFields,
    }),
    [collections, source, getFields, requestFields],
  );

  // ---------------------------------------------------------------------
  // Load an existing view
  // ---------------------------------------------------------------------

  const load = useCallback(async () => {
    if (!view) return;
    const def = await api.getMongoView(connectionId, view);
    const loadedStages = def.stages.length
      ? stagesFromBodies(def.stages)
      : [newStage("$match")];
    const loadedText = def.pipeline || "[]";
    setSource(def.viewOn);
    setBoundView(def.name);
    setStages(loadedStages);
    setText(loadedText);
    // Only ever runs on mount, while the editor is still in stage mode.
    setBaseline(
      pipelineSnapshot("stages", def.viewOn, loadedStages, loadedText),
    );
  }, [view, connectionId]);
  const { loading, error: loadError } = useReloadable(
    mode === "edit" ? load : null,
  );

  // ---------------------------------------------------------------------
  // Preview
  // ---------------------------------------------------------------------

  /** Live values for the debounced runner, which is registered once and must
   *  not close over the first render's pipeline (same ref pattern the query
   *  editor uses for its Monaco commands). */
  const previewInput = useMemo(
    () => ({ editorMode, stages, text, source, sampleSize }),
    [editorMode, stages, text, source, sampleSize],
  );
  const previewRef = useRef(previewInput);
  previewRef.current = previewInput;

  /** Guards against an out-of-order response overwriting a newer one: the
   *  per-stage preview of a 16-stage pipeline can easily outlive the next
   *  keystroke's. */
  const runSeq = useRef(0);

  const runPreview = useCallback(() => {
    const input = previewRef.current;
    if (!input.source) return;
    const seq = ++runSeq.current;
    setPreviewing(true);

    const finish = () => {
      if (seq === runSeq.current) setPreviewing(false);
    };

    if (input.editorMode === "stages") {
      const ids = input.stages.map((s) => s.id);
      api
        .previewMongoStages({
          connectionId,
          source: input.source,
          stages: toStageInputs(input.stages),
          limit: input.sampleSize,
        })
        .then((previews) => {
          if (seq !== runSeq.current) return;
          setStagePreviews(
            new Map(
              previews
                .filter((p) => ids[p.index] !== undefined)
                .map((p) => [ids[p.index], p]),
            ),
          );
          setPipelineError(null);
        })
        .catch((e) => {
          if (seq !== runSeq.current) return;
          setStagePreviews(new Map());
          setPipelineError(String(e));
        })
        .finally(finish);
      return;
    }

    api
      .runMongoPipeline({
        connectionId,
        source: input.source,
        text: input.text,
        limit: input.sampleSize,
      })
      .then((result) => {
        if (seq !== runSeq.current) return;
        setTextResult(result);
        setPipelineError(null);
      })
      .catch((e) => {
        if (seq !== runSeq.current) return;
        setTextResult(null);
        setPipelineError(String(e));
      })
      .finally(finish);
  }, [connectionId]);

  /** Whether anything on screen needs a preview: a stage card's output, the
   *  result panel (stage mode) or the output beside the text editor — which
   *  the text mode shows whenever the per-stage switch is on, as before. */
  const previewWanted =
    showPreview || (editorMode === "stages" && showResult);

  useEffect(() => {
    if (loading) return;
    if (!previewWanted) {
      // Drop what was on screen rather than leaving it: the rail's per-stage
      // counts would otherwise keep answering "how many documents does this
      // stage emit" with numbers from a pipeline that has since been edited.
      setStagePreviews(new Map());
      setTextResult(null);
      return;
    }
    const id = setTimeout(runPreview, PREVIEW_DEBOUNCE_MS);
    return () => clearTimeout(id);
  }, [previewInput, runPreview, previewWanted, loading]);

  // ---------------------------------------------------------------------
  // Stage editing
  // ---------------------------------------------------------------------

  const updateStage = useCallback((id: string, body: string) => {
    setStages((prev) => prev.map((s) => (s.id === id ? { ...s, body } : s)));
  }, []);

  const addStage = useCallback(() => {
    const stage = newStage("$match");
    setStages((prev) => [...prev, stage]);
    // Let the card mount before scrolling to it.
    requestAnimationFrame(() => {
      const last = cardRefs.current[cardRefs.current.length - 1];
      last?.scrollIntoView({ behavior: "smooth", block: "nearest" });
    });
  }, []);

  /**
   * Insert a fresh stage at `index`, pushing whatever was there down.
   *
   * The pipeline is ordered and the order is the meaning, so "add" alone —
   * which could only append — made the common edit awkward: realising a
   * `$match` belongs *before* the `$lookup` you already wrote meant appending
   * one and dragging it up past everything. Each card offers this for its own
   * position; the foot of the list still appends. See `StageCard`'s note on why
   * one button per card is above rather than below.
   */
  const insertStageAt = useCallback((index: number) => {
    const stage = newStage("$match");
    setStages((prev) => {
      const next = [...prev];
      next.splice(Math.max(0, Math.min(index, next.length)), 0, stage);
      return next;
    });
    // Same one-frame wait `addStage` needs: the card has to mount before it can
    // be scrolled to.
    requestAnimationFrame(() => {
      cardRefs.current[index]?.scrollIntoView({
        behavior: "smooth",
        block: "nearest",
      });
    });
  }, []);

  /**
   * Copy the stage at `index` and drop the copy directly after it.
   *
   * Below, where insert is above, and the two are not inconsistent: an insert
   * is "make room *here*", so it takes the position you clicked from; a
   * duplicate is "another one like this", which belongs next to its original
   * and after it, the way duplication reads everywhere else.
   */
  const duplicateStageAt = useCallback((index: number) => {
    setStages((prev) => {
      const source = prev[index];
      if (!source) return prev;
      const next = [...prev];
      next.splice(index + 1, 0, duplicateStage(source));
      return next;
    });
    requestAnimationFrame(() => {
      cardRefs.current[index + 1]?.scrollIntoView({
        behavior: "smooth",
        block: "nearest",
      });
    });
  }, []);

  const moveStage = useCallback((from: number, to: number) => {
    setStages((prev) => {
      if (from === to || from < 0 || from >= prev.length) return prev;
      const next = [...prev];
      const [moved] = next.splice(from, 1);
      next.splice(to > from ? to - 1 : to, 0, moved);
      return next;
    });
  }, []);

  function scrollToStage(index: number) {
    cardRefs.current[index]?.scrollIntoView({
      behavior: "smooth",
      block: "start",
    });
  }

  // ---------------------------------------------------------------------
  // Mode switching / formatting
  // ---------------------------------------------------------------------

  /**
   * Switch modes by converting the pipeline through the backend.
   *
   * Going to text drops disabled stages, and says so: a text pipeline has
   * nowhere to record "this stage is off", and silently promoting a disabled
   * stage to an active one would change what the pipeline returns.
   */
  async function switchMode(next: "stages" | "text") {
    if (next === editorMode) return;
    const wasDirty = dirty;
    try {
      let converted: string;
      if (next === "text") {
        const dropped = stages.filter((s) => !s.enabled).length;
        const formatted = await api.formatMongoPipeline({
          stages: stages.filter((s) => s.enabled).map((s) => s.body),
        });
        setText(formatted.text);
        converted = pipelineSnapshot("text", source, stages, formatted.text);
        if (dropped > 0) {
          notify.info(t("aggregation.disabledDropped", { count: dropped }));
        }
      } else {
        const formatted = await api.formatMongoPipeline({ text });
        const nextStages = formatted.stages.length
          ? stagesFromBodies(formatted.stages)
          : [newStage("$match")];
        setStages(nextStages);
        converted = pipelineSnapshot("stages", source, nextStages, text);
      }
      setEditorMode(next);
      // ADR #153: converting is not editing (see `baseline`).
      setBaseline(wasDirty ? null : converted);
    } catch (e) {
      // The pipeline has to parse before it can be re-shaped, so a syntax
      // error blocks the switch rather than silently discarding stages.
      notify.error(t("aggregation.switchFailed", { message: String(e) }));
    }
  }

  async function formatPipeline() {
    try {
      if (editorMode === "text") {
        const formatted = await api.formatMongoPipeline({ text });
        setText(formatted.text);
      } else {
        const formatted = await api.formatMongoPipeline({
          stages: stages.map((s) => s.body),
        });
        setStages((prev) =>
          prev.map((stage, i) => ({
            ...stage,
            body: formatted.stages[i] ?? stage.body,
          })),
        );
      }
    } catch (e) {
      notify.error(t("aggregation.formatFailed", { message: String(e) }));
    }
  }

  /** One stage's body, from its card's right-click menu: the toolbar's
   *  Format does every stage, which is not what a menu opened on one card
   *  is about. */
  async function formatStage(id: string) {
    const body = stages.find((s) => s.id === id)?.body;
    if (body === undefined) return;
    try {
      const formatted = await api.formatMongoPipeline({ stages: [body] });
      const next = formatted.stages[0];
      if (next !== undefined) updateStage(id, next);
    } catch (e) {
      notify.error(t("aggregation.formatFailed", { message: String(e) }));
    }
  }

  // ---------------------------------------------------------------------
  // Export / save
  // ---------------------------------------------------------------------

  async function openExport() {
    setExportOpen(true);
    setExportText(null);
    setExportError(null);
    try {
      const formatted =
        editorMode === "text"
          ? await api.formatMongoPipeline({ text })
          : await api.formatMongoPipeline({
              stages: stages.filter((s) => s.enabled).map((s) => s.body),
            });
      setExportText(formatted.text);
    } catch (e) {
      setExportError(String(e));
    }
  }

  async function saveView(name: string) {
    setSaving(true);
    // What is being saved becomes the baseline once the save succeeds.
    const saved = currentSnapshot;
    try {
      await api.saveMongoView({
        connectionId,
        name,
        viewOn: source,
        ...(editorMode === "text"
          ? { text }
          : { stages: toStageInputs(stages) }),
        // Redefining only applies to the view this tab is already bound to;
        // any other name is a new view, even from a tab that has one.
        create: name !== boundView,
      });
      setBoundView(name);
      setBaseline(saved);
      renameTab(tabId, `${name} (${t("tabs.aggregationSuffix")})`);
      await refreshSchema(connectionId);
      notify.success(t("aggregation.saveView.saved", { name }));
      setSaveOpen(false);
    } catch (e) {
      notify.error(t("aggregation.saveView.failed", { message: String(e) }));
    } finally {
      setSaving(false);
    }
  }

  // ---------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------

  if (loading) {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-xs text-muted-foreground">
        <Spinner size="md" />
        {t("aggregation.loading")}
      </div>
    );
  }
  if (loadError) {
    return <div className="p-4 text-xs text-destructive">{loadError}</div>;
  }

  // The last *enabled* stage's output — a switched-off final card is not part
  // of the pipeline. `null` when no stage is enabled.
  const output = pipelineOutput(stages, stagePreviews);
  const finalPreview = output?.preview;

  return (
    <div className="flex h-full min-h-0 flex-col">
      {/* Toolbar */}
      <div className="flex flex-wrap items-center gap-2 border-b border-border px-3 py-2">
        <Database className="h-3.5 w-3.5 text-muted-foreground" />
        <span className="font-mono text-xs">
          {schema && <span className="text-muted-foreground">{schema}.</span>}
          {source || t("aggregation.noSource")}
        </span>
        {boundView && (
          <span className="rounded-sm bg-brand/15 px-1.5 py-0.5 text-3xs uppercase tracking-wider text-brand">
            {t("aggregation.boundToView", { name: boundView })}
          </span>
        )}

        <div className="ml-auto flex items-center gap-2">
          <Button
            variant="ghost"
            size="sm"
            className="h-7 text-xs"
            onClick={() => void formatPipeline()}
            title={t("aggregation.format")}
          >
            <Wand2 className="mr-1.5 h-3.5 w-3.5" />
            {t("aggregation.format")}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            className="h-7 text-xs"
            onClick={() => void openExport()}
          >
            <Share2 className="mr-1.5 h-3.5 w-3.5" />
            {t("aggregation.export.action")}
          </Button>

          {boundView ? (
            <DropdownMenu>
              <PolicyLockHint reason={saveLock}>
                <DropdownMenuTrigger asChild>
                  <Button
                    size="sm"
                    className="h-7 text-xs"
                    disabled={saving || !!saveLock}
                    icon={Save}
                  >
                    {t("aggregation.save")}
                  </Button>
                </DropdownMenuTrigger>
              </PolicyLockHint>
              <DropdownMenuContent align="end">
                <DropdownMenuItem
                  onSelect={() => void saveView(boundView)}
                >
                  {t("aggregation.saveView.submitUpdate")}
                </DropdownMenuItem>
                <DropdownMenuItem
                  onSelect={() => setSaveOpen(true)}
                >
                  {t("aggregation.saveView.titleCreate")}
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          ) : (
            <PolicyLockHint reason={saveLock}>
              <Button
                size="sm"
                className="h-7 text-xs"
                onClick={() => setSaveOpen(true)}
                disabled={!source || !!saveLock}
              >
                <Save className="mr-1.5 h-3.5 w-3.5" />
                {t("aggregation.saveView.titleCreate")}
              </Button>
            </PolicyLockHint>
          )}
        </div>
      </div>

      {/* Mode + preview controls */}
      <div className="flex flex-wrap items-center gap-3 border-b border-border px-3 py-1.5">
        <Segmented
          value={editorMode}
          onValueChange={(v) => void switchMode(v)}
          size="sm"
          aria-label={t("aggregation.mode")}
          options={[
            {
              value: "stages",
              label: t("aggregation.modeStages"),
              icon: <Braces className="h-3.5 w-3.5" />,
            },
            {
              value: "text",
              label: t("aggregation.modeText"),
              icon: <Code2 className="h-3.5 w-3.5" />,
            },
          ]}
        />

        <div className="ml-auto flex items-center gap-3">
          {previewing && (
            <RefreshCw className="h-3 w-3 animate-spin text-muted-foreground" />
          )}
          <div className="flex items-center gap-1.5">
            <Label
              htmlFor={`${tabId}-sample-size`}
              className="text-2xs font-normal text-muted-foreground"
            >
              {t("aggregation.sampleSize")}
            </Label>
            <Select
              value={String(sampleSize)}
              onValueChange={(v) => setSampleSize(Number(v))}
            >
              <SelectTrigger
                id={`${tabId}-sample-size`}
                className="h-6 w-16 text-2xs"
              >
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {SAMPLE_SIZES.map((n) => (
                  <SelectItem key={n} value={String(n)} className="text-2xs">
                    {n}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
          </div>
          {/* Stock `Switch`, unstyled — the same control (and the same size)
              the Settings dialog uses for every preference. It is the app's one
              on/off affordance, and a toolbar is not a reason to grow a second
              one a shade smaller. */}
          <div className="flex items-center gap-1.5">
            <Switch
              id={`${tabId}-show-preview`}
              checked={showPreview}
              onCheckedChange={setShowPreview}
            />
            <Label
              htmlFor={`${tabId}-show-preview`}
              className="text-2xs font-normal text-muted-foreground"
            >
              {/* In stage mode the switch governs each card's own output
                  column — the whole pipeline's output has its own panel now,
                  so the label says which of the two it is. In text mode there
                  is only one output, and it is still "Preview". */}
              {editorMode === "stages"
                ? t("aggregation.stageOutput")
                : t("aggregation.preview")}
            </Label>
          </div>
          {editorMode === "stages" && (
            <SimpleTooltip label={t("aggregation.resultPanelHint")}>
              <Button
                variant="ghost"
                size="sm"
                className={cn("h-7 text-xs", showResult && "bg-secondary")}
                aria-pressed={showResult}
                onClick={() => setShowResult((v) => !v)}
              >
                <PanelBottom className="mr-1.5 h-3.5 w-3.5" />
                {t("aggregation.resultPanel")}
              </Button>
            </SimpleTooltip>
          )}
        </div>
      </div>

      {editorMode === "stages" && (
        <StageRail
          stages={stages}
          previews={stagePreviews}
          onSelect={scrollToStage}
          onAdd={addStage}
        />
      )}

      {/* A pipeline error that isn't tied to one stage (a bad source, a server
          refusal) has nowhere else to surface in stage mode. */}
      {editorMode === "stages" && pipelineError && (
        <div className="border-b border-destructive/40 bg-destructive/10 px-3 py-1.5 font-mono text-2xs text-destructive">
          {pipelineError}
        </div>
      )}

      {/* Body */}
      {editorMode === "stages" ? (
        // The stage list over the pipeline's output, like the query editor's
        // editor over its results (60/40). Panels that come and go inside one
        // group need a stable `id` and `order`, or the library mixes up
        // their saved sizes.
        <PanelGroup direction="vertical" className="min-h-0 flex-1">
          <Panel
            id="stages"
            order={1}
            defaultSize={showResult ? 60 : 100}
            minSize={20}
          >
            <div className="h-full space-y-2 overflow-auto p-2">
              {stages.map((stage, i) => (
                <div
                  key={stage.id}
                  ref={(el) => {
                    cardRefs.current[i] = el;
                  }}
                >
                  <StageCard
                    stage={stage}
                    index={i}
                    preview={stagePreviews.get(stage.id)}
                    previewing={previewing}
                    showPreview={showPreview}
                    collapsed={collapsed.has(stage.id)}
                    dragging={dragIndex === i}
                    dropTarget={
                      dropIndex === i && dragIndex !== null && dragIndex !== i
                    }
                    onChange={(body) => updateStage(stage.id, body)}
                    onFormat={() => void formatStage(stage.id)}
                    onToggleEnabled={() =>
                      setStages((prev) =>
                        prev.map((s) =>
                          s.id === stage.id ? { ...s, enabled: !s.enabled } : s,
                        ),
                      )
                    }
                    onToggleCollapsed={() =>
                      setCollapsed((prev) => {
                        const next = new Set(prev);
                        if (next.has(stage.id)) next.delete(stage.id);
                        else next.add(stage.id);
                        return next;
                      })
                    }
                    onInsertBefore={() => insertStageAt(i)}
                    onDuplicate={() => duplicateStageAt(i)}
                    onDelete={() =>
                      setStages((prev) => prev.filter((s) => s.id !== stage.id))
                    }
                    onRun={runPreview}
                    onDragStart={() => setDragIndex(i)}
                    onDragOver={() => setDropIndex(i)}
                    onDragEnd={() => {
                      if (dragIndex !== null && dropIndex !== null) {
                        moveStage(dragIndex, dropIndex);
                      }
                      setDragIndex(null);
                      setDropIndex(null);
                    }}
                    completion={completion}
                  />
                </div>
              ))}

              <button
                onClick={addStage}
                className={cn(
                  "flex w-full items-center justify-center gap-1.5 rounded-lg border border-dashed border-border",
                  "py-3 text-xs text-muted-foreground transition-colors hover:border-brand/50 hover:text-brand",
                )}
              >
                <Plus className="h-3.5 w-3.5" />
                {t("aggregation.addStage")}
              </button>

              {/* Say so when the pipeline is empty: there is nothing for the
                  result panel or any card to show. */}
              {stages.length === 0 && (
                <div className="py-8 text-center text-xs text-muted-foreground">
                  {t("aggregation.emptyPipeline")}
                </div>
              )}
              {/* Guarded on both outputs being hidden: the last stage's own card
                  (per-stage column) or the result panel already shows this exact
                  error — repeating it here duplicated every stage-level error the
                  moment the failing stage was also the last one (the common case
                  with a short pipeline). With both hidden, nothing else shows it,
                  and this is the only place a failure surfaces. Since the result
                  panel can't show anything while it is hidden either, this keeps
                  the old behaviour of the per-stage switch alone. */}
              {!showPreview && !showResult && finalPreview?.error && (
                <div className="rounded-lg bg-destructive/10 p-3 font-mono text-2xs text-destructive">
                  {finalPreview.error}
                </div>
              )}
            </div>
          </Panel>
          {showResult && (
            <>
              <PanelResizeHandle className="h-px bg-border transition-colors hover:bg-brand/40" />
              <Panel id="result" order={2} defaultSize={40} minSize={15}>
                <PipelineResultPane
                  result={finalPreview?.result ?? null}
                  error={finalPreview?.error ?? null}
                  loading={previewing}
                  truncated={finalPreview?.truncated}
                  afterStage={output?.stageNumber}
                  emptyLabel={
                    output
                      ? t("aggregation.previewPending")
                      : t("aggregation.noEnabledStages")
                  }
                />
              </Panel>
            </>
          )}
        </PanelGroup>
      ) : (
        <PanelGroup direction="horizontal" className="min-h-0 flex-1">
          <Panel defaultSize={showPreview ? 55 : 100} minSize={30}>
            <PipelineEditor
              value={text}
              onChange={setText}
              onRun={runPreview}
              height="100%"
              lineNumbers
              completion={completion}
              menuHeader={{ title: t("editorMenu.subject.pipeline") }}
              onFormat={() => void formatPipeline()}
            />
          </Panel>
          {showPreview && (
            <>
              <PanelResizeHandle className="w-px bg-border transition-colors hover:bg-brand/40" />
              <Panel defaultSize={45} minSize={20}>
                <PipelineResultPane
                  result={textResult}
                  error={pipelineError}
                  loading={previewing}
                  emptyLabel={t("aggregation.previewPending")}
                />
              </Panel>
            </>
          )}
        </PanelGroup>
      )}

      <SaveViewDialog
        open={saveOpen}
        onOpenChange={setSaveOpen}
        source={source}
        boundView={boundView}
        saving={saving}
        onSubmit={(name) => void saveView(name)}
      />
      <ExportPipelineDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        pipelineText={exportText}
        error={exportError}
        source={source}
        viewName={boundView}
      />
    </div>
  );
}
