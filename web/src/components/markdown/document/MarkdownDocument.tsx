import {
  useEffect,
  useEffectEvent,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import type { ReactNode, Ref } from "react";
import type { Element, Root } from "hast";
import { Notice } from "../../Notice";
import { MarkdownTree } from "../MarkdownTree";
import { MAX_MARKDOWN_NODES } from "../parse-markdown";
import { domRange } from "../reading-range";
import { keepHeight, windowHeights } from "./heights";
import { joinRuns } from "./merge";
import type { RunPart } from "./merge";
import { placeReading, readingPoint } from "./switch";
import type { ReadingPoint } from "./switch";
import { useMarkdownWindows } from "./useMarkdownWindows";
import type { MarkdownSource } from "./useMarkdownWindows";
import { drawRun } from "./window-tree";
import type { DrawnRun, ReaderWindow } from "./window-tree";

/**
 * A find hit in a long text: `displayedStart` counts UTF-16 units of displayed text in the
 * window at `windowStart`; `displayedEnd` counts in the window at `nextWindowStart` when the
 * hit crosses its edge, else in the same window. Source bytes are absent where the service
 * could not project the window.
 */
type MarkdownHit = {
  readonly windowStart: number;
  readonly displayedStart: number;
  readonly nextWindowStart?: number | undefined;
  readonly displayedEnd: number;
  readonly matched: string;
  readonly sourceStart?: number | undefined;
  readonly sourceEnd?: number | undefined;
};
/** What a caller gets back from the reader. */
export type MarkdownDocumentHandle = {
  /** The hit's range in the drawn text, or `undefined` when it is not placed. */
  readonly place: (hit: MarkdownHit) => Range | undefined;
  /** The source byte under the top edge of the view and its inset. */
  readonly position: () => ReadingPoint | undefined;
};
type Segment =
  | { readonly kind: "formatted"; readonly start: number; readonly tree: Root }
  | { readonly kind: "source"; readonly start: number; readonly text: string };

// A merge after failed checks stops here; past it, the rest of the run shows as written.
const MAX_MERGE_BYTES = 2 * 1024 * 1024;
// The height a byte is given before any window of the text has been measured.
const DEFAULT_BYTE_HEIGHT = 0.3;
// Drawn runs kept for redraws per first window, most recent last.
const MAX_KEPT_RUNS = 4;
const kept = new WeakMap<ReaderWindow, Map<string, DrawnRun>>();

/**
 * A text past the page's limits, drawn in the windows the service cut: today's view first,
 * then the windows around the view in its place, at the same pixel. Space above and below the
 * drawn windows is padding sized from measured heights, so the scroller's thumb covers the
 * whole text.
 */
export function MarkdownDocument({
  source,
  base,
  sourceClassName,
  viewIsSource = false,
  selectionNotice,
  onRendered,
  handle,
  children,
}: {
  readonly source: MarkdownSource;
  readonly base?: string | undefined;
  // The class of the `pre` that shows a window as written: the reader's source look.
  readonly sourceClassName: string;
  // Whether today's view shows the text as written, so the switch reads bytes inside it.
  readonly viewIsSource?: boolean;
  readonly selectionNotice?: ((clear: () => void) => ReactNode) | undefined;
  readonly onRendered?: (() => void) | undefined;
  readonly handle?: Ref<MarkdownDocumentHandle> | undefined;
  // Today's view, shown until the first windows are drawn.
  readonly children: ReactNode;
}) {
  const reader = useMarkdownWindows(source);
  const start = source.kind === "transcript" ? (source.start ?? 0) : 0;
  const [anchor, setAnchor] = useState(start);
  // The starts of the drawn windows while a selection holds them.
  const [frozen, setFrozen] = useState<readonly number[]>();
  const [blocked, setBlocked] = useState(false);
  // A move the caller asked for, such as "Go": its byte goes to the top of the view once drawn.
  const [asked, setAsked] = useState(start);
  const jump = useRef<{ readonly from: number; point?: ReadingPoint }>({ from: start });
  if (asked !== start) {
    setAsked(start);
    setAnchor(start);
  }
  const root = useRef<HTMLDivElement>(null);
  const content = useRef<HTMLDivElement>(null);
  const point = useRef<ReadingPoint | undefined>(undefined);
  const rendered = useRef(false);
  const heights = windowHeights(source.key);

  const loaded = reader.windows;
  const holding = holdingIndex(loaded, anchor, reader.byteLength);
  const indexes = frozen
    ? frozen
        .map((byte) => loaded.findIndex((window) => window.start === byte))
        .filter((index) => index >= 0)
    : holding < 0
      ? []
      : drawnIndexes(loaded, holding);
  const runs = drawnRuns(loaded, indexes, loaded[holding]?.start ?? 0, (windows) =>
    keptRun(windows, reader.held, base),
  );
  const first = runs[0]?.windows[0];
  const last = runs.at(-1)?.windows.at(-1);
  const segments = segmentsOf(runs);
  const byteHeight = averageHeight(loaded, heights);
  const above = first ? spanHeight(loaded, heights, byteHeight, 0, first.start) : 0;
  const below = last ? spanHeight(loaded, heights, byteHeight, last.end, reader.byteLength) : 0;

  const askAround = useEffectEvent(() => {
    if (holding < 0) return reader.ask(anchor);
    const [low, high] = [loaded[indexes[0] ?? holding], loaded[indexes.at(-1) ?? holding]];
    if (high && high.end < reader.byteLength && !loaded.some((window) => window.start === high.end))
      reader.ask(high.end);
    else if (low && low.start > 0 && !loaded.some((window) => window.end === low.start))
      reader.ask(low.start - 1);
  });
  useEffect(() => {
    askAround();
  }, [anchor, loaded]);

  useLayoutEffect(() => {
    if (jump.current.from !== start)
      jump.current = { from: start, point: { byte: start, inset: 0 } };
  }, [start]);

  // The switch: every change of what is drawn keeps the byte under the view's top edge.
  useLayoutEffect(() => {
    const element = content.current;
    if (!element) return;
    if (segments.length) {
      const target = jump.current.point;
      if (target && first && last && first.start <= target.byte && target.byte < last.end) {
        placeReading(element, target);
        jump.current = { from: start };
      } else if (point.current) placeReading(element, point.current);
      measure(element, source.key, runs);
    }
    point.current = readingPoint(element);
    if (!segments.length) return;
    if (!rendered.current) {
      rendered.current = true;
      onRendered?.();
    }
  });

  const follow = useEffectEvent(() => {
    const element = content.current;
    if (!element) return;
    if (selected(element)) {
      setFrozen(indexes.flatMap((index) => loaded[index]?.start ?? []));
      return;
    }
    if (frozen) setFrozen(undefined);
    point.current = readingPoint(element);
    const byte = viewByte(element, { above, below, first, last, byteLength: reader.byteLength });
    if (byte === undefined) return;
    const next = holdingIndex(loaded, byte, reader.byteLength);
    if (frozen && !indexes.includes(next)) setBlocked(true);
    else if (next < 0 || next !== holding) setAnchor(byte);
  });
  useEffect(() => {
    const scroller = root.current?.closest(".timeline-viewport, .drawer-body");
    if (!scroller) return;
    const events = new AbortController();
    scroller.addEventListener("scroll", () => follow(), { passive: true, signal: events.signal });
    document.addEventListener("selectionchange", () => follow(), { signal: events.signal });
    return () => events.abort();
  }, []);

  useImperativeHandle(handle, () => ({
    place: (hit) => {
      const element = content.current;
      if (!element) return;
      const range = placeHit(element, hit);
      if (!range) setAnchor(hit.sourceStart ?? hit.windowStart);
      return range;
    },
    position: () => (content.current ? readingPoint(content.current) : undefined),
  }));

  const notice = reader.error && <Notice retry={reader.retry}>{reader.error}</Notice>;
  if (!segments.length)
    return (
      <div ref={root}>
        {source.kind === "text" && notice}
        <div ref={content}>
          <div data-byte={start} data-source={viewIsSource ? "" : undefined}>
            {children}
          </div>
        </div>
        {source.kind === "transcript" && notice}
      </div>
    );
  return (
    <div ref={root}>
      {source.kind === "text" && notice}
      <div ref={content} style={{ paddingTop: above, paddingBottom: below }}>
        {segments.map((segment) =>
          segment.kind === "formatted" ? (
            <MarkdownTree
              key={`f${segment.start}`}
              tree={edged(segment.tree, first, last, reader.byteLength)}
              blocks
            />
          ) : (
            <pre
              key={`s${segment.start}`}
              className={sourceClassName}
              data-byte={segment.start}
              data-window={segment.start}
              data-source=""
            >
              {segment.text}
            </pre>
          ),
        )}
      </div>
      {source.kind === "transcript" && notice}
      {blocked && selectionNotice?.(() => setBlocked(false))}
    </div>
  );
}

// A run drawn again only when its windows or the held definitions change. Runs are kept by
// their first window, so they go with the windows.
function keptRun(
  windows: readonly ReaderWindow[],
  held: ReadonlyMap<string, string>,
  base: string | undefined,
) {
  const first = windows[0];
  const key = `${windows.map((window) => window.start).join(",")}:${held.size}:${base ?? ""}`;
  if (!first) return drawRun(windows, held, base);
  const runs = kept.get(first) ?? new Map<string, DrawnRun>();
  kept.set(first, runs);
  const found = runs.get(key) ?? drawRun(windows, held, base);
  runs.delete(key);
  runs.set(key, found);
  for (const old of runs.keys()) {
    if (runs.size <= MAX_KEPT_RUNS) break;
    runs.delete(old);
  }
  return found;
}

// The loaded window that holds `byte`; the last one past the text's end.
function holdingIndex(windows: readonly ReaderWindow[], byte: number, length: number) {
  const at = Math.min(byte, Math.max(0, length - 1));
  return windows.findIndex(
    (window) => window.start <= at && (at < window.end || window.end === length),
  );
}

// The window that holds the view and one on each side, where they are loaded and adjoin.
function drawnIndexes(windows: readonly ReaderWindow[], holding: number): number[] {
  const indexes = [holding];
  const before = windows[holding - 1];
  const after = windows[holding + 1];
  if (before && before.end === windows[holding]?.start) indexes.unshift(holding - 1);
  if (after && after.start === windows[holding]?.end) indexes.push(holding + 1);
  return indexes;
}

/**
 * The runs drawn for `indexes`. The window above the first is parsed for its check, drawn or
 * not; a run whose end check fails takes in the next window, up to the merge bound. Past it,
 * windows show as written until a cut that is not forced passes its check. Side runs past the
 * node bound are left out.
 */
function drawnRuns(
  windows: readonly ReaderWindow[],
  indexes: readonly number[],
  view: number,
  draw: (windows: readonly ReaderWindow[]) => DrawnRun,
): DrawnRun[] {
  const low = indexes[0];
  const high = indexes.at(-1);
  if (low === undefined || high === undefined) return [];
  const above = windows[low - 1];
  let index = above && above.end === windows[low]?.start && !draw([above]).passes ? low - 1 : low;
  const runs: DrawnRun[] = [];
  let asWritten = false;
  while (index <= high) {
    const run: ReaderWindow[] = [];
    let drawn: DrawnRun | undefined;
    for (let bytes = 0; ;) {
      const window = windows[index];
      if (!window || (run.length && run.at(-1)?.end !== window.start)) break;
      run.push(window);
      bytes += window.end - window.start;
      index++;
      if (asWritten) {
        drawn = { windows: run, tree: undefined, nodes: 0, passes: true };
        const next = windows[index];
        asWritten = !!next && (next.forced || !draw([window]).passes);
        break;
      }
      drawn = draw(run);
      if (drawn.passes) break;
      if (bytes >= MAX_MERGE_BYTES) {
        asWritten = true;
        break;
      }
    }
    if (!drawn) break;
    runs.push(drawn);
  }
  let nodes = runs.reduce((total, run) => total + run.nodes, 0);
  while (nodes > MAX_MARKDOWN_NODES && runs.length > 1) {
    const holdsView = (run: DrawnRun | undefined) =>
      run?.windows.some((window) => window.start <= view && view < window.end) ?? false;
    const side = holdsView(runs.at(-1)) ? runs.shift() : runs.pop();
    nodes -= side?.nodes ?? 0;
  }
  return runs;
}

// Formatted runs joined into one tree, with a run shown as written between them.
function segmentsOf(runs: readonly DrawnRun[]): Segment[] {
  const segments: Segment[] = [];
  let parts: RunPart[] = [];
  const flush = () => {
    const start = parts[0]?.start;
    if (start !== undefined) segments.push({ kind: "formatted", start, tree: joinRuns(parts) });
    parts = [];
  };
  for (const run of runs) {
    const first = run.windows[0];
    if (!first) continue;
    if (run.tree) {
      parts.push({
        start: first.start,
        tree: run.tree,
        open: parts.length ? first.open : [],
        inline: !first.context.endsWith("\n"),
      });
      continue;
    }
    flush();
    segments.push({
      kind: "source",
      start: first.start,
      text: run.windows.map((window) => window.text).join(""),
    });
  }
  flush();
  return segments;
}

// The page's first and last block rules apply only while the text's first or last window is
// drawn: a hidden element takes the place of the edge that is not.
function edged(
  tree: Root,
  first: ReaderWindow | undefined,
  last: ReaderWindow | undefined,
  length: number,
): Root {
  const hidden: Element = {
    type: "element",
    tagName: "span",
    properties: { hidden: true },
    children: [],
  };
  return {
    ...tree,
    children: [
      ...(first && first.start > 0 ? [hidden] : []),
      ...tree.children,
      ...(last && last.end < length ? [hidden] : []),
    ],
  };
}

function averageHeight(windows: readonly ReaderWindow[], heights: ReadonlyMap<number, number>) {
  let pixels = 0;
  let bytes = 0;
  for (const window of windows) {
    const height = heights.get(window.start);
    if (height === undefined) continue;
    pixels += height;
    bytes += window.end - window.start;
  }
  return bytes ? pixels / bytes : DEFAULT_BYTE_HEIGHT;
}

// The height of bytes `from` to `to`: measured windows at their height, the rest by bytes.
function spanHeight(
  windows: readonly ReaderWindow[],
  heights: ReadonlyMap<number, number>,
  byteHeight: number,
  from: number,
  to: number,
) {
  let height = 0;
  let counted = 0;
  for (const window of windows) {
    const measured = heights.get(window.start);
    if (measured === undefined || window.start < from || window.end > to) continue;
    height += measured;
    counted += window.end - window.start;
  }
  return Math.round(height + Math.max(0, to - from - counted) * byteHeight);
}

// Keeps each drawn run's height: from the first node it adds to the first node the next adds.
function measure(element: HTMLElement, key: string, runs: readonly DrawnRun[]) {
  const marks = [...element.querySelectorAll<HTMLElement>("[data-window]")];
  const bottom =
    element.getBoundingClientRect().bottom - parseFloat(getComputedStyle(element).paddingBottom);
  const starts = new Set(runs.map((run) => run.windows[0]?.start));
  marks.forEach((mark, index) => {
    const start = Number(mark.dataset.window);
    if (!starts.has(start)) return;
    const next = marks[index + 1];
    const end = next ? next.getBoundingClientRect().top : bottom;
    keepHeight(key, start, Math.max(0, end - mark.getBoundingClientRect().top));
  });
}

// The byte at the view's top edge when that edge lies in the padding above or below the drawn
// windows; inside them, the start of the window drawn there.
function viewByte(
  element: HTMLElement,
  span: {
    readonly above: number;
    readonly below: number;
    readonly first: ReaderWindow | undefined;
    readonly last: ReaderWindow | undefined;
    readonly byteLength: number;
  },
): number | undefined {
  const scroller = element.closest(".timeline-viewport, .drawer-body");
  if (!scroller || !span.first || !span.last) return;
  const box = element.getBoundingClientRect();
  const y = scroller.getBoundingClientRect().top - box.top;
  const drawn = box.height - span.above - span.below;
  if (y < span.above)
    return Math.max(0, Math.floor((y / Math.max(1, span.above)) * span.first.start));
  if (y > span.above + drawn)
    return Math.min(
      span.byteLength - 1,
      span.last.end +
        Math.floor(
          ((y - span.above - drawn) / Math.max(1, span.below)) * (span.byteLength - span.last.end),
        ),
    );
  const marks = [...element.querySelectorAll<HTMLElement>("[data-window]")];
  const edge = box.top + y;
  const mark =
    [...marks].reverse().find((candidate) => candidate.getBoundingClientRect().top <= edge) ??
    marks[0];
  return mark ? Number(mark.dataset.window) : undefined;
}

function selected(element: HTMLElement) {
  const selection = getSelection();
  return (
    !!selection &&
    !selection.isCollapsed &&
    selection.rangeCount > 0 &&
    element.contains(selection.getRangeAt(0).commonAncestorContainer)
  );
}

// The hit's range when its window is drawn: by its displayed offsets, else by its matched text
// nearest them.
function placeHit(element: HTMLElement, hit: MarkdownHit): Range | undefined {
  const mark = element.querySelector<HTMLElement>(`[data-window="${hit.windowStart}"]`);
  if (!mark) return;
  const before = document.createRange();
  before.setStart(element, 0);
  before.setEndBefore(mark);
  const base = before.toString().length;
  const end =
    hit.nextWindowStart === undefined
      ? base + hit.displayedEnd
      : base + hit.displayedStart + hit.matched.length;
  const exact = domRange(element, {
    startUtf16: base + hit.displayedStart,
    endUtf16: end,
    ordinal: 0,
    matched: hit.matched,
    markdown: false,
  });
  if (exact) return exact;
  // The matched text's first occurrence in the hit's window, counted in the drawn text.
  const text = element.textContent ?? "";
  const found = text.indexOf(hit.matched, base);
  if (found < 0) return;
  return domRange(element, {
    startUtf16: found,
    endUtf16: found + hit.matched.length,
    ordinal: text.slice(0, found).split(hit.matched).length - 1,
    matched: hit.matched,
    markdown: true,
  });
}
