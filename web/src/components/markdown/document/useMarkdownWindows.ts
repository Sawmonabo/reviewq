import { useCallback, useEffect, useEffectEvent, useRef, useState } from "react";
import { ApiResponseError } from "../../../api/client";
import { byteLength } from "../../../api/bounded-bytes";
import type { MarkdownDefinition, MarkdownFact } from "../../../api/generated/markdown";
import { cutMarkdown } from "../../../api/markdown";
import { transcriptScan } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { describeError } from "../../../lib/presentation";
import { definitionKey, readerWindow } from "./window-tree";
import type { ReaderWindow } from "./window-tree";

/**
 * A long text the reader draws in windows: a transcript's text behind a content reference, read
 * through the transcript scan route, or a text the page holds whole, under the cut route's
 * body bound.
 */
export type MarkdownSource =
  | {
      readonly kind: "transcript";
      readonly key: string;
      readonly target: SessionAddress;
      readonly ref: string;
      readonly sha256: string;
      readonly byteLength: number;
      readonly start?: number | undefined;
      readonly renew?:
        (() => Promise<{ readonly ref: string; readonly sha256: string }>) | undefined;
    }
  | { readonly kind: "text"; readonly key: string; readonly text: string };

export type MarkdownWindows = {
  readonly windows: readonly ReaderWindow[];
  readonly byteLength: number;
  readonly held: ReadonlyMap<string, string>;
  /** The late facts the answers carried, by the byte where their block starts. */
  readonly facts: ReadonlyMap<number, MarkdownFact>;
  readonly error: string | undefined;
  /** Asks for the windows around `byte` when they are not held. At most one ask runs. */
  readonly ask: (byte: number) => void;
  /** Keeps, of a transcript's windows, only those inside bytes `from` to `to` once the next
   * answer comes; the others are asked again when the view returns. */
  readonly hold: (from: number, to: number) => void;
  readonly retry: () => void;
};

// A text in hand of at most this many bytes is one window, drawn with no ask.
const WINDOW_BYTES = 60 * 1024;

/** With `enabled` false, nothing is asked and no window comes. */
export function useMarkdownWindows(source: MarkdownSource, enabled = true): MarkdownWindows {
  const [state, setState] = useState(() => initial(source));
  const asking = useRef<AbortController | undefined>(undefined);
  const reference = useRef({ ref: "", sha256: "" });
  const last = useRef(0);
  const holding = useRef<readonly [number, number]>([0, Infinity]);
  if (state.key !== source.key) setState(initial(source));

  const ask = useCallback(
    (byte: number) => {
      last.current = byte;
      if (asking.current || held(state.windows, byte)) return;
      const controller = new AbortController();
      asking.current = controller;
      void load(source, state, reference.current, byte, controller.signal)
        .then((found) => {
          if (!controller.signal.aborted)
            setState((current) =>
              current.key === source.key
                ? merged(current, found, source.kind === "transcript" ? holding.current : undefined)
                : current,
            );
        })
        .catch((error: unknown) => {
          if (controller.signal.aborted) return;
          setState((current) => ({ ...current, error: describeError(error) }));
        })
        .finally(() => {
          if (asking.current === controller) asking.current = undefined;
        });
    },
    [source, state],
  );

  const hold = useCallback((from: number, to: number) => {
    holding.current = [from, to];
  }, []);

  // An ask starts once per text; later asks come from the reader's view.
  const begin = useEffectEvent(() => {
    if (!enabled) return;
    if (source.kind === "transcript")
      reference.current = { ref: source.ref, sha256: source.sha256 };
    ask(source.kind === "transcript" ? (source.start ?? 0) : 0);
  });
  useEffect(() => {
    begin();
    return () => {
      asking.current?.abort();
      asking.current = undefined;
    };
  }, [source.key]);

  return {
    windows: state.windows,
    byteLength: state.byteLength,
    held: state.held,
    facts: state.facts,
    error: state.error,
    ask,
    hold,
    retry: () => {
      setState((current) => ({ ...current, error: undefined }));
      ask(last.current);
    },
  };
}

type State = {
  readonly key: string;
  readonly windows: readonly ReaderWindow[];
  readonly byteLength: number;
  readonly held: ReadonlyMap<string, string>;
  readonly facts: ReadonlyMap<number, MarkdownFact>;
  readonly definitions: number;
  readonly error: string | undefined;
};
type Found = Pick<State, "windows" | "byteLength"> & {
  readonly definitions: readonly MarkdownDefinition[];
  readonly facts: readonly MarkdownFact[];
  readonly count: number;
};

function initial(source: MarkdownSource): State {
  const length = source.kind === "text" ? byteLength(source.text) : source.byteLength;
  const windows =
    source.kind === "text" && length <= WINDOW_BYTES
      ? [
          {
            start: 0,
            end: length,
            text: source.text,
            context: "",
            open: [],
            openStarts: [],
            forced: false,
            footnotes: [],
            definitions: [],
          },
        ]
      : [];
  return {
    key: source.key,
    windows,
    byteLength: length,
    held: new Map(),
    facts: new Map(),
    definitions: 0,
    error: undefined,
  };
}

function held(windows: readonly ReaderWindow[], byte: number) {
  return windows.some(
    (window) => window.start <= byte && (byte < window.end || window.end === window.start),
  );
}

async function load(
  source: MarkdownSource,
  state: State,
  reference: { ref: string; sha256: string },
  near: number,
  signal: AbortSignal,
): Promise<Found> {
  if (source.kind === "text") {
    const cuts = await cutMarkdown(source.text, signal);
    return {
      windows: cuts.windows.map((window) => readerWindow(window, source.text)),
      facts: cuts.windows.flatMap((window) => window.facts),
      byteLength: state.byteLength,
      definitions: cuts.definitions,
      count: cuts.definitions.length,
    };
  }
  for (let renewed = false; ;) {
    try {
      // An answer before the scan reaches the byte holds no windows; the scan keeps its
      // progress, so the next ask goes on from there.
      for (;;) {
        const scan = await transcriptScan(
          source.target,
          reference.ref,
          { sha256: reference.sha256, near, definitions: state.definitions },
          signal,
        );
        if (scan.windows.length || scan.complete)
          return {
            windows: scan.windows.map((window) => readerWindow(window)),
            facts: scan.windows.flatMap((window) => window.facts),
            byteLength: scan.byteLength,
            definitions: scan.definitions,
            count: scan.definitionCount,
          };
      }
    } catch (error) {
      if (
        renewed ||
        !source.renew ||
        !(error instanceof ApiResponseError) ||
        error.code !== "cursor_expired"
      )
        throw error;
      renewed = true;
      Object.assign(reference, await source.renew());
    }
  }
}

// The held windows and the answer's. With `hold`, only the held windows inside it stay.
function merged(state: State, found: Found, hold?: readonly [number, number]): State {
  const [from, to] = hold ?? [0, Infinity];
  const windows = new Map(
    state.windows
      .filter((window) => window.end > from && window.start < to)
      .map((window) => [window.start, window]),
  );
  for (const window of found.windows) windows.set(window.start, window);
  const held = new Map(state.held);
  for (const definition of found.definitions)
    held.set(definitionKey(definition.label), definition.markdown);
  // Facts are numbers about blocks, bounded by the service; a new one redraws the windows of
  // its block.
  const facts = new Map(state.facts);
  for (const fact of found.facts) facts.set(fact.start, fact);
  return {
    ...state,
    windows: [...windows.values()].sort((left, right) => left.start - right.start),
    byteLength: found.byteLength,
    held,
    facts,
    definitions: Math.max(state.definitions, found.count),
    error: undefined,
  };
}
