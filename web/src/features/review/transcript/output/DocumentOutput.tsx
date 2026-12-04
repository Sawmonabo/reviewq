import { useEffect, useEffectEvent, useRef, useState } from "react";
import type { Root } from "hast";
import { canonicalTranscriptMarkdown, transcriptDocument } from "../../../../api/transcripts";
import type { SessionAddress } from "../../../../api/transcripts";
import { MarkdownContent } from "../../../../components/markdown/MarkdownContent";
import { MarkdownDocument } from "../../../../components/markdown/document/MarkdownDocument";
import { parseMarkdown } from "../../../../components/markdown/parse-markdown";
import { Loading } from "../../../../components/Loading";
import { Notice } from "../../../../components/Notice";
import { useReadingInset } from "../../useReadingInset";
import { useResource } from "../../../../hooks/useResource";
import type { FindDocument } from "../find/destination";
import { documentDisplay, documentSource, documentTree, unavailableWindow } from "./document";
import { selectionIn } from "./selection";
import { SelectionNotice } from "./SelectionNotice";

export function DocumentOutput({
  target,
  entryId,
  generation,
  reference,
  fallback,
  prepared,
  onReadRange,
}: {
  readonly target: SessionAddress;
  readonly entryId: string;
  readonly generation: string;
  readonly reference: string;
  readonly fallback: React.ReactNode;
  readonly prepared?: FindDocument | undefined;
  readonly onReadRange?: ((element: HTMLElement) => boolean) | undefined;
}) {
  const [position, setPosition] = useState<{ byteOffset: number; sha256?: string }>({
    byteOffset: prepared?.window.byteStart ?? 0,
    ...(prepared ? { sha256: prepared.window.sha256 } : {}),
  });
  const [showSource, setShowSource] = useState(false);
  const [blocked, setBlocked] = useState(false);
  const [jump, setJump] = useState("");
  // The text whose windows are drawn in place of today's pages.
  const [drawnText, setDrawnText] = useState<string>();
  const output = useRef<HTMLDivElement>(null);
  const wanted = useRef(position.byteOffset);
  const composed = useRef<{ sha256: string; tree: Root | undefined } | undefined>(
    prepared?.whole ? { sha256: prepared.window.sha256, tree: prepared.tree } : undefined,
  );
  const range = useResource(
    `document:${target.runId}:${target.sessionKey}:${generation}:${reference}:${position.byteOffset}`,
    async (signal) => {
      try {
        if (prepared && position.byteOffset === prepared.window.byteStart) {
          return { data: foundWindow(prepared), cursor: "" };
        }
        const { data, cursor } = await transcriptDocument(
          target,
          entryId,
          generation,
          reference,
          position,
          signal,
        );
        if (data.result.state === "ready" && data.byteLength <= 65_536 && data.nextByte !== null)
          return { data: null, cursor };
        const source = documentSource(data);
        let tree = documentTree(data, source);
        let formatUnavailable = false;
        let whole = false;
        if (data.result.state === "source" && data.result.canonical && data.nextByte !== null) {
          if (composed.current?.sha256 !== data.sha256) {
            try {
              const complete = await canonicalTranscriptMarkdown(
                target,
                reference,
                data,
                AbortSignal.any([signal, AbortSignal.timeout(5_000)]),
              );
              signal.throwIfAborted();
              composed.current = { sha256: data.sha256, tree: parseMarkdown(complete) };
            } catch {
              signal.throwIfAborted();
              formatUnavailable = true;
            }
          }
          if (composed.current?.sha256 === data.sha256 && composed.current.tree) {
            tree = composed.current.tree;
            whole = true;
          }
        } else if (composed.current?.sha256 === data.sha256 && composed.current.tree) {
          // The last source page has no forward cursor but still belongs to the same document.
          tree = composed.current.tree;
          whole = true;
        }
        return {
          data: readWindow(data, source, tree, whole, formatUnavailable),
          cursor,
        };
      } catch (error) {
        signal.throwIfAborted();
        if (position.sha256 === undefined && unavailableWindow(error))
          return { data: null, cursor: "" };
        throw error;
      }
    },
  );
  const [shown, setShown] = useState(() => (prepared ? foundWindow(prepared) : range.data));
  const [openedFind, setOpenedFind] = useState(prepared);
  if (openedFind !== prepared) {
    setOpenedFind(prepared);
    if (prepared && (position.byteOffset !== prepared.window.byteStart || showSource)) {
      setPosition({ byteOffset: prepared.window.byteStart, sha256: prepared.window.sha256 });
      setShown(foundWindow(prepared));
      setShowSource(false);
    }
  }
  const remember = useReadingInset(output, shown);
  const holdReading = useEffectEvent((element: HTMLElement | null, expanded: boolean) => {
    if (element && expanded && onReadRange?.(element)) return;
    remember(element);
  });
  useEffect(() => {
    const next = range.data;
    if (next === undefined || next === shown) return;
    const events = new AbortController();
    function commit() {
      if (
        events.signal.aborted ||
        wanted.current !== position.byteOffset ||
        selectionIn(output.current)
      )
        return;
      const active = document.activeElement;
      if (active && active !== output.current && output.current?.contains(active)) return;
      if (next) holdReading(output.current, next.table !== undefined || next.whole);
      setShown(next);
    }
    document.addEventListener("selectionchange", commit, { signal: events.signal });
    document.addEventListener("focusin", commit, { signal: events.signal });
    document.addEventListener("focusout", () => queueMicrotask(commit), { signal: events.signal });
    commit();
    return () => events.abort();
  }, [position.byteOffset, range.data, shown]);
  if (shown === null) return fallback;
  const data = shown?.range;

  function preserveSelection() {
    const selected = selectionIn(output.current);
    setBlocked(selected);
    return !selected;
  }

  function move(offset: number) {
    if (!data || !preserveSelection()) return;
    wanted.current = offset;
    output.current?.focus({ preventScroll: true });
    setPosition({ byteOffset: offset, sha256: data.sha256 });
  }

  // Past the page's limits a source or table page becomes the text in windows the service cut.
  const textKey = data && `${target.runId}:${target.sessionKey}:${reference}:${data.sha256}`;
  // Read source keeps the windows, shown as written, once they are drawn.
  const windowed =
    !!data &&
    (!showSource || drawnText === textKey) &&
    !shown.whole &&
    // A canonical page whose whole text did not come in time keeps today's page and notice.
    !shown.formatUnavailable &&
    (shown.table !== undefined || shown.sourceOnly) &&
    !(data.byteStart === 0 && data.byteEnd === data.byteLength);
  const drawn = windowed && drawnText === textKey;
  const pageControls = (!shown?.whole || showSource) && !drawn;
  const navigation = data && (
    <div className="actions output-navigation" aria-busy={range.pending}>
      {shown?.table && !drawn && (
        <span className="meta">
          Rows {shown.table.first + 1}–{shown.table.first + shown.table.count} of{" "}
          {shown.table.total}
        </span>
      )}
      {pageControls && data.previousByte !== null && (
        <>
          <button type="button" className="quiet-button" onClick={() => move(0)}>
            Start of output
          </button>
          <button type="button" className="quiet-button" onClick={() => move(data.previousByte!)}>
            Earlier output
          </button>
        </>
      )}
      {!drawn &&
        data.tableStart != null &&
        data.tableStart >= data.byteEnd &&
        data.tableStart !== data.nextByte && (
          <button type="button" className="quiet-button" onClick={() => move(data.tableStart!)}>
            Read table rows
          </button>
        )}
      {pageControls && data.nextByte !== null && (
        <button type="button" className="quiet-button" onClick={() => move(data.nextByte!)}>
          More output
        </button>
      )}
      {(shown?.tree || drawn) && (
        <button
          type="button"
          className="quiet-button"
          aria-pressed={showSource}
          onClick={() => {
            if (preserveSelection()) setShowSource(!showSource);
          }}
        >
          {showSource ? "Read formatted output" : "Read source"}
        </button>
      )}
      {(pageControls || drawn) && (data.previousByte !== null || data.nextByte !== null) && (
        <form
          className="actions"
          onSubmit={(event) => {
            event.preventDefault();
            const offset = Number(jump);
            if (jump && Number.isSafeInteger(offset) && offset >= 0 && offset <= data.byteLength)
              move(offset);
          }}
        >
          <label>
            Source byte
            <input
              type="number"
              min={0}
              max={data.byteLength}
              value={jump}
              onChange={(event) => setJump(event.currentTarget.value)}
            />
          </label>
          <button type="submit" className="quiet-button">
            Go
          </button>
        </form>
      )}
    </div>
  );
  return (
    <div className="output-reader stack">
      {shown?.table && navigation}
      <div
        ref={output}
        tabIndex={-1}
        aria-label="Output"
        data-find-body={
          prepared &&
          (prepared.hit
            ? data?.sha256 === prepared.window.sha256
            : !showSource && data?.byteStart === prepared.window.byteStart)
            ? ""
            : undefined
        }
      >
        {!shown && range.pending && <Loading label="Reading output…" />}
        {range.error && <Notice retry={range.retry}>{range.error}</Notice>}
        {shown?.formatUnavailable && (
          <Notice retry={range.retry}>Formatted output is unavailable.</Notice>
        )}
        {shown && windowed && data && textKey ? (
          <MarkdownDocument
            source={{
              kind: "transcript",
              key: textKey,
              target,
              ref: reference,
              sha256: data.sha256,
              byteLength: data.byteLength,
              start: data.byteStart,
            }}
            sourceClassName="tool-output-line"
            viewIsSource={shown.table === undefined}
            selectionNotice={(clear) => <SelectionNotice onClear={clear} />}
            onRendered={() => setDrawnText(textKey)}
            onUnplaced={() => setShowSource(true)}
            written={showSource}
          >
            {shown.tree ? (
              <MarkdownContent tree={shown.tree} display={shown.display} />
            ) : (
              <pre className="tool-output-line" aria-label="Output text">
                {shown.source}
              </pre>
            )}
          </MarkdownDocument>
        ) : (
          shown &&
          (!showSource && shown.tree ? (
            <MarkdownContent tree={shown.tree} display={shown.display} />
          ) : !showSource &&
            shown.sourceOnly &&
            data &&
            data.byteStart === 0 &&
            data.byteEnd === data.byteLength ? (
            <MarkdownContent source={shown.source} formattingLimit />
          ) : (
            <pre className="tool-output-line" aria-label="Output text">
              {shown.source}
            </pre>
          ))
        )}
      </div>
      {!shown?.table && navigation}
      {blocked && <SelectionNotice onClear={() => setBlocked(false)} />}
    </div>
  );
}

function foundWindow({ window, tree, source, whole }: FindDocument) {
  return readWindow(window, source, tree, whole, false);
}

function readWindow(
  window: FindDocument["window"],
  source: string,
  tree: Root | undefined,
  whole: boolean,
  formatUnavailable: boolean,
) {
  const { result, ...range } = window;
  return {
    range,
    source,
    display: documentDisplay(window),
    tree,
    whole,
    formatUnavailable,
    sourceOnly: result.state === "source",
    table:
      result.state === "table"
        ? { first: result.page.firstRow, count: result.page.rowCount, total: result.page.totalRows }
        : undefined,
  };
}
