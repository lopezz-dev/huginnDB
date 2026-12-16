/**
 * A script tab (ADR #151): a `mongosh` script — the JavaScript an AI tool
 * writes when asked to check something in MongoDB — edited here and run once
 * by the backend, with its output below.
 *
 * The tab only *shows*. It never starts `mongosh` and never decides whether a
 * run is allowed: Run hands the buffer to `run_mongosh_script`, which asks the
 * policy what opening `mongosh` asks (`guard::mongosh`) and refuses
 * regardless of what this tab draws. The lock on Run is advisory (ADR #96).
 *
 * The output is text, not a grid: `mongosh` gives no structured result for a
 * file (its `--json` works only with `--eval`), and these scripts report
 * through `printjson` anyway. A statement that wants the grid belongs in a
 * query tab, whose bounded grammar can tell a read from a write.
 */

import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import Editor from "@monaco-editor/react";
import { Panel, PanelGroup, PanelResizeHandle } from "react-resizable-panels";
import { Copy, Play, Square } from "lucide-react";

import { Button } from "@/components/ui/button";
import { IconButton } from "@/components/ui/icon-button";
import { Spinner } from "@/components/ui/spinner";
import { SimpleTooltip } from "@/components/ui/tooltip";
import { EditorContextMenu, useMenuEditor } from "@/components/menus/EditorContextMenu";
import { useTabSwitcher } from "@/components/shell/TabSwitcher";
import { copyToClipboard } from "@/lib/clipboard";
import { databaseOfViewId, parentConnectionId } from "@/lib/connectionLabel";
import { useShortcutLabel } from "@/lib/keybindings/useShortcutLabel";
import { editorOptionsFromPrefs } from "@/lib/monaco/editorOptions";
import { registerEditorActionRedispatch } from "@/lib/monaco/monacoKeybindings";
import { useEditorOptions } from "@/lib/monaco/useEditorOptions";
import { useMonacoTheme } from "@/lib/monaco/useMonacoTheme";
import { scriptDatabase, scriptStatus } from "@/lib/mongo/scriptOutcome";
import { notify } from "@/lib/notify";
import { useMongoshLock } from "@/lib/policy/access";
import { api } from "@/lib/tauri";
import { cn, shortId } from "@/lib/utils";
import { useCommandPalette } from "@/stores/dialogs/commandPalette";
import { usePreferences, selectEditorPrefs } from "@/stores/preferences/preferences";
import { useTabs } from "@/stores/session/tabs";
import type { ScriptOutcome } from "@/types";

/** A run in flight, or what the last one left. `error` is a refusal or a
 *  failure to start — the backend never got to run the script. */
type RunState =
  | { phase: "idle" }
  | { phase: "running"; runId: string }
  | { phase: "done"; outcome: ScriptOutcome }
  | { phase: "error"; message: string };

