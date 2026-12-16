/**
 * Whether an Escape pressed inside a Monaco editor belongs to one of the
 * editor's own overlays — the suggest list, the parameter hints, the find
 * widget — rather than to the dialog around it.
 *
 * Radix listens for Escape on the document in the capture phase, so it sees
 * the key before Monaco does and, left alone, treats it as "close the
 * dialog". Monaco still receives the key afterwards and closes its widget, so
 * both happen at once. With a discard guard in front of the close that means
 * a "Discard changes?" prompt for what the user meant as "dismiss the
 * autocomplete". A dialog hosting an editor passes this to
 * `onEscapeKeyDown` and calls `preventDefault()` when it is true; Monaco then
 * handles the key alone.
 */
export function escapeOwnedByEditor(event: KeyboardEvent): boolean {
  const target = event.target;
  if (!(target instanceof Element)) return false;
  const editor = target.closest(".monaco-editor");
  if (!editor) return false;
  return (
    editor.querySelector(
      ".suggest-widget.visible, .parameter-hints-widget.visible, .find-widget.visible",
    ) !== null
  );
}
