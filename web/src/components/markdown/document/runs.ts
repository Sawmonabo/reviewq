import type { MarkdownFact } from "../../../api/generated/markdown";
import { MAX_MARKDOWN_NODES } from "../parse-markdown";
import { drawRun } from "./window-tree";
import type { DrawnRun, ReaderWindow } from "./window-tree";

/** Draws consecutive windows as one run; to `settle`, as `drawRun` settles them. */
export type Draw = (windows: readonly ReaderWindow[], settle: boolean) => DrawnRun;
/**
 * The runs of failed checks the reader has seen in one text, numbers only: each run's first
 * byte, the byte it ends at once settled, and whether its rest past the merge bound shows as
 * written.
 */
export type RunMemory = Map<number, { end: number; written: boolean }>;
/** The runs drawn for the view, and the first byte the drawing began at. */
export type DrawnRuns = { readonly runs: readonly DrawnRun[]; readonly from: number };

// A merge after failed checks parses at most this much; past it, the rest of the run shows as
// written.
const MAX_MERGE_BYTES = 2 * 1024 * 1024;
// The runs of failed checks remembered per text.
const MAX_REMEMBERED_RUNS = 4096;
// Drawn runs kept for redraws, over every text on the page: the drawn ones, their neighbours
// and a merge's tries. Each holds at most the page's node bound.
const MAX_KEPT_RUNS = 48;

/**
 * The runs drawn for `indexes`. A window whose end check passes is a run of its own. One whose
 * check fails starts a run of failed checks: the run is parsed with twice as many bytes each
 * try, at most the merge bound, and ends at the first cut between them that agrees with that
 * parse (see `settled`). When no cut in the bound agrees, the rest of the run shows as written until a cut that
 * is not forced passes its check. Drawing starts where a remembered run of failed checks that
 * holds the first window began, so scrolling through it draws what reading from the top drew;
 * else at the window above the first when its check fails. Side runs past the node bound are
 * left out.
 */
export function drawnRuns(
  windows: readonly ReaderWindow[],
  indexes: readonly number[],
  view: number,
  draw: Draw,
  memory: RunMemory,
): DrawnRuns {
  const low = indexes[0];
  const high = indexes.at(-1);
  const first = low === undefined ? undefined : windows[low];
  if (low === undefined || high === undefined || !first) return { runs: [], from: view };
  let index = low;
  let asWritten = false;
  const begun = remembered(memory, first.start);
  const at = begun && windows.findIndex((window) => window.start === begun.start);
  if (begun && at !== undefined && at >= 0 && adjoining(windows, at, low)) index = at;
  else if (begun?.written && begun.start + MAX_MERGE_BYTES <= first.start) asWritten = true;
  else {
    const above = windows[low - 1];
    if (above && above.end === first.start && !draw([above], false).passes) index = low - 1;
  }
  const from = windows[index]?.start ?? first.start;
  const runs: DrawnRun[] = [];
  let run: { start: number; written: boolean } | undefined;
  while (index <= high) {
    const window = windows[index];
    if (!window) break;
    let drawn: DrawnRun;
    if (asWritten) {
      drawn = { windows: [window], tree: undefined, nodes: 0, passes: true };
      const next = windows[index + 1];
      asWritten = !!next && (next.forced || !draw([window], false).passes);
    } else {
      drawn = draw([window], false);
      if (!drawn.passes) {
        run = { start: window.start, written: false };
        drawn = settled(windows, index, draw);
        asWritten = !drawn.passes && reachesBound(drawn);
        run.written = asWritten;
      }
    }
    index = windows.indexOf(drawn.windows.at(-1) ?? window) + 1;
    if (run && !asWritten) {
      remember(memory, run.start, { end: drawn.windows.at(-1)?.end ?? window.end, ...run });
      run = undefined;
    }
    if (drawn.windows.some((part) => part.end > first.start)) runs.push(drawn);
  }
  if (run) remember(memory, run.start, { end: windows[index - 1]?.end ?? first.end, ...run });
  let nodes = runs.reduce((total, part) => total + part.nodes, 0);
  while (nodes > MAX_MARKDOWN_NODES && runs.length > 1) {
    const holdsView = (part: DrawnRun | undefined) =>
      part?.windows.some((window) => window.start <= view && view < window.end) ?? false;
    const side = holdsView(runs.at(-1)) ? runs.shift() : runs.pop();
    nodes -= side?.nodes ?? 0;
  }
  return { runs, from };
}

