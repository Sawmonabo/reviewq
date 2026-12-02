/**
 * Paints `ranges` under the named CSS highlight, replacing what it painted before, or removes
 * the highlight when there is nothing to paint. Returns the painted highlight; nothing when the
 * browser has no highlight support or the highlight was removed.
 */
export function setHighlight(name: string, ranges: readonly AbstractRange[], priority?: number) {
  if (!canHighlight()) return undefined;
  if (!ranges.length) {
    CSS.highlights.delete(name);
    return undefined;
  }
  const highlight = new Highlight(...ranges);
  if (priority !== undefined) highlight.priority = priority;
  CSS.highlights.set(name, highlight);
  return highlight;
}

/** Whether the browser paints CSS highlights. */
export function canHighlight() {
  return typeof CSS.highlights !== "undefined" && typeof Highlight !== "undefined";
}
