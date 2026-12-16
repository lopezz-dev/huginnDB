import { useEffect, useRef } from "react";

/**
 * Run the latest `commit` when the component unmounts.
 *
 * For a field that saves itself on blur, Enter or a short debounce rather than
 * through a Save button. Those used to lose the last edit when the field went
 * away first — Escape or the scrim closing Settings mid-word, a section switch
 * inside the 400 ms debounce — because a removed element is not guaranteed a
 * `blur`, and a cleared timer never fires. Asking "discard changes?" would be
 * the wrong answer for a field the user expects to save itself (ADR #153), so
 * it saves instead.
 *
 * `commit` must be idempotent and decide for itself whether anything changed:
 * it also runs on an unmount with nothing pending, and under React's
 * development double-mount. The ref is refreshed during render, so the cleanup
 * sees the draft of the last render, not the first.
 */
export function useCommitOnUnmount(commit: () => void): void {
  const ref = useRef(commit);
  ref.current = commit;
  useEffect(() => () => ref.current(), []);
}