/**
 * A draw that keeps the last runs it drew in `kept`, so a settled run is not parsed again
 * while it is held. A run is known by its text, its windows' starts, how it was drawn, the held
 * definitions and the late facts, so a new fact or definition draws it again.
 */
export function keptDraw(
  kept: Map<string, DrawnRun>,
  text: string,
  held: ReadonlyMap<string, string>,
  base: string | undefined,
  facts: ReadonlyMap<number, MarkdownFact> = new Map(),
): Draw {
  return (windows, settle) => {
    const starts = windows.map((window) => window.start).join(",");
    const key = `${text}:${starts}:${settle}:${held.size}:${facts.size}:${base ?? ""}`;
    const found = kept.get(key) ?? drawRun(windows, held, base, undefined, settle, facts);
    kept.delete(key);
    kept.set(key, found);
    for (const old of kept.keys()) {
      if (kept.size <= MAX_KEPT_RUNS) break;
      kept.delete(old);
    }
    return found;
  };
}

// The run starting at `index`, whose window's check failed, settled by one parse of twice as
// many bytes each try, from two windows up to the merge bound; the last try when no cut in it
// agrees. A try ends at the first window that reaches its bytes, and the run it settles holds
// every window of the try before, so the tries together parse at most four times the run's
// bytes and two windows more.
function settled(windows: readonly ReaderWindow[], index: number, draw: Draw): DrawnRun {
  const first = windows[index];
  let tried: DrawnRun | undefined;
  for (let target = 2 * Math.max(1, (first?.end ?? 0) - (first?.start ?? 0)); ; target *= 2) {
    const run: ReaderWindow[] = [];
    let bytes = 0;
    for (let at = index; bytes < Math.min(target, MAX_MERGE_BYTES); at++) {
      const window = windows[at];
      if (!window || (run.length && run.at(-1)?.end !== window.start)) break;
      run.push(window);
      bytes += window.end - window.start;
    }
    if (tried && run.length <= tried.windows.length) return tried;
    tried = draw(run, true);
    if (tried.passes || bytes >= MAX_MERGE_BYTES || bytes < target) return tried;
  }
}

// Whether a run that did not settle reached the merge bound, past which it shows as written.
function reachesBound(run: DrawnRun) {
  const first = run.windows[0];
  const last = run.windows.at(-1);
  return !!first && !!last && last.end - first.start >= MAX_MERGE_BYTES;
}

// Whether the windows from `from` to `to` are loaded one after another.
function adjoining(windows: readonly ReaderWindow[], from: number, to: number) {
  for (let at = from; at < to; at++) if (windows[at]?.end !== windows[at + 1]?.start) return false;
  return true;
}

// The remembered run that began at or before `byte` and holds it.
function remembered(memory: RunMemory, byte: number) {
  let found: { start: number; end: number; written: boolean } | undefined;
  for (const [start, run] of memory)
    if (start < byte && byte < run.end && (!found || start > found.start))
      found = { start, ...run };
  return found;
}

function remember(memory: RunMemory, start: number, run: { end: number; written: boolean }) {
  memory.delete(start);
  memory.set(start, { end: run.end, written: run.written });
  for (const old of memory.keys()) {
    if (memory.size <= MAX_REMEMBERED_RUNS) break;
    memory.delete(old);
  }
}
