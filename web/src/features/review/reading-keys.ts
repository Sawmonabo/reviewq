/** The keys that scroll what the reader is looking at. */
export const READING_KEYS: ReadonlySet<string> = new Set([
  "ArrowUp",
  "ArrowDown",
  "PageUp",
  "PageDown",
  "Home",
  "End",
  " ",
]);
/** Controls whose keys act on themselves rather than scroll the reading. */
const INTERACTIVE_TARGETS = "button, a, input, summary, select, textarea";

/** A reading key pressed outside a control. */
export function isReadingKey(event: KeyboardEvent) {
  return (
    READING_KEYS.has(event.key) &&
    !(event.target instanceof Element && event.target.closest(INTERACTIVE_TARGETS))
  );
}
