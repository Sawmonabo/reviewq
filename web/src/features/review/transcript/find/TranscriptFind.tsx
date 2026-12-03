import { useEffect, useEffectEvent, useReducer, useRef } from "react";
import type { RefObject } from "react";
import { ApiResponseError } from "../../../../api/client";
import type {
  TranscriptSearchHit,
  TranscriptSearchPage,
} from "../../../../api/generated/transcripts";
import { transcriptSearch } from "../../../../api/transcripts";
import type { SessionAddress } from "../../../../api/transcripts";
import { Icon } from "../../../../components/Icon";
import { describeError } from "../../../../lib/presentation";
import { onReaderInput } from "../reader-input";
import { readUntilHits } from "../../skip-empty-pages";
import { clearOccurrence, holdOccurrence, prepareDestination } from "./destination";
import type { PreparedDestination } from "./destination";
import "./find.css";

type Props = {
  readonly target: SessionAddress;
  readonly viewport: RefObject<HTMLDivElement | null>;
  readonly onOpen: () => void;
  readonly onClose: () => void;
  readonly onChoose: (destination: PreparedDestination) => boolean;
  readonly onReveal: () => void;
  readonly onRelease: () => void;
};
type ResultPage = Omit<TranscriptSearchPage, "hits"> & {
  readonly hits: readonly TranscriptSearchHit[];
};
/** The Find panel: what is asked, the page of matches shown, and the chosen one. */
type FindState = {
  readonly open: boolean;
  readonly query: string;
  readonly page: ResultPage | undefined;
  readonly active: TranscriptSearchHit | undefined;
  readonly pending: boolean;
  readonly partial: boolean;
  readonly notice: string | undefined;
  readonly reload: number;
};
type FindMove =
  | { readonly type: "opened" }
  | { readonly type: "closed" }
  | { readonly type: "queryChanged"; readonly query: string }
  | { readonly type: "pageRead"; readonly page: ResultPage }
  | { readonly type: "pageStepped"; readonly page: ResultPage }
  | { readonly type: "partialFound" }
  | { readonly type: "hitChosen"; readonly hit: TranscriptSearchHit }
  | { readonly type: "noticeChanged"; readonly notice: string | undefined }
  | { readonly type: "readFailed"; readonly notice: string }
  | { readonly type: "reloaded" };

const CLOSED: FindState = {
  open: false,
  query: "",
  page: undefined,
  active: undefined,
  pending: false,
  partial: false,
  notice: undefined,
  reload: 0,
};

