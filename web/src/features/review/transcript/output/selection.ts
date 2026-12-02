/** Whether the reader's active text selection reaches into `output`. */
export function selectionIn(output: HTMLElement | null) {
  const selected = getSelection();
  return Boolean(
    output &&
    selected &&
    !selected.isCollapsed &&
    selected.rangeCount &&
    selected.getRangeAt(0).intersectsNode(output),
  );
}