export function ScriptTab({ tabId, connectionId }: { tabId: string; connectionId: string }) {
  const { t } = useTranslation();
  const script = useTabs((s) => s.tabs.find((tab) => tab.id === tabId)?.query ?? "");
  const title = useTabs((s) => s.tabs.find((tab) => tab.id === tabId)?.title ?? "");
  const updateQuery = useTabs((s) => s.updateQuery);
  const editorPrefs = usePreferences(selectEditorPrefs);
  const monacoTheme = useMonacoTheme(editorPrefs.theme);
  const [menuEditor, attachMenuEditor] = useMenuEditor();
  const runShortcut = useShortcutLabel("runQuery");
  const stopShortcut = useShortcutLabel("stopQuery");
  // The same lock the terminal's `mongosh` shows, asked about this tab's
  // target (the per-database view the policy names).
  const lock = useMongoshLock(connectionId);
  const [run, setRun] = useState<RunState>({ phase: "idle" });

  const running = run.phase === "running";
  const empty = !script.trim();

  const start = useCallback(async () => {
    if (running || empty || lock) return;
    const runId = shortId();
    setRun({ phase: "running", runId });
    try {
      const outcome = await api.runMongoshScript(
        parentConnectionId(connectionId),
        scriptDatabase(databaseOfViewId(connectionId)),
        script,
        runId,
      );
      setRun({ phase: "done", outcome });
    } catch (e) {
      setRun({ phase: "error", message: String(e) });
    }
  }, [running, empty, lock, connectionId, script]);

  const stop = useCallback(() => {
    if (run.phase !== "running") return;
    void api.cancelQuery(run.runId);
  }, [run]);

  // Monaco keeps a handler for its whole life, so the keys read the latest
  // callbacks through refs (the reason `QueryEditorTab` has `runAtRef`).
  const startRef = useRef(start);
  const stopRef = useRef({ running, stop });
  useEffect(() => {
    startRef.current = start;
    stopRef.current = { running, stop };
  }, [start, running, stop]);

  const disposeRef = useRef<(() => void) | null>(null);
  useEffect(() => () => disposeRef.current?.(), []);

  function handleMount(editor: unknown) {
    attachMenuEditor(editor);
    // Run and Stop are the query tab's own rebindable actions, so a script
    // runs on the key a query does. They cannot be Monaco `addCommand`s (a
    // fixed key, gotcha #9): `registerEditorActionRedispatch` reads the live
    // binding on every keystroke.
    disposeRef.current?.();
    disposeRef.current = registerEditorActionRedispatch(
      editor as Parameters<typeof registerEditorActionRedispatch>[0],
      [
        { id: "runQuery", run: () => void startRef.current() },
        { id: "runAll", run: () => void startRef.current() },
        {
          id: "stopQuery",
          run: () => {
            if (!stopRef.current.running) return false;
            stopRef.current.stop();
          },
        },
        { id: "toggleCommandPalette", run: () => useCommandPalette.getState().toggle() },
        { id: "openCommandActions", run: () => useCommandPalette.getState().openWith(">") },
        { id: "toggleTabSwitcher", run: () => useTabSwitcher.getState().toggle() },
      ],
    );
  }

  const handleChange = useCallback(
    (v: string | undefined) => updateQuery(tabId, v ?? ""),
    [tabId, updateQuery],
  );
  const editorOptions = useEditorOptions(
    () => ({ ...editorOptionsFromPrefs(editorPrefs), tabSize: 2 }),
    [editorPrefs],
  );

  return (
    <PanelGroup direction="vertical" className="h-full" autoSaveId="script-editor-split">
      <Panel defaultSize={60} minSize={20}>
        <div className="flex h-full flex-col">
          <div className="flex items-center gap-2 border-b border-border bg-background px-2 py-1">
            {running ? (
              <Button size="sm" variant="destructive" onClick={stop} className="gap-1.5">
                <Spinner size="sm" />
                <Square className="h-3 w-3 fill-current" />
                {t("query.stop")}
                {stopShortcut && <Kbd tone="destructive">{stopShortcut}</Kbd>}
              </Button>
            ) : (
              // A disabled button shows no tooltip; the lock's reason is the
              // line beside it instead.
              <SimpleTooltip
                label={
                  runShortcut
                    ? t("script.runTitle", { shortcut: runShortcut })
                    : t("script.runTitleUnbound")
                }
              >
                <Button
                  size="sm"
                  onClick={() => void start()}
                  disabled={empty || !!lock}
                  className="gap-1.5"
                >
                  <Play className="h-3.5 w-3.5" />
                  {t("script.run")}
                  {runShortcut && <Kbd tone="brand">{runShortcut}</Kbd>}
                </Button>
              </SimpleTooltip>
            )}
            <span className="truncate text-xs text-muted-foreground">
              {lock ?? t("script.hint")}
            </span>
          </div>
          <div className="flex flex-1 overflow-hidden">
            <EditorContextMenu
              className="flex-1"
              data-kb-scope="editor"
              editor={menuEditor}
              header={{ title, tags: ["mongosh"] }}
              width="md"
              commandPalette={() => useCommandPalette.getState().toggle()}
            >
              <Editor
                height="100%"
                language="javascript"
                theme={monacoTheme}
                value={script}
                onChange={handleChange}
                onMount={handleMount}
                options={editorOptions}
              />
            </EditorContextMenu>
          </div>
        </div>
      </Panel>
      <PanelResizeHandle className="h-1 bg-border hover:bg-primary/30" />
      <Panel defaultSize={40} minSize={10}>
        <ScriptOutput run={run} />
      </Panel>
    </PanelGroup>
  );
}

function Kbd({ tone, children }: { tone: "brand" | "destructive"; children: string }) {
  return (
    <kbd
      className={cn(
        "ml-0.5 rounded-sm border px-1 py-px text-3xs font-medium leading-none",
        tone === "brand"
          ? "border-brand-foreground/30 bg-brand-foreground/10"
          : "border-destructive-foreground/30 bg-destructive-foreground/10",
      )}
    >
      {children}
    </kbd>
  );
}

/** The run's output: a status line, then what `mongosh` printed — stdout as
 *  it came, stderr after it in the error colour. */
function ScriptOutput({ run }: { run: RunState }) {
  const { t } = useTranslation();

  if (run.phase === "idle" || run.phase === "running") {
    return (
      <div className="flex h-full items-center justify-center gap-2 text-xs text-muted-foreground">
        {run.phase === "running" && <Spinner size="sm" />}
        {run.phase === "running" ? t("script.running") : t("script.empty")}
      </div>
    );
  }
  if (run.phase === "error") {
    return (
      <div className="h-full overflow-auto p-3">
        <p className="text-xs font-semibold text-destructive">{t("script.couldNotRun")}</p>
        <pre className="mt-1 whitespace-pre-wrap font-mono text-xs text-destructive">
          {run.message}
        </pre>
      </div>
    );
  }

  const { outcome } = run;
  const status = scriptStatus(outcome);
  const text = [outcome.stdout, outcome.stderr].filter(Boolean).join("\n");
  return (
    <div className="flex h-full flex-col">
      <div className="flex items-center gap-2 border-b border-border px-3 py-1 text-xs">
        <span
          className={cn(
            "font-semibold",
            status.tone === "ok" && "text-foreground",
            status.tone === "error" && "text-destructive",
            status.tone === "stopped" && "text-muted-foreground",
          )}
        >
          {t(`script.status.${status.key}`, status.values)}
        </span>
        {outcome.truncated && (
          <span className="text-muted-foreground">{t("script.truncated")}</span>
        )}
        <IconButton
          className="ml-auto"
          icon={Copy}
          label={t("script.copyOutput")}
          flat
          disabled={!text}
          onClick={() =>
            void copyToClipboard(text).then(() => notify.success(t("script.copied")))
          }
        />
      </div>
      <div className="flex-1 overflow-auto p-3 font-mono text-xs">
        {!outcome.stdout && !outcome.stderr ? (
          <p className="font-sans text-muted-foreground">{t("script.noOutput")}</p>
        ) : (
          <>
            {outcome.stdout && <pre className="whitespace-pre-wrap">{outcome.stdout}</pre>}
            {outcome.stderr && (
              <pre className="whitespace-pre-wrap text-destructive">{outcome.stderr}</pre>
            )}
          </>
        )}
      </div>
    </div>
  );
}
