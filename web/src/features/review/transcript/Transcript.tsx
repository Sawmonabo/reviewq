import type { defaultRangeExtractor } from "@tanstack/react-virtual";
import {
  useCallback,
  useDeferredValue,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ProviderId } from "../../../api/generated/ids";
import type { MessageHistoryItem } from "../../../api/generated/sessions";
import type { SessionAddress } from "../../../api/transcripts";
import { Empty } from "../../../components/Empty";
import { Loading } from "../../../components/Loading";
import { Notice } from "../../../components/Notice";
import { agentShortLabel, providers } from "../../../api/providers";
import { TranscriptFind } from "./find/TranscriptFind";
import type { FoundOutput, PreparedDestination } from "./find/destination";
import {
  entriesIn,
  historyBookmark,
  readBookmark,
  rememberBookmark,
  sameBookmark,
  visibleAnchor,
  type ReadingAnchor,
  type TimelineBookmark,
} from "./timeline-window";
import { PromptNavigator } from "./PromptNavigator";
import { SelectionControls } from "./SelectionControls";
import { TimelineRow } from "./TimelineRow";
import { TranscriptJumpControls } from "./TranscriptJumpControls";
import { TranscriptStatus } from "./TranscriptStatus";
import { openKey, toolCatalog } from "./tool-activity";
import type { ReadTarget, ToolRun } from "./tool-activity";
import {
  historyId,
  isPinnedRow,
  openToolRun,
  promptRanks,
  transcriptRangeIndexes,
  readingIndex,
  timelineRows,
  toggleKey,
  type VisibleRow,
} from "./timeline-rows";
import { useExtraParts } from "./useExtraParts";
import { useInlineProse } from "./useInlineProse";
import { useScrollGestures } from "./useScrollGestures";
import { SCROLL_IDLE_MS, useScrollIdle } from "./useScrollIdle";
import { useTimelineList } from "./useTimelineList";
import { useTranscript } from "./useTranscript";
import { useTranscriptSelection } from "./useTranscriptSelection";
import { useQuestionJump } from "./questions/useQuestionJump";
import type { Questions } from "./questions/useQuestions";

type Props = {
  readonly target: SessionAddress;
  readonly provider: ProviderId;
  readonly child: boolean;
  readonly messages: readonly MessageHistoryItem[];
  readonly working: boolean;
  readonly questions: Questions;
};
type Position = ReadingAnchor & {
  readonly reopenPages?: number;
  readonly jump?: boolean;
  readonly adjacent?: "read" | "adjusting";
};
/**
 * Where the reader is held across timers and frames. Each field is written and then compared
 * with the live value after a timer or a frame, so it lives in one ref, not in state.
 */
type TranscriptScroll = {
  anchor: Position | undefined;
  scrollIntent: "head" | "tail" | "scrollbar" | undefined;
  requestedLatest: boolean;
  activeLatest: boolean;
};
type OutputSelection = { readonly rowId: string; readonly reference: string };

const MAX_REOPEN_PAGES = 4;

