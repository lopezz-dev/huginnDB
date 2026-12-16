/**
 * Ask before throwing away what the user has typed into a form — the one
 * shared answer to "I clicked outside the dialog and lost my new connection".
 *
 * Radix closes a dialog on four gestures — a click on the scrim, Escape, the
 * corner X and whatever Cancel button the call site wires to `onOpenChange`
 * — and before this none of them looked at the form. `useDiscardGuard` sits
 * in front of all four with one function: a clean form closes exactly as it
 * did, a dirty one asks first (`confirmDiscard`, through the app's one
 * `ConfirmHost`) and stays open unless the user says *Discard*. Every gesture
 * asks, the scrim click included — the maintainer chose that over silently
 * ignoring the click, so a click that does nothing is never mistaken for a
 * broken dialog.
 *
 * Why a hook the call site threads through, and not something `DialogContent`
 * does on its own: the Cancel buttons call the parent's setter directly, so a
 * guard living inside `Dialog` would see the scrim and Escape and miss the
 * button the user is most likely to press. One function handed to both is the
 * only shape where no path can skip it. See ADR #153.
 *
 * Saving is not a discard: a call site closes through its own `onOpenChange`
 * after a successful save, never through `requestClose`.
 *
 * A form split across components — Settings, whose sections own their own
 * drafts — reports its dirtiness upward with `useReportDirty` inside a
 * `DiscardScope`, so the dialog that owns the close sees every section without
 * each one being lifted into it.
 */

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  type ReactNode,
} from "react";
import { confirmDiscard } from "@/lib/confirmDestructive";

/** What nested sections write into (read only when a close is requested),
 *  and the dialog's own guard for a section gesture that takes the dialog or
 *  the section off screen. */
interface DirtyRegistry {
  report: (key: symbol, dirty: boolean) => void;
  guard: (action: () => void) => void;
}

const DiscardScopeContext = createContext<DirtyRegistry | null>(null);

export interface DiscardGuard {
  /** Hand to `<Dialog onOpenChange>`: opening passes straight through,
   *  closing asks first when the form is dirty. */
  onOpenChange: (open: boolean) => void;
  /** For a Cancel button, or anything else that closes the dialog without
   *  saving. */
  requestClose: () => void;
  /** Runs `action` — one that replaces the form without closing it, such as
   *  picking another profile in the connection rail — once the user agrees to
   *  lose the edits, or straight away on a clean form. */
  guard: (action: () => void) => void;
  /** Wrap the dialog's content in this so `useReportDirty` below it counts. */
  Scope: (props: { children: ReactNode }) => ReactNode;
}

/**
 * `dirty` is the form's own state; sections under `Scope` add theirs.
 * Both are read when a close is requested, not captured at render, so a
 * keystroke between the render and the click is never missed.
 *
 * Every member keeps its identity across renders (they read refs), so a memo
 * or effect may depend on them.
 */
export function useDiscardGuard(
  dirty: boolean,
  onOpenChange: (open: boolean) => void,
): DiscardGuard {
  const dirtyRef = useRef(dirty);
  dirtyRef.current = dirty;
  const onOpenChangeRef = useRef(onOpenChange);
  onOpenChangeRef.current = onOpenChange;
  const sections = useRef(new Map<symbol, boolean>());
  // One question at a time: a second scrim click while the first confirm is
  // up must not queue a second one behind it.
  const asking = useRef(false);

  const guard = useCallback((action: () => void) => {
    const isDirty =
      dirtyRef.current || [...sections.current.values()].some(Boolean);
    if (!isDirty) {
      action();
      return;
    }
    if (asking.current) return;
    asking.current = true;
    void confirmDiscard()
      .then((ok) => {
        if (ok) action();
      })
      .finally(() => {
        asking.current = false;
      });
  }, []);

  const requestClose = useCallback(
    () => guard(() => onOpenChangeRef.current(false)),
    [guard],
  );

  const handleOpenChange = useCallback(
    (open: boolean) => {
      if (open) onOpenChangeRef.current(true);
      else requestClose();
    },
    [requestClose],
  );

  const Scope = useMemo(() => {
    const registry: DirtyRegistry = {
      report: (key, value) => {
        if (value) sections.current.set(key, true);
        else sections.current.delete(key);
      },
      guard,
    };
    return function DiscardScope({ children }: { children: ReactNode }) {
      return (
        <DiscardScopeContext.Provider value={registry}>
          {children}
        </DiscardScopeContext.Provider>
      );
    };
  }, [guard]);

  return useMemo(
    () => ({ onOpenChange: handleOpenChange, requestClose, guard, Scope }),
    [handleOpenChange, requestClose, guard, Scope],
  );
}

/**
 * Tell the enclosing dialog's guard that this section holds unsaved edits.
 * Outside a `Scope` it does nothing, so a section can be rendered on its own
 * (a test, a future standalone page) without a guard above it.
 */
export function useReportDirty(dirty: boolean): void {
  const registry = useContext(DiscardScopeContext);
  const key = useRef(Symbol("dirty-section")).current;
  useEffect(() => {
    registry?.report(key, dirty);
  }, [registry, key, dirty]);
  useEffect(() => () => registry?.report(key, false), [registry, key]);
}

/**
 * The enclosing dialog's `guard`, for a gesture inside a section that takes
 * the dialog or the section away just as a close does — opening a full-screen
 * editor that suspends Settings (ADR #101), a link to another section. Asked
 * once, by the dialog that knows every section's state. Outside a `Scope` the
 * action runs straight away, the same "no scope, no question" rule as
 * `useReportDirty`.
 */
export function useScopeGuard(): (action: () => void) => void {
  return useContext(DiscardScopeContext)?.guard ?? runNow;
}

const runNow = (action: () => void) => action();

/**
 * `useReportDirty` as an element, for a parent that renders controls *into* a
 * guarded dialog's `children` — it sits outside that dialog's `Scope`, so it
 * cannot call the hook itself (`RenameObjectDialog`'s database picker inside
 * `NamePromptDialog`).
 */
export function ReportDirty({ dirty }: { dirty: boolean }): null {
  useReportDirty(dirty);
  return null;
}
