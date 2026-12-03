// Measured window heights, kept for the tab so a long text scrolled out of the mounted range
// and back keeps its height. Each text keeps at most `MAX_WINDOWS`; at most `MAX_TEXTS` texts
// are kept, the least recently used dropped first.
const MAX_WINDOWS = 4_096;
const MAX_TEXTS = 8;
const texts = new Map<string, Map<number, number>>();

/** The heights measured for the text `key`, by window start byte. */
export function windowHeights(key: string): ReadonlyMap<number, number> {
  const heights = texts.get(key) ?? new Map<number, number>();
  texts.delete(key);
  texts.set(key, heights);
  for (const old of texts.keys()) {
    if (texts.size <= MAX_TEXTS) break;
    texts.delete(old);
  }
  return heights;
}

/** Keeps the height of the window at `start` of the text `key`. */
export function keepHeight(key: string, start: number, height: number) {
  const heights = texts.get(key);
  if (!heights) return;
  heights.delete(start);
  heights.set(start, height);
  for (const old of heights.keys()) {
    if (heights.size <= MAX_WINDOWS) break;
    heights.delete(old);
  }
}