export function Transcript({ target, provider, child, messages, working, questions }: Props) {
  const providerName = agentShortLabel(provider);
  const receiptFirst =
    providers().agentFor(provider)?.capabilities.deliveredMessages === "receipt_first";
  const bookmark = `history.${target.runId}.${target.sessionKey}`;
  const [saved] = useState(() => readBookmark(bookmark));
  const [following, setFollowing] = useState(saved?.following ?? true);
  const followBeforeFind = useRef<boolean | undefined>(undefined);
  const viewport = useRef<HTMLDivElement>(null);
  const questionJump = useQuestionJump(target, viewport, questions.nonblocking);
  const { pinned, selectedText, focusedDiagram, isDiagramVisible, clear } =
    useTranscriptSelection(viewport);
  const [groupKeys, setGroupKeys] = useState<ReadonlySet<string>>(() => new Set());
  const [actionNotice, setActionNotice] = useState<string>();
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(
    () =>
      new Set(
        saved && !saved.following && saved.callId ? [openKey(saved.entryId, saved.callId)] : [],
      ),
  );
  const [expandedRuns, setExpandedRuns] = useState<ReadonlyMap<string, boolean>>(
    () =>
      new Map(
        saved && !saved.following && saved.toolEntry !== false ? [[saved.entryId, true]] : [],
      ),
  );
  const [expandedReads, setExpandedReads] = useState<ReadonlySet<string>>(
    () => new Set(saved && !saved.following && saved.toolEntry !== false ? [saved.entryId] : []),
  );
  const [output, setOutput] = useState<OutputSelection>();
  const [readingOutput, setReadingOutput] = useState<string>();
  const [foundOutput, setFoundOutput] = useState<{
    readonly rowId: string;
    readonly value: FoundOutput;
  }>();
  const [findAnchorEntry, setFindAnchorEntry] = useState<string>();
  const releaseFindAnchor = useCallback(() => setFindAnchorEntry(undefined), []);
  const scroll = useRef<TranscriptScroll>({
    anchor:
      saved && !saved.following
        ? {
            id: saved.entryId,
            ...(saved.rowId ? { rowId: saved.rowId } : {}),
            offset: saved.offset,
            toolEntry: saved.toolEntry ?? true,
            reopenPages: 0,
          }
        : undefined,
    scrollIntent: undefined,
    requestedLatest: false,
    activeLatest: false,
  });
  const scrollbarTop = useRef<number | undefined>(undefined);
  const pageLead = useRef(160);
  const scrollGestures = useScrollGestures(scroll, gesture, latest);
  const readingPosition = useRef<TimelineBookmark | undefined>(undefined);
  const written = useRef(saved);
  const toolFocus = useRef<ReadTarget | undefined>(undefined);
  const renderedRows = useRef<readonly VisibleRow[]>([]);

  const transcript = useTranscript(
    target,
    bookmark,
    following,
    pinned,
    focusedDiagram,
    isDiagramVisible,
    (position, wanted, extend) => {
      // Keep mounted group controls across a prepend or append that extends their item span.
      setGroupKeys(
        new Set(
          extend
            ? renderedRows.current
                .filter((row) => row.kind === "tool-run" || row.kind === "read-pack")
                .map((row) => row.id)
            : [],
        ),
      );
      if (position === "around" && wanted) {
        if (wanted.locator || scroll.current.anchor?.id !== wanted.entryId)
          scroll.current.anchor = {
            id: wanted.entryId,
            ...(wanted.rowId ? { rowId: wanted.rowId } : {}),
            offset: wanted.locator ? 24 : 0,
            reopenPages: 0,
            jump: true,
          };
      } else if (focusedDiagram && (position === "latest" || position === "newer")) {
        const host = viewport.current;
        const row = host?.querySelector(`[data-transcript-item="${CSS.escape(focusedDiagram)}"]`);
        if (host && row)
          scroll.current.anchor = {
            id: focusedDiagram,
            offset: row.getBoundingClientRect().top - host.getBoundingClientRect().top,
            toolEntry: true,
            adjacent: "read",
          };
      } else if (
        position !== "latest" &&
        !following &&
        scroll.current.anchor?.reopenPages === undefined
      ) {
        const reading = visibleAnchor(viewport.current);
        scroll.current.anchor = reading && (extend ? { ...reading, adjacent: "read" } : reading);
      }
    },
  );
  const {
    extraParts,
    moreParts,
    open: openExtraParts,
  } = useExtraParts(target, transcript.generation, pinned, setActionNotice);
  const historyEntries = useMemo(() => entriesIn(transcript.pages), [transcript.pages]);
  const showWorking = working && Boolean(transcript.generation) && !transcript.newer;
  const knownTools = useMemo(() => toolCatalog(historyEntries), [historyEntries]);
  const canonical = useMemo(
    () => new Set(historyEntries.map((item) => item.entryId)),
    [historyEntries],
  );
  const streamed = useDeferredValue(transcript.live);
  const inProgress =
    streamed && streamed.entryId === transcript.live?.entryId && !canonical.has(streamed.entryId)
      ? streamed
      : undefined;
  const entries: VisibleRow[] = useMemo(() => {
    const rows = timelineRows(
      historyEntries,
      knownTools,
      expandedRuns,
      expandedReads,
      expanded,
      transcript.generation ? messages : [],
      receiptFirst,
      transcript.older,
      transcript.newer,
      Boolean(inProgress),
      groupKeys,
    );
    if (!transcript.newer && inProgress)
      rows.push({ kind: "live", id: inProgress.entryId, provisional: inProgress });
    return rows;
  }, [
    expanded,
    expandedReads,
    expandedRuns,
    groupKeys,
    transcript.generation,
    transcript.newer,
    transcript.older,
    historyEntries,
    inProgress,
    knownTools,
    messages,
    receiptFirst,
  ]);
  useLayoutEffect(() => {
    renderedRows.current = entries;
  }, [entries]);

  const rangeExtractor = useCallback(
    (range: Parameters<typeof defaultRangeExtractor>[0]) =>
      transcriptRangeIndexes(range, entries, pinned, scroll.current.anchor, findAnchorEntry),
    [entries, pinned, findAnchorEntry],
  );

  const alignEnd = !child && !transcript.newer && (entries.length > 0 || showWorking);
  const fillCursor =
    alignEnd &&
    following &&
    !pinned.size &&
    !transcript.loading &&
    !transcript.waiting &&
    !transcript.error
      ? (transcript.pages[0]?.nextCursor ?? undefined)
      : undefined;
  const { list, windowHeight, contentHeight } = useTimelineList({
    viewport,
    entries,
    rangeExtractor,
    anchorToStart: Boolean(focusedDiagram || (output && readingOutput === output.reference)),
    older: transcript.older,
    newer: transcript.newer,
    readingBelowPreview: (row) => !following && !scroll.current.anchor && !isPinnedRow(row, pinned),
    fillCursor,
    onFill: () => {
      if (scroll.current.anchor || scroll.current.scrollIntent) return false;
      void transcript.load("older", undefined, "prefill");
      return true;
    },
  });

  const prompts = useMemo(() => promptRanks(entries), [entries]);
  const virtualRows = list.getVirtualItems();
  const windowTop = following
    ? Math.max(0, contentHeight - windowHeight)
    : (list.scrollOffset ?? 0);
  const nearby = windowHeight
    ? virtualRows
        .filter((item) => item.end > windowTop - 120 && item.start < windowTop + windowHeight + 120)
        .flatMap((item) => {
          const row = entries[item.index];
          return row?.kind === "native" && row.entry ? [row.entry] : [];
        })
    : [];
  const prose = useInlineProse(
    target,
    transcript.generation,
    following ? nearby.reverse() : nearby,
    selectedText || (pinned.size > 0 && !focusedDiagram),
    output?.reference,
  );

  const extendReopen = useEffectEvent((position: Position, direction: "older" | "newer") => {
    if (
      position.reopenPages === undefined ||
      position.reopenPages >= MAX_REOPEN_PAGES ||
      transcript.loading ||
      !transcript[direction]
    )
      return;
    scroll.current.anchor = { ...position, reopenPages: position.reopenPages + 1 };
    void transcript.load(direction);
  });

  useLayoutEffect(() => {
    if (!entries.length) return;
    const state = scroll.current;
    if (state.requestedLatest || (following && !state.anchor && !selectedText && !focusedDiagram)) {
      list.scrollToEnd();
      state.requestedLatest = false;
      state.anchor = undefined;
    } else if (state.anchor) {
      const saved = state.anchor;
      const focus = toolFocus.current?.entryId === saved.id ? toolFocus.current : undefined;
      const exactEntry = Boolean(saved.rowId || focus || saved.toolEntry);
      const index = readingIndex(entries, saved, exactEntry);
      const targetRow = entries[index];
      const container = viewport.current;
      if (saved.adjacent) {
        // A page can remove the head button or insert children between a group header
        // and a focused tool. Correct only the inset the keyed virtualizer didn't preserve.
        const row =
          targetRow && container?.querySelector(`[data-row="${CSS.escape(targetRow.id)}"]`);
        if (!container || !row) {
          state.anchor = undefined;
          return;
        }
        const delta =
          row.getBoundingClientRect().top - container.getBoundingClientRect().top - saved.offset;
        if (Math.abs(delta) > 1) {
          state.anchor = { ...saved, adjacent: "adjusting" };
          list.scrollToOffset(container.scrollTop + delta);
        } else if (saved.adjacent === "read") {
          state.anchor = undefined;
          return;
        }
        // Inserted rows can settle at different heights after their first measurement.
        // Only this displaced reading position stays active until layout settles or new input.
        const held = state.anchor;
        const settled = window.setTimeout(() => {
          if (state.anchor === held) state.anchor = undefined;
        }, SCROLL_IDLE_MS);
        return () => window.clearTimeout(settled);
      }
      if (!targetRow) return;
      const targetId = exactEntry ? targetRow.id : historyId(targetRow);
      const selector = `[${exactEntry ? "data-row" : "data-transcript-item"}="${CSS.escape(targetId)}"]`;
      if (!container?.querySelector(selector)) list.scrollToIndex(index, { align: "start" });
      const frame = requestAnimationFrame(() => {
        if (!container?.isConnected || state.anchor !== saved) return;
        const row = container.querySelector<HTMLElement>(selector);
        if (!row) return;
        list.cancelScroll();
        const wanted =
          container.scrollTop +
          row.getBoundingClientRect().top -
          container.getBoundingClientRect().top -
          saved.offset;
        const max = container.scrollHeight - container.clientHeight;
        if (Math.abs(wanted - container.scrollTop) > 1) container.scrollTop = wanted;
        // The surrounding page or late inline prose can change the
        // scroll bounds. Keep the target until it fits or the reader moves.
        if (saved.reopenPages !== undefined && (wanted > max + 1 || wanted < -1)) {
          extendReopen(saved, wanted < 0 ? "older" : "newer");
          return;
        }
        if (!saved.jump) state.anchor = undefined;
        if (focus && toolFocus.current === focus) {
          const tool = [...(row?.querySelectorAll<HTMLElement>("[data-tool-call]") ?? [])].find(
            (item) => item.dataset.toolCall === focus.callId,
          );
          (tool ?? container).focus({ preventScroll: true });
          toolFocus.current = undefined;
        }
      });
      return () => cancelAnimationFrame(frame);
    }
  }, [
    entries,
    following,
    list,
    prose,
    contentHeight,
    focusedDiagram,
    selectedText,
    showWorking,
    windowHeight,
  ]);

  function savePosition(host: HTMLDivElement | null) {
    if (scroll.current.anchor?.reopenPages !== undefined && !scroll.current.anchor.jump) return;
    const current = historyBookmark(host, transcript.generation, following);
    const previous = readingPosition.current;
    const position =
      current ?? (previous?.generation === transcript.generation ? previous : undefined);
    if (position && !sameBookmark(position, written.current)) {
      rememberBookmark(bookmark, position);
      written.current = position;
    }
  }

  useScrollIdle(viewport, bookmark, scroll, savePosition);

  function approachEdge(host: HTMLDivElement, direction: "head" | "tail") {
    const lead = pinned.size ? 160 : pageLead.current;
    if (direction === "head" && transcript.older && host.scrollTop < lead) {
      void transcript.load("older");
    } else if (
      direction === "tail" &&
      transcript.newer &&
      host.scrollHeight - host.clientHeight - host.scrollTop < lead
    ) {
      void transcript.load("newer");
    }
  }

  function recordScroll() {
    const host = viewport.current;
    if (!host) return;
    const nearEnd = host.scrollHeight - host.clientHeight - host.scrollTop < 42;
    let intent = scroll.current.scrollIntent;
    if (intent === "scrollbar") {
      const previous = scrollbarTop.current;
      scrollbarTop.current = host.scrollTop;
      if (previous === undefined || previous === host.scrollTop) return;
      const up = host.scrollTop < previous;
      intent = up ? "head" : "tail";
      transcript.cancelOpposite(up);
      if (up) interruptLatest();
    }
    let nextFollowing = following;
    if (intent) {
      nextFollowing = intent !== "head" && nearEnd && !transcript.newer;
      approachEdge(host, intent);
      setFollowing(nextFollowing);
    }
    const position = historyBookmark(host, transcript.generation, nextFollowing);
    if (position) readingPosition.current = position;
  }

  function interruptLatest() {
    scroll.current.activeLatest = false;
    if (!following && !scroll.current.requestedLatest) return;
    scroll.current.requestedLatest = false;
    list.cancelScroll();
    setFollowing(false);
  }

  function gesture(up: boolean, distance?: number) {
    const host = viewport.current;
    if (!host || (up && host.scrollTop <= 0 && !transcript.older)) return;
    followBeforeFind.current = undefined;
    leaveReopen(scroll.current);
    scroll.current.scrollIntent = up ? "head" : "tail";
    pageLead.current = Math.max(
      160,
      Math.min(host.clientHeight * 3, (distance ?? host.clientHeight) * 3),
    );
    transcript.cancelOpposite(up);
    if (up) interruptLatest();
    approachEdge(host, up ? "head" : "tail");
  }

  function latest() {
    questionJump.cancel();
    setReadingOutput(undefined);
    followBeforeFind.current = undefined;
    leaveReopen(scroll.current);
    clear();
    setFollowing(true);
    scroll.current.requestedLatest = true;
    scroll.current.activeLatest = true;
    if (!selectedText && !pinned.size) {
      scroll.current.activeLatest = false;
      void transcript.load("latest");
    }
  }

  useEffect(() => {
    if (scroll.current.activeLatest && !pinned.size && !transcript.loading) {
      scroll.current.activeLatest = false;
      void transcript.load("latest");
    }
  }, [pinned, transcript]);

  function expandRun(run: ToolRun) {
    const host = viewport.current;
    const header = host?.querySelector<HTMLElement>(`[data-row="${CSS.escape(run.id)}"]`);
    if (host && header)
      scroll.current.anchor = {
        id: run.id,
        toolEntry: true,
        offset: header.getBoundingClientRect().top - host.getBoundingClientRect().top,
      };
    setExpandedRuns((known) => {
      const next = new Map(known);
      for (const id of run.members) next.delete(id);
      next.set(run.anchorId, !run.open);
      return next.size > 160 ? new Map([...next].slice(-160)) : next;
    });
  }

  function inspectRead(at: ReadTarget) {
    const host = viewport.current;
    const active = document.activeElement?.closest<HTMLElement>("[data-transcript-item]");
    scroll.current.anchor = {
      id: at.entryId,
      toolEntry: true,
      offset:
        active && host ? active.getBoundingClientRect().top - host.getBoundingClientRect().top : 0,
    };
    toolFocus.current = at;
    setExpandedReads((known) => toggleKey(known, at.entryId, true));
    setExpanded((known) => toggleKey(known, openKey(at.entryId, at.callId), true));
  }

  function holdOutputRange(element: HTMLElement) {
    const host = viewport.current;
    const row = element.closest<HTMLElement>("[data-row]");
    const id = row?.dataset.row;
    const reference = output?.rowId === id ? output?.reference : undefined;
    if (!host || !row || !id || !reference || !host.contains(row)) return false;
    if (readingOutput === reference && !following && !scroll.current.requestedLatest) return false;
    setReadingOutput(reference);
    scroll.current.anchor = {
      id: row.dataset.transcriptItem ?? id,
      ...(row.dataset.questionRow ? { rowId: row.dataset.questionRow } : {}),
      toolEntry: true,
      offset: row.getBoundingClientRect().top - host.getBoundingClientRect().top,
    };
    scroll.current.scrollIntent = undefined;
    scroll.current.requestedLatest = false;
    list.cancelScroll();
    setFollowing(false);
    return true;
  }

  function openFound({ page, rowId, output: found, extra }: PreparedDestination) {
    const { entryId, generation, locator, contentRef, toolCallId } = found.destination;
    if (
      !transcript.openPrepared(page, { entryId, locator, ...(rowId !== entryId ? { rowId } : {}) })
    )
      return false;
    followBeforeFind.current = undefined;
    setFollowing(false);
    setFoundOutput({ rowId, value: found });
    setFindAnchorEntry(rowId);
    setOutput({ rowId, reference: contentRef });
    if (extra) openExtraParts({ rowId, generation, ...extra });
    if (toolCallId) {
      setExpanded((known) => toggleKey(known, openKey(entryId, toolCallId), true));
      setExpandedReads((known) => toggleKey(known, entryId, true));
      setExpandedRuns((known) => openToolRun(entries, known, entryId));
    }
    return true;
  }

  return (
    <section className="transcript-shell" aria-label="Conversation">
      <TranscriptFind
        target={target}
        viewport={viewport}
        onOpen={() => {
          questionJump.cancel();
          followBeforeFind.current = following;
          const reading = visibleAnchor(viewport.current);
          scroll.current.anchor = reading && { ...reading, jump: true };
          list.cancelScroll();
          scroll.current.requestedLatest = false;
          setFollowing(false);
        }}
        onClose={() => {
          leaveReopen(scroll.current);
          if (followBeforeFind.current) setFollowing(true);
          followBeforeFind.current = undefined;
        }}
        onChoose={openFound}
        onReveal={() => leaveReopen(scroll.current)}
        onRelease={releaseFindAnchor}
      />
      {selectedText && <SelectionControls onClear={clear} onError={setActionNotice} />}
      {actionNotice && <Notice>{actionNotice}</Notice>}
      <TranscriptStatus
        status={transcript}
        onRetry={() => void transcript.load("latest")}
        onReconnect={transcript.reconnect}
      />
      <div
        className="timeline-viewport"
        data-align-end={alignEnd ? "" : undefined}
        aria-label="Conversation history"
        role="region"
        ref={viewport}
        tabIndex={0}
        onScroll={recordScroll}
        {...scrollGestures}
        onPointerDown={(event) => {
          if (scroll.current.anchor?.adjacent) scroll.current.anchor = undefined;
          const box = event.currentTarget.getBoundingClientRect();
          if (event.target === event.currentTarget && box.right - event.clientX < 17) {
            followBeforeFind.current = undefined;
            leaveReopen(scroll.current);
            pageLead.current = event.currentTarget.clientHeight;
            scrollbarTop.current = event.currentTarget.scrollTop;
            scroll.current.scrollIntent = "scrollbar";
          }
        }}
      >
        {!entries.length &&
          (transcript.loading ? (
            <Loading label="Reading conversation…" />
          ) : (
            !transcript.error && <Empty title="No messages are available" />
          ))}
        {entries.length > 0 && (
          <div className="timeline-spacer" style={{ height: contentHeight }}>
            {transcript.older && (
              <button
                className="timeline-boundary older"
                type="button"
                disabled={transcript.loading}
                onClick={() => {
                  setFollowing(false);
                  void transcript.load("older");
                }}
              >
                Show earlier entries
              </button>
            )}
            {virtualRows.map((item) => {
              const row = entries[item.index];
              if (!row) return null;
              const extra =
                extraParts &&
                extraParts.generation === transcript.generation &&
                extraParts.rowId === row.id
                  ? extraParts
                  : undefined;
              const found =
                foundOutput?.rowId === row.id &&
                foundOutput.value.destination.generation === transcript.generation
                  ? foundOutput.value
                  : undefined;
              return (
                <TimelineRow
                  key={row.kind === "tool-run" || row.kind === "read-pack" ? row.id : item.key}
                  item={item}
                  row={row}
                  previous={entries[item.index - 1]}
                  measure={list.measureElement}
                  child={child}
                  provider={provider}
                  generation={transcript.generation}
                  target={target}
                  preferReceipt={receiptFirst}
                  knownTools={knownTools}
                  expanded={expanded}
                  prose={prose}
                  questions={questions}
                  observeQuestion={questionJump.observe}
                  toggle={(key, open) => setExpanded((known) => toggleKey(known, key, open))}
                  reference={output?.rowId === row.id ? output.reference : undefined}
                  {...(extra ? { extra } : {})}
                  onMoreParts={(itemId, rowId, cursor) => void moreParts(itemId, rowId, cursor)}
                  onReadRange={holdOutputRange}
                  {...(found ? { found } : {})}
                  onReference={(rowId, reference) => {
                    setFoundOutput(undefined);
                    setReadingOutput(undefined);
                    setOutput(reference ? { rowId, reference } : undefined);
                  }}
                  onExpandRun={expandRun}
                  onInspect={inspectRead}
                />
              );
            })}
            {transcript.newer && (
              <button
                className="timeline-boundary newer"
                type="button"
                disabled={transcript.loading}
                onClick={() => void transcript.load("newer")}
              >
                Show newer entries
              </button>
            )}
          </div>
        )}
        {showWorking && (
          <p className="timeline-working" role="status">
            <span className="timeline-working-dots" aria-hidden="true">
              <i />
              <i />
              <i />
            </span>
            {providerName} is working
          </p>
        )}
      </div>
      {transcript.generation && (
        <PromptNavigator
          key={transcript.generation}
          target={target}
          generation={transcript.generation}
          following={following}
          rank={prompts.ranks[list.getVirtualItemForOffset(windowTop)?.index ?? 0] ?? 0}
          promptOffsets={prompts.offsets}
          windowCount={prompts.count}
          hasOlder={transcript.older}
          hasNewer={transcript.newer}
          onReturnFocus={() => viewport.current?.focus({ preventScroll: true })}
          onJump={(id, locator) => {
            questionJump.cancel();
            followBeforeFind.current = undefined;
            leaveReopen(scroll.current);
            setFollowing(false);
            void transcript.load("around", { entryId: id, locator });
          }}
        />
      )}
      <TranscriptJumpControls
        jump={questionJump}
        questions={questions}
        latestLabel={
          transcript.waiting ? "New messages available" : !following ? "Jump to latest" : undefined
        }
        onLatest={latest}
        onChoose={({ page, ...wanted }) => {
          if (!transcript.openPrepared(page, wanted)) return false;
          followBeforeFind.current = undefined;
          scroll.current.requestedLatest = false;
          setFollowing(false);
          return true;
        }}
        onReveal={() => {
          leaveReopen(scroll.current);
          list.cancelScroll();
          scroll.current.scrollIntent = undefined;
        }}
        onError={setActionNotice}
      />
    </section>
  );
}

/** The reader moved: a jump, a reopened page or an adjacent correction no longer holds. */
function leaveReopen(scroll: TranscriptScroll) {
  if (scroll.anchor?.jump || scroll.anchor?.reopenPages !== undefined || scroll.anchor?.adjacent)
    scroll.anchor = undefined;
}