export function TranscriptFind({
  target,
  viewport,
  onOpen,
  onClose,
  onChoose,
  onReveal,
  onRelease,
}: Props) {
  const { runId, sessionKey } = target;
  const root = useRef<HTMLDivElement>(null);
  const invoker = useRef<HTMLElement | null>(null);
  const invokedByButton = useRef(false);
  const input = useRef<HTMLInputElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const reads = useRef<AbortController | undefined>(undefined);
  const jumps = useRef<AbortController | undefined>(undefined);
  const [find, dispatch] = useReducer(findMove, CLOSED);
  const { open, query, page, active, pending, partial, notice, reload } = find;

  function show(from: HTMLElement | null) {
    if (open) {
      input.current?.focus({ preventScroll: true });
      return;
    }
    invoker.current = from;
    invokedByButton.current = from === button.current;
    onOpen();
    dispatch({ type: "opened" });
  }

  function close() {
    reads.current?.abort();
    jumps.current?.abort();
    clearOccurrence();
    onRelease();
    onClose();
    dispatch({ type: "closed" });
    requestAnimationFrame(() => {
      const target =
        invokedByButton.current && button.current
          ? button.current
          : invoker.current?.isConnected
            ? invoker.current
            : viewport.current;
      target?.focus({ preventScroll: true });
    });
  }

  useEffect(() => {
    if (open) input.current?.focus({ preventScroll: true });
  }, [open]);

  const showFrom = useEffectEvent(show);

  useEffect(() => {
    const host = viewport.current?.closest(".transcript-shell");
    function shortcut(event: Event) {
      if (
        !(event instanceof KeyboardEvent) ||
        event.defaultPrevented ||
        event.key.toLowerCase() !== "f" ||
        !(event.ctrlKey || event.metaKey) ||
        event.altKey
      )
        return;
      const from = event.target instanceof HTMLElement ? event.target : null;
      if (
        event.target instanceof Element &&
        event.target.closest(".mermaid-figure, textarea, [contenteditable=true]")
      )
        return;
      if (!root.current?.contains(from) && !viewport.current?.contains(from)) return;
      event.preventDefault();
      showFrom(from);
    }
    host?.addEventListener("keydown", shortcut);
    return () => host?.removeEventListener("keydown", shortcut);
  }, [viewport]);

  useEffect(() => {
    const view = viewport.current;
    if (!view) return;
    return onReaderInput(view, () => {
      jumps.current?.abort();
      onRelease();
    });
  }, [viewport, onRelease]);

  useEffect(() => {
    if (!open || !query) return;
    const request = new AbortController();
    reads.current = request;
    const timer = window.setTimeout(() => {
      void readMatches({ runId, sessionKey }, query, false, undefined, request.signal).then(
        (result) => {
          if (request.signal.aborted) return;
          dispatch({ type: "pageRead", page: result });
        },
        (failure: unknown) => {
          if (request.signal.aborted) return;
          dispatch({ type: "readFailed", notice: describeError(failure) });
        },
      );
    }, 60);
    return () => {
      window.clearTimeout(timer);
      request.abort();
    };
  }, [runId, sessionKey, open, query, reload]);

  useEffect(
    () => () => {
      reads.current?.abort();
      jumps.current?.abort();
      clearOccurrence();
    },
    [],
  );

  function refine(value: string) {
    reads.current?.abort();
    jumps.current?.abort();
    clearOccurrence();
    onRelease();
    dispatch({ type: "queryChanged", query: value });
  }

  async function choose(hit: TranscriptSearchHit, request: AbortController) {
    const destination = await prepareDestination(target, hit, request.signal);
    request.signal.throwIfAborted();
    if (!onChoose(destination)) {
      dispatch({
        type: "noticeChanged",
        notice: "Clear the active selection before opening another occurrence.",
      });
      return;
    }
    dispatch({ type: "hitChosen", hit });
    const view = viewport.current;
    if (view)
      holdOccurrence(
        view,
        destination.rowId,
        destination.output.destination,
        request.signal,
        onReveal,
        () =>
          dispatch({ type: "noticeChanged", notice: "The occurrence could not be highlighted." }),
      );
  }

  async function select(hit: TranscriptSearchHit) {
    jumps.current?.abort();
    const request = new AbortController();
    jumps.current = request;
    dispatch({ type: "noticeChanged", notice: undefined });
    try {
      await choose(hit, request);
    } catch (failure) {
      if (!request.signal.aborted)
        dispatch({ type: "noticeChanged", notice: describeError(failure) });
    }
  }

  async function step(reverse: boolean) {
    if (!page || !query) return;
    const shown = page.hits;
    const current = active ? shown.findIndex((hit) => hit.hit === active.hit) : -1;
    const next = shown[current + (reverse ? -1 : 1)];
    if (next && (current >= 0 || !reverse)) {
      await select(next);
      return;
    }
    jumps.current?.abort();
    const request = new AbortController();
    jumps.current = request;
    dispatch({ type: "noticeChanged", notice: undefined });
    try {
      const cursor = active ? (reverse ? active.beforeCursor : active.afterCursor) : undefined;
      let result = await readMatches(target, query, reverse, cursor, request.signal);
      request.signal.throwIfAborted();
      if (result.availability === "partial") dispatch({ type: "partialFound" });
      if (cursor && !result.hits.length && !result.nextCursor) {
        result = await readMatches(target, query, reverse, undefined, request.signal);
      }
      request.signal.throwIfAborted();
      if (result.availability === "partial") dispatch({ type: "partialFound" });
      if (result.hits.length) {
        const hit = result.hits[0];
        dispatch({
          type: "pageStepped",
          page: reverse ? { ...result, hits: [...result.hits].reverse() } : result,
        });
        if (hit) await choose(hit, request);
      }
    } catch (failure) {
      if (!request.signal.aborted)
        dispatch({ type: "noticeChanged", notice: describeError(failure) });
    }
  }

  return (
    <div
      ref={root}
      className="transcript-find"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || !open) return;
        event.preventDefault();
        event.stopPropagation();
        close();
      }}
    >
      {!open ? (
        <button
          ref={button}
          type="button"
          className="quiet-button"
          aria-label="Find in conversation"
          onClick={() => show(button.current)}
        >
          <Icon name="search" />
        </button>
      ) : (
        <div className="transcript-find-panel surface-card">
          <div className="transcript-find-controls">
            <input
              ref={input}
              type="search"
              aria-label="Search conversation"
              placeholder="Find in conversation"
              value={query}
              maxLength={256}
              onChange={(event) => refine(event.currentTarget.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter") {
                  event.preventDefault();
                  void step(event.shiftKey);
                }
              }}
            />
            <button
              type="button"
              className="quiet-button"
              aria-label="Previous occurrence"
              disabled={!page?.hits.length}
              onClick={() => void step(true)}
            >
              <Icon name="chevronLeft" />
            </button>
            <button
              type="button"
              className="quiet-button"
              aria-label="Next occurrence"
              disabled={!page?.hits.length}
              onClick={() => void step(false)}
            >
              <Icon name="chevronRight" />
            </button>
            <button
              type="button"
              className="quiet-button"
              aria-label="Close conversation Find"
              onClick={close}
            >
              <Icon name="close" />
            </button>
          </div>
          {query && (notice || pending || partial || !page?.hits.length) && (
            <p className="meta transcript-find-status" role="status">
              {notice ??
                (pending
                  ? "Finding matches…"
                  : partial
                    ? "Some conversation text could not be searched."
                    : page?.availability === "unavailable"
                      ? "This conversation cannot be searched."
                      : "No matches.")}
              {notice && (
                <button
                  type="button"
                  className="quiet-button"
                  onClick={() => dispatch({ type: "reloaded" })}
                >
                  Retry Find
                </button>
              )}
            </p>
          )}
          {!active && page?.hits.length ? (
            <div className="transcript-find-results" aria-label="Conversation matches">
              {page.hits.map((hit) => (
                <button
                  type="button"
                  className="quiet-button"
                  key={hit.hit}
                  onClick={() => void select(hit)}
                >
                  {hit.before}
                  <mark>{hit.matched}</mark>
                  {hit.after}
                </button>
              ))}
            </div>
          ) : null}
        </div>
      )}
    </div>
  );
}

