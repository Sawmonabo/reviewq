import { useEffect, useEffectEvent, useLayoutEffect, useReducer, useRef } from "react";
import { observeSnapshot } from "../../../api/events";
import type { TranscriptPage, TranscriptPageResponse } from "../../../api/generated/transcripts";
import { openTranscriptStream } from "../../../api/transcript-stream";
import type { TranscriptDelta } from "../../../api/transcript-stream";
import { transcriptPage } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { isWorkspaceConnectionFailure } from "../../../hooks/useWorkspaceResource";
import { describeError } from "../../../lib/presentation";
import { INITIAL_LOAD_STATE, transcriptLoad } from "./load-state";
import type { PagePlacement } from "./load-state";
import { deliveryRowKey, historyKey, PAGE_LIMIT, readBookmark } from "./timeline-window";

type ReadPosition = "older" | "newer" | "latest" | "around";
type ReadMode = "manual" | "refresh" | "prefill";
type Anchor = { readonly entryId: string; readonly locator?: string; readonly rowId?: string };

const utf8 = new TextEncoder();

export function useTranscript(
  target: SessionAddress,
  bookmark: string,
  following: boolean,
  pinned: ReadonlySet<string>,
  focusedDiagram: string | undefined,
  isDiagramVisible: (entryId: string) => boolean,
  beforeUpdate: (position: ReadPosition, anchor: Anchor | undefined, extend: boolean) => void,
) {
  const { runId, sessionKey } = target;
  const [state, dispatch] = useReducer(transcriptLoad, INITIAL_LOAD_STATE);
  const { pages, loading, error, online, availability, updated, waiting, live } = state;
  const active = useRef<
    { controller: AbortController; position: ReadPosition; mode: ReadMode } | undefined
  >(undefined);
  const currentView = useRef({ beforeUpdate, following, pinned, focusedDiagram, isDiagramVisible });
  useLayoutEffect(() => {
    currentView.current = { beforeUpdate, following, pinned, focusedDiagram, isDiagramVisible };
  }, [beforeUpdate, following, pinned, focusedDiagram, isDiagramVisible]);
  const pending = useRef(false);
  const reopen = useRef<(() => void) | undefined>(undefined);
  const resetWhileFocused = useRef(false);
  const resetTo = useRef<Anchor | undefined>(undefined);
  const first = pages[0];
  const last = pages.at(-1);
  const generation = last?.generation;

  function cancelOpposite(up: boolean) {
    const request = active.current;
    if (!request) return;
    const forward =
      request.position === "newer" || (request.position === "latest" && pages.length > 0);
    if (up ? forward : request.position === "older") {
      request.controller.abort();
      active.current = undefined;
      const held = request.mode === "refresh";
      if (held) pending.current = true;
      dispatch({ type: "readCancelled", held });
    }
  }

  function openPrepared(response: TranscriptPageResponse, wanted: Anchor) {
    if (currentView.current.pinned.size || response.data.reset) return false;
    active.current?.controller.abort();
    active.current = undefined;
    pending.current = false;
    resetTo.current = undefined;
    currentView.current.beforeUpdate("around", wanted, false);
    observeSnapshot(response.cursor);
    dispatch({ type: "pageOpened", page: response.data, updated: Date.now() });
    return true;
  }

  function isReadingLiveDiagram(entryId: string | undefined) {
    const { focusedDiagram, isDiagramVisible } = currentView.current;
    return entryId !== undefined && focusedDiagram === entryId && isDiagramVisible(entryId);
  }

  async function load(position: ReadPosition, wanted?: Anchor, mode: ReadMode = "manual") {
    const background = mode !== "manual";
    if (position === "latest" && !background) resetTo.current = undefined;
    const requestedJump =
      !background && (position === "latest" || (position === "around" && wanted !== undefined));
    if (active.current && !requestedJump) {
      if (mode === "refresh") pending.current = true;
      return;
    }
    const cursor =
      position === "older"
        ? first?.nextCursor
        : position === "newer"
          ? last?.previousCursor
          : undefined;
    if ((position === "older" || position === "newer") && !cursor) return;
    const adjacent = position === "older" || position === "newer";
    const evict = position === "older" ? last : first;
    function held(replace: boolean, refreshed?: TranscriptPage) {
      const protectedIds = currentView.current.pinned;
      if (!protectedIds.size) return false;
      if (background && isReadingLiveDiagram(live?.entryId) && !resetWhileFocused.current) {
        if (!refreshed || (!refreshed.reset && refreshed.generation === generation)) return false;
        resetWhileFocused.current = true;
      }
      if (
        !replace &&
        (pages.length < PAGE_LIMIT ||
          !evict?.items.some(
            (item) =>
              protectedIds.has(historyKey(item)) ||
              (item.messageId && protectedIds.has(deliveryRowKey(item.messageId))),
          ))
      )
        return false;
      if (position === "around") resetTo.current = wanted;
      pending.current = true;
      dispatch({ type: "newerHeld" });
      return true;
    }
    if (held(!adjacent)) return;
    resetWhileFocused.current = false;
    active.current?.controller.abort();
    if (requestedJump) resetTo.current = undefined;
    const controller = new AbortController();
    active.current = { controller, position, mode };
    if (!adjacent || mode === "refresh") pending.current = false;
    dispatch({ type: "readStarted" });
    try {
      const response = await transcriptPage(
        target,
        cursor
          ? { cursor }
          : wanted
            ? { aroundId: wanted.entryId, ...(wanted.locator ? { locator: wanted.locator } : {}) }
            : {},
        controller.signal,
      );
      if (controller.signal.aborted) return;
      const { data, cursor: eventCursor } = response;
      const replacing = data.reset || !adjacent || data.generation !== generation;
      if (
        mode === "refresh" &&
        !currentView.current.following &&
        !isReadingLiveDiagram(live?.entryId)
      ) {
        pending.current = true;
        dispatch({ type: "newerHeld" });
        return;
      }
      if (mode === "prefill" && (replacing || currentView.current.pinned.size)) return;
      if (held(replacing, data)) return;
      const previousHead = last?.items[0];
      const refreshedHead = data.items[0];
      // Earlier pages still reach the same boundary when a live refresh keeps its head entry.
      const keepEarlier =
        mode === "refresh" &&
        position === "latest" &&
        pages.length > 1 &&
        !data.reset &&
        data.generation === generation &&
        data.nextCursor !== null &&
        previousHead !== undefined &&
        refreshedHead !== undefined &&
        historyKey(previousHead) === historyKey(refreshedHead);
      currentView.current.beforeUpdate(position, wanted, !replacing || keepEarlier);
      observeSnapshot(eventCursor);
      let placement: PagePlacement;
      if (replacing) {
        const focused = currentView.current.focusedDiagram;
        const preserveDiagram = background && isReadingLiveDiagram(focused);
        placement = {
          kind: "replace",
          pages: keepEarlier ? [...pages.slice(0, -1), data] : [data],
          keepLiveFor:
            preserveDiagram && !data.reset && data.generation === generation ? focused : undefined,
        };
      } else if (position === "older") {
        placement = { kind: "older" };
      } else {
        placement = {
          kind: "newer",
          dropLive: data.items.some((entry) => entry.entryId === live?.entryId),
        };
      }
      dispatch({
        type: "pageRead",
        page: data,
        updated: Date.now(),
        waiting: pending.current,
        placement,
      });
    } catch (failure) {
      if (!controller.signal.aborted && mode !== "prefill") {
        dispatch({
          type: "readFailed",
          error: {
            message: describeError(failure),
            connection: isWorkspaceConnectionFailure(failure),
          },
        });
      }
    } finally {
      if (active.current?.controller === controller) {
        active.current = undefined;
        dispatch({ type: "readEnded", held: mode === "prefill" && pending.current });
      }
    }
  }

  const initialize = useEffectEvent(() => {
    if (active.current) return;
    const saved = readBookmark(bookmark);
    if (saved && !saved.following)
      void load("around", {
        entryId: saved.entryId,
        ...(saved.rowId ? { rowId: saved.rowId } : {}),
      });
    else void load("latest");
  });

  const delta = useEffectEvent((value: TranscriptDelta) => {
    if (value.generation !== generation || value.block !== 0) return;
    if (!isReadingLiveDiagram(value.entryId) && (!following || pinned.size)) {
      pending.current = true;
      dispatch({ type: "newerHeld" });
      return;
    }
    const bytes = utf8.encode(value.text).length;
    if (bytes > 65_536 || value.offset + bytes > 65_536) return;
    dispatch({ type: "liveText", delta: value, bytes });
  });

  const notice = useEffectEvent((kind: string, value: Record<string, unknown>) => {
    if (typeof value.availability === "string")
      dispatch({ type: "availabilityChanged", availability: value.availability });
    if (
      (resetWhileFocused.current || !isReadingLiveDiagram(live?.entryId)) &&
      (!following || pinned.size)
    ) {
      pending.current = true;
      dispatch({ type: "newerHeld" });
      return;
    }
    void load(last?.previousCursor && kind !== "reset" ? "newer" : "latest", undefined, "refresh");
  });

  const resumeAfterInterruption = useEffectEvent(() => {
    if (last) notice("reset", {});
    else initialize();
  });

  const catchup = useEffectEvent(() => {
    const diagram = !resetWhileFocused.current && isReadingLiveDiagram(live?.entryId);
    if ((!diagram && pinned.size) || !waiting || loading) return;
    const wanted = resetTo.current;
    if (!wanted && !following && !diagram) return;
    resetTo.current = undefined;
    void load(wanted ? "around" : "latest", wanted, wanted ? "manual" : "refresh");
  });

  useEffect(() => {
    const stream = openTranscriptStream(
      { runId, sessionKey },
      {
        start: () => initialize(),
        availabilityChanged: (value) =>
          dispatch({ type: "availabilityChanged", availability: value }),
        online: (value) => dispatch({ type: value ? "streamOpened" : "streamPaused" }),
        resumed: () => resumeAfterInterruption(),
        notice: (kind, value) => notice(kind, value),
        delta: (value) => delta(value),
      },
    );
    reopen.current = stream.reopen;
    return () => {
      const controller = active.current?.controller;
      active.current = undefined;
      controller?.abort();
      stream.close();
      reopen.current = undefined;
    };
  }, [runId, sessionKey, bookmark]);

  useEffect(() => {
    if (!waiting || loading) return;
    const frame = requestAnimationFrame(() => catchup());
    return () => cancelAnimationFrame(frame);
  }, [following, loading, pinned.size, focusedDiagram, waiting]);

  return {
    pages,
    older: Boolean(first?.nextCursor),
    newer: Boolean(last?.previousCursor),
    waiting,
    loading,
    error: error?.message,
    connectionError: error?.connection ?? false,
    online,
    availability,
    updated,
    live,
    generation,
    cancelOpposite,
    reconnect: () => reopen.current?.(),
    load,
    openPrepared,
  };
}
