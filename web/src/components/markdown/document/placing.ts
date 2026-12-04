import { domRangeFrom } from "../reading-range";
import { projectionOf } from "../projection";
import type { Projection } from "../projection";
import type { DrawnRun } from "./window-tree";

/**
 * A find hit in a long text: `displayedStart` counts UTF-16 units of displayed text in the
 * window at `windowStart`; `displayedEnd` counts in the window at `nextWindowStart` when the
 * hit crosses its edge, else in the same window. Source bytes are absent where the service
 * could not project the window.
 */
export type MarkdownHit = {
  readonly windowStart: number;
  readonly displayedStart: number;
  readonly nextWindowStart?: number | undefined;
  readonly displayedEnd: number;
  readonly matched: string;
  readonly sourceStart?: number | undefined;
  readonly sourceEnd?: number | undefined;
};
/** A reader's answer to a hit: its range, not drawn yet, or drawn and not found in it. */
export type Placed = Range | "pending" | "unplaced";

const encoder = new TextEncoder();
// Each mounted reader's element, with how it places a hit.
const placers = new WeakMap<Element, (hit: MarkdownHit) => Placed>();

/** Lets `placeIn` reach the reader drawn in `element`; the returned function lets it go. */
export function keepPlacer(element: Element, place: (hit: MarkdownHit) => Placed) {
  placers.set(element, place);
  return () => {
    placers.delete(element);
  };
}

/** Places `hit` in the reader drawn inside `scope`. */
export function placeIn(scope: Element, hit: MarkdownHit): Placed {
  const element = scope.querySelector("[data-markdown-document]");
  const place = element && placers.get(element);
  return place ? place(hit) : "pending";
}

/**
 * The hit's range in `element`, where `runs` are drawn: its displayed offsets mapped through
 * the drawn runs' projections, else its source bytes, checked against its matched text; then
 * that occurrence of the text in each run's drawn element. A hit across a cut between two runs
 * takes its start from the first and its end from the second.
 */
export function placeHit(
  element: HTMLElement,
  runs: readonly DrawnRun[],
  hit: MarkdownHit,
): Placed {
  const start = runHolding(runs, hit.windowStart);
  const endStart = hit.nextWindowStart ?? hit.windowStart;
  const end = runHolding(runs, endStart);
  if (!start || !end) return "pending";
  if (!start.run.tree || !end.run.tree) return "unplaced";
  const projection = projectionOf(start.run.tree);
  const base = windowBase(projection, start, hit.windowStart);
  let at = base === undefined ? undefined : base + hit.displayedStart;
  const shows = (from: number | undefined, text: string) =>
    from !== undefined && from >= 0 && projection.text.slice(from, from + text.length) === text;
  if (start.run === end.run) {
    if (!shows(at, hit.matched) && hit.sourceStart !== undefined)
      at = displayedAt(projection, hit.sourceStart);
    if (at === undefined || !shows(at, hit.matched)) return "unplaced";
    return rangeIn(element, start.mark, projection.text, hit.matched, at) ?? "unplaced";
  }
  // The end lies in the next run, whose first window is the one the hit ends in.
  const following = projectionOf(end.run.tree);
  let to: number | undefined = hit.displayedEnd;
  const suffix = (upTo: number | undefined) =>
    upTo === undefined ? "" : following.text.slice(0, upTo);
  if (!hit.matched.endsWith(suffix(to)) && hit.sourceEnd !== undefined)
    to = displayedAt(following, hit.sourceEnd);
  if (at === undefined || to === undefined) return "unplaced";
  const head = projection.text.slice(at);
  const tail = suffix(to);
  if (!head || !tail || !hit.matched.startsWith(head) || !hit.matched.endsWith(tail))
    return "unplaced";
  const first = rangeIn(element, start.mark, projection.text, head, at);
  const last = rangeIn(element, end.mark, following.text, tail, 0);
  if (!first || !last) return "unplaced";
  first.setEnd(last.endContainer, last.endOffset);
  return first;
}

// The drawn run holding the window at `start`, with its first window's mark.
function runHolding(runs: readonly DrawnRun[], start: number) {
  const run = runs.find((drawn) => drawn.windows.some((window) => window.start === start));
  const first = run?.windows[0];
  return run && first
    ? { run, first: first.start, mark: `[data-window="${first.start}"]` }
    : undefined;
}

// Where the window at `start` begins in its run's displayed text.
function windowBase(projection: Projection, holder: { readonly first: number }, start: number) {
  return start === holder.first
    ? 0
    : projection.runs.find((piece) => piece.byte >= start)?.displayed;
}

// The range of `text` shown at `at` in a run's displayed text `shown`, found as the same
// occurrence of it in the run's drawn element.
function rangeIn(element: HTMLElement, mark: string, shown: string, text: string, at: number) {
  const from = element.querySelector(mark);
  if (!from) return;
  let ordinal = 0;
  for (let index = shown.indexOf(text); index >= 0 && index < at; ordinal++)
    index = shown.indexOf(text, index + 1);
  return domRangeFrom(element, from, text, ordinal);
}

// The displayed offset where the source byte `byte` shows, by the projection's pieces.
function displayedAt(projection: Projection, byte: number): number | undefined {
  for (const piece of projection.runs) {
    if (byte < piece.byte) return;
    if (!piece.exact) {
      if (byte === piece.byte) return piece.displayed;
      continue;
    }
    let at = piece.byte;
    const shown = projection.text.slice(piece.displayed, piece.displayed + piece.length);
    for (let index = 0; index < shown.length; index++) {
      if (at === byte) return piece.displayed + index;
      const code = shown.codePointAt(index) ?? 0;
      at += encoder.encode(String.fromCodePoint(code)).length;
      if (code > 0xffff) index++;
    }
  }
}