function findMove(state: FindState, move: FindMove): FindState {
  switch (move.type) {
    case "opened":
      return { ...state, open: true };
    case "closed":
      return {
        ...state,
        open: false,
        query: "",
        page: undefined,
        active: undefined,
        notice: undefined,
        pending: false,
        partial: false,
      };
    case "queryChanged":
      return {
        ...state,
        notice: undefined,
        active: undefined,
        page: undefined,
        pending: Boolean(move.query),
        partial: false,
        query: move.query,
      };
    case "pageRead":
      return {
        ...state,
        page: move.page,
        partial: state.partial || move.page.availability === "partial",
        pending: false,
      };
    case "pageStepped":
      return { ...state, page: move.page };
    case "partialFound":
      return { ...state, partial: true };
    case "hitChosen":
      return { ...state, active: move.hit };
    case "noticeChanged":
      return { ...state, notice: move.notice };
    case "readFailed":
      return { ...state, notice: move.notice, pending: false };
    case "reloaded":
      return { ...state, notice: undefined, pending: true, reload: state.reload + 1 };
  }
}

async function readMatches(
  target: SessionAddress,
  query: string,
  reverse: boolean,
  start: string | undefined,
  signal: AbortSignal,
) {
  let partial = false;
  const page = await readUntilHits({
    first: start,
    read: (cursor) =>
      searchWithRetry(target, { q: query, reverse, ...(cursor ? { cursor } : {}) }, signal),
    hasHits: (read) => read.hits.length > 0,
    nextCursor: (read) => read.nextCursor,
    onPage: (read, cursor) => {
      partial ||= read.availability === "partial";
      if (!read.hits.length && read.nextCursor && read.nextCursor === cursor)
        throw new Error("Conversation Find received a repeated page.");
    },
  });
  return partial ? { ...page, availability: "partial" as const } : page;
}

async function searchWithRetry(
  target: SessionAddress,
  parameters: Parameters<typeof transcriptSearch>[1],
  signal: AbortSignal,
) {
  for (const delay of [70, 150, 300, 600, 1200]) {
    try {
      return await transcriptSearch(target, parameters, signal);
    } catch (error) {
      if (!(error instanceof ApiResponseError) || !error.retryable || error.code !== "busy")
        throw error;
      signal.throwIfAborted();
      await new Promise<void>((resolve, reject) => {
        const timer = window.setTimeout(() => {
          signal.removeEventListener("abort", cancel);
          resolve();
        }, delay);
        function cancel() {
          window.clearTimeout(timer);
          reject(new DOMException("Aborted", "AbortError"));
        }
        signal.addEventListener("abort", cancel, { once: true });
      });
    }
  }
  return transcriptSearch(target, parameters, signal);
}
