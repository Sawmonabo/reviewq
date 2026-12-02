import { defaultRangeExtractor, useVirtualizer } from "@tanstack/react-virtual";
import {
  useCallback,
  useEffect,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { CSSProperties, RefObject } from "react";
import { createPortal } from "react-dom";
import type { readPatchPathCatalog } from "../../../api/changes";
import type {
  DiscussionDestination,
  DiscussionSearchMatch,
  PatchDiscussion,
  PatchFile,
  PatchFileIndex,
  PatchPath,
} from "../../../api/generated";
import { Empty } from "../../../components/Empty";
import { Notice } from "../../../components/Notice";
import { drawerScroller } from "../../../lib/drawer-scroller";
import { safeUrl } from "../../../lib/presentation";
import { ChangedFilePicker } from "./file-picker/ChangedFilePicker";
import { READING_DISCUSSIONS, setFileNavigation } from "./file-navigation";
import { FilePatch } from "./patch/FilePatch";
import { setPatchMatch } from "./patch/decoration";
import { matchingFile, storedFile, storedPatch } from "./patch/position";
import type { PatchLine, SourcePosition, ThreadJump } from "./patch/position";
import { createPatchReadQueue } from "./patch/read-queue";
import { usePatchScroll } from "./patch/usePatchScroll";
import { CHANGES_HEADER } from "./reading-top";
import { admitPatches, estimateFile } from "./stream/admission";
import { useFilePins } from "./stream/useFilePins";
import { useJumpLanding } from "./stream/useJumpLanding";
import type { CodeTarget, Jump } from "./stream/useJumpLanding";
import { pageAt, pageStart, usePatchPages } from "./usePatchPages";

type Props = {
  readonly reviewId: string;
  readonly initial: PatchFileIndex;
  readonly catalog: {
    readonly data?: Awaited<ReturnType<typeof readPatchPathCatalog>>["data"] | null;
    readonly error?: string;
    readonly retry: () => void;
  };
  readonly threads: readonly PatchDiscussion[];
  readonly webUrl: string;
  readonly toolbar: RefObject<HTMLDivElement | null>;
  readonly navigation: HTMLDivElement | null;
  readonly threadJump: ThreadJump | undefined;
  readonly onThreadJump: (target: ThreadJump | undefined) => void;
  readonly onLoadedAnchors: (threads: ReadonlySet<string> | undefined) => void;
  readonly restore: boolean;
  readonly onReload: () => void;
  readonly onSourceChanged: () => void;
  readonly noteGeneration: number;
  readonly noteTarget: DiscussionDestination | undefined;
  readonly onChooseNote: (match: DiscussionSearchMatch) => void;
  readonly onClearNote: () => void;
  readonly onCancelNote: () => void;
  readonly onNoteFallback: (target: DiscussionDestination) => void;
};

/**
 * The file navigation: the last error shown, where the last jump landed, and the jump that is
 * still on its way. A move returns the same state when it changes nothing.
 */
type FileNavigationState = {
  readonly error: string | undefined;
  readonly landed: { readonly index: number; readonly offset: number } | undefined;
  readonly jump: Jump | undefined;
};

const EMPTY_THREADS: readonly PatchDiscussion[] = [];

export function FileStream({
  reviewId,
  initial,
  catalog,
  threads,
  webUrl,
  toolbar,
  navigation,
  threadJump,
  onThreadJump,
  onLoadedAnchors,
  restore,
  onReload,
  onSourceChanged,
  noteGeneration,
  noteTarget,
  onChooseNote,
  onClearNote,
  onCancelNote,
  onNoteFallback,
}: Props) {
  const [host, setHost] = useState<HTMLDivElement | null>(null);
  const [readPatch] = useState(createPatchReadQueue);
  const [geometry, setGeometry] = useState({ margin: 0, toolbar: 0 });
  const visibleOrdinals = useRef<readonly number[]>([]);
  const [pinned, setPinned] = useState<readonly number[]>([]);
  const index = usePatchPages(reviewId, initial, pinned, visibleOrdinals);
  const generation = useRef(0);
  const advanceGeneration = useCallback(() => ++generation.current, []);
  const [navigationState, setNavigationState] = useState<FileNavigationState>(() => ({
    error: undefined,
    landed: undefined,
    jump: savedJump(reviewId, initial, restore, threadJump),
  }));
  const { error: navigationError, landed, jump } = navigationState;
  useEffect(() => () => setPatchMatch([]), []);
  const scroller = drawerScroller(host);
  const navigate = useMemo(
    () => ({
      started() {
        setFileNavigation(scroller, true);
        setNavigationState((state) =>
          update(state, { ...state, error: undefined, jump: undefined }),
        );
      },
      jumped(jump: Jump) {
        setNavigationState((state) => update(state, { ...state, jump }));
      },
      dropped() {
        setNavigationState((state) => update(state, { ...state, jump: undefined }));
        setFileNavigation(scroller, false);
      },
      failed(error: string) {
        setNavigationState((state) => update(state, { ...state, error, jump: undefined }));
        setFileNavigation(scroller, false);
      },
      refused(error: string) {
        setNavigationState((state) => update(state, { ...state, error }));
        setFileNavigation(scroller, false);
      },
      landed(index: number, offset: number) {
        setNavigationState((state) => ({ ...state, landed: { index, offset }, jump: undefined }));
        setFileNavigation(scroller, false);
      },
      errorCleared() {
        setNavigationState((state) => update(state, { ...state, error: undefined }));
      },
      ended() {
        setFileNavigation(scroller, false);
      },
    }),
    [scroller],
  );
  const patchScroll = usePatchScroll(host, scroller, toolbar);
  const end = pageStart(index.tail.pageNumber) + index.tail.length;
  const count = index.tail.nextCursor
    ? Math.max(end, pageStart(index.tail.pageNumber + 1)) + 1
    : end;
  const source = safeUrl(webUrl);
  const total = catalog.data
    ? `${Math.max(end, catalog.data.count)}${catalog.data.partial ? "+" : ""}`
    : index.tail.nextCursor
      ? undefined
      : String(end);
  const files = useMemo(() => {
    const entries = new Map<number, PatchFile>();
    for (const page of index.pages.values())
      page.items.forEach((file, local) => entries.set(pageStart(page.pageNumber) + local, file));
    return entries;
  }, [index.pages]);
  const anchors = useMemo(() => {
    const entries = new Map<number, readonly PatchDiscussion[]>();
    for (const [number, file] of files) {
      const matched = threads.filter((thread) => matchingFile(thread, file));
      if (matched.length) entries.set(number, matched);
    }
    return entries;
  }, [files, threads]);
  useEffect(() => {
    const ids = new Set<string>();
    for (const matched of anchors.values())
      for (const thread of matched) ids.add(thread.discussionId);
    onLoadedAnchors(ids);
  }, [anchors, onLoadedAnchors]);
  useEffect(() => () => onLoadedAnchors(undefined), [onLoadedAnchors]);

  const knownExtents = useRef(new Set<number>());
  const rangeExtractor = useCallback(
    (range: Parameters<typeof defaultRangeExtractor>[0]) => {
      const items = new Set([
        ...defaultRangeExtractor(range),
        ...pinned.filter((ordinal) => ordinal >= 0 && ordinal < range.count),
      ]);
      if (jump && jump.index < range.count) items.add(jump.index);
      return [...items].sort((left, right) => left - right);
    },
    [jump, pinned],
  );

  // File ordinals remain stable when a distant page arrives or drops out.
  // eslint-disable-next-line react-hooks/incompatible-library
  const list = useVirtualizer({
    count,
    getScrollElement: () => scroller,
    estimateSize: () => estimateFile(undefined),
    overscan: 4,
    rangeExtractor,
    scrollMargin: geometry.margin,
    scrollPaddingStart: geometry.toolbar,
  });
  useLayoutEffect(() => {
    list.shouldAdjustScrollPositionOnItemSizeChange = (item, delta, virtualizer) => {
      const slot = virtualizer.elementsCache.get(item.key);
      if (slot instanceof HTMLElement && slot.dataset.sourceAnchorHeight !== undefined) {
        const height = Number(slot.dataset.sourceAnchorHeight);
        delete slot.dataset.sourceAnchorHeight;
        if (item.size + delta === height) return true;
      }
      return item.end <= (virtualizer.scrollOffset ?? 0) + geometry.toolbar;
    };
  }, [geometry.toolbar, list]);
  const offset = list.scrollOffset ?? 0;
  const leading = list.getVirtualItemForOffset(Math.max(0, offset + geometry.toolbar));
  const viewportFirst = Math.max(
    0,
    leading?.index ?? list.range?.startIndex ?? jump?.index ?? pageStart(initial.pageNumber),
  );
  const last = Math.max(viewportFirst, list.range?.endIndex ?? viewportFirst);
  const first =
    landed && Math.abs(landed.offset - offset) <= 1 && files.has(landed.index)
      ? landed.index
      : viewportFirst;
  useLayoutEffect(() => {
    visibleOrdinals.current = [viewportFirst, last, ...(jump ? [jump.index] : [])];
  }, [viewportFirst, last, jump]);
  const active = files.get(first);
  const shown = index.pages.get(pageAt(first)) ?? initial;
  const virtual = list.getVirtualItems();
  const backwards = list.scrollDirection === "backward";
  const nearLarge = backwards
    ? list.getVirtualItemForOffset(Math.max(0, offset - 800))?.index
    : list.getVirtualItemForOffset(offset + (list.scrollRect?.height ?? 0) + 800)?.index;
  const warmLarge =
    nearLarge !== undefined && (backwards ? nearLarge < viewportFirst : nearLarge > last)
      ? backwards
        ? viewportFirst - 1
        : last + 1
      : undefined;
  const wanted = useMemo(
    () =>
      admitPatches(files, viewportFirst, last, backwards, pinned, jump?.index ?? first, warmLarge),
    [files, viewportFirst, last, backwards, pinned, jump?.index, first, warmLarge],
  );

  useLayoutEffect(() => {
    if (!host || !scroller || !toolbar.current) return;
    const element = host;
    const scroll = scroller;
    const controls = toolbar.current;
    function measure() {
      const margin =
        scroll.scrollTop + element.getBoundingClientRect().top - scroll.getBoundingClientRect().top;
      const height = controls.getBoundingClientRect().height;
      setGeometry((current) =>
        current.margin === margin && current.toolbar === height
          ? current
          : { margin, toolbar: height },
      );
    }
    const observer = new ResizeObserver(measure);
    observer.observe(scroll);
    observer.observe(controls);
    if (element.parentElement) observer.observe(element.parentElement);
    measure();
    return () => observer.disconnect();
  }, [host, scroller, toolbar]);

  useLayoutEffect(() => {
    for (const [ordinal, file] of files) {
      if (knownExtents.current.has(ordinal)) continue;
      knownExtents.current.add(ordinal);
      if (!list.elementsCache.has(ordinal)) list.resizeItem(ordinal, estimateFile(file));
    }
  }, [files, list]);

  useJumpLanding({
    jump,
    host,
    scroller,
    files,
    wanted,
    virtual,
    generation,
    toolbar,
    toolbarHeight: geometry.toolbar,
    patchScroll,
    noteTarget,
    onNoteFallback,
    navigate,
  });

  const cancelNavigation = useEffectEvent((event: Event) => {
    if (!event.isTrusted) return;
    if (
      event instanceof KeyboardEvent &&
      (!["ArrowUp", "ArrowDown", "PageUp", "PageDown", "Home", "End", " "].includes(event.key) ||
        (event.target instanceof Element &&
          event.target.closest("button, a, input, summary, select, textarea")))
    )
      return;
    if (
      event instanceof PointerEvent &&
      event.target instanceof Element &&
      event.target.closest(`${CHANGES_HEADER}, .changes-conversation`)
    )
      return;
    interruptNavigation();
  });
  useLayoutEffect(() => {
    if (!scroller) return;
    const signals = new AbortController();
    const options = { signal: signals.signal, passive: true };
    for (const event of ["wheel", "pointerdown", "touchstart", "keydown"])
      scroller.addEventListener(event, cancelNavigation, options);
    return () => {
      signals.abort();
      advanceGeneration();
      navigate.ended();
    };
  }, [advanceGeneration, navigate, scroller]);

  useFilePins({
    host,
    scroller,
    active,
    first,
    jumping: Boolean(jump),
    geometry,
    toolbar,
    reviewId,
    revision: initial.revision,
    setPinned,
  });

  const pastFiles = offset + geometry.toolbar >= geometry.margin + list.getTotalSize();
  const fetchNearby = useEffectEvent(() => {
    if (index.pending || index.error || !scroller || !count || jump) return;
    if (
      scroller.hasAttribute(READING_DISCUSSIONS) ||
      (pastFiles && scroller.querySelector(".discussion-list .changes-conversation"))
    )
      return;
    const start = viewportFirst;
    const finish = last;
    const before = pageStart(pageAt(start)) - 1;
    const after = pageStart(pageAt(finish) + 1);
    const wantedPositions = backwards
      ? [start, finish, before, after]
      : [start, finish, after, before];
    for (const position of wantedPositions) {
      if (position < 0 || position >= count || index.pages.has(pageAt(position))) continue;
      const target = index.lookupPage(pageAt(position));
      if (target) {
        void index.load(target, false);
        break;
      }
    }
  });
  useEffect(() => {
    fetchNearby();
  }, [
    backwards,
    count,
    viewportFirst,
    index.error,
    index.pages,
    index.pending,
    jump,
    last,
    pastFiles,
    scroller,
  ]);

  function beginNavigation() {
    navigate.started();
    index.cancelManual();
    return advanceGeneration();
  }

  function interruptNavigation() {
    advanceGeneration();
    index.cancelManual();
    navigate.dropped();
  }

  function goTo(ordinal: number, focus: boolean, line?: PatchLine, source?: SourcePosition) {
    navigate.jumped({ index: ordinal, inset: 0, focus, line, source });
  }

  function chooseFile(file: PatchFile) {
    beginNavigation();
    for (const [ordinal, entry] of files)
      if (entry.fileId === file.fileId) {
        goTo(ordinal, true);
        return;
      }
    navigate.ended();
  }

  async function chooseTarget(
    target:
      | { readonly path: PatchPath }
      | { readonly fileId: string }
      | { readonly paths: Pick<PatchPath, "oldPath" | "newPath"> },
    line?: PatchLine,
    match?: CodeTarget,
    note?: DiscussionDestination,
  ) {
    const command = beginNavigation();
    const matches = (file: PatchFile) => {
      if ("fileId" in target) return file.fileId === target.fileId;
      const path = "path" in target ? target.path : target.paths;
      return file.oldPath === path.oldPath && file.newPath === path.newPath;
    };
    for (const [ordinal, file] of files)
      if (matches(file) && (!match || file.patchETag === match.match.patchETag)) {
        openTarget(ordinal, file);
        return;
      }
    const page = await index.load(target, true);
    if (generation.current !== command) return;
    const offset = page?.items.findIndex(matches) ?? -1;
    if (page && offset >= 0) openTarget(pageStart(page.pageNumber) + offset, page.items[offset]!);
    else {
      if (note) onNoteFallback(note);
      navigate.ended();
    }

    function openTarget(ordinal: number, file: PatchFile) {
      if (!match) {
        if (note) navigate.jumped({ index: ordinal, inset: 0, focus: true, line, note });
        else goTo(ordinal, true, line);
        return;
      }
      if (file.patchETag !== match.match.patchETag) {
        navigate.refused("The patch changed since this match. Search again.");
        return;
      }
      const source = file.patchETag
        ? {
            byte: match.match.sourceStart,
            end: match.match.sourceEnd,
            first: Math.max(0, match.match.sourceStart - 8192),
            etag: file.patchETag,
            inset: 0,
          }
        : undefined;
      navigate.jumped({ index: ordinal, inset: 0, focus: true, line, source, match });
    }
  }

  const chooseThread = useEffectEvent((target: ThreadJump) => {
    onThreadJump(undefined);
    void chooseTarget(target, target.line, undefined, target.note);
  });
  useLayoutEffect(() => {
    if (!threadJump) return;
    const command = generation.current;
    const frame = requestAnimationFrame(() => {
      if (command === generation.current) chooseThread(threadJump);
      else onThreadJump(undefined);
    });
    return () => cancelAnimationFrame(frame);
  }, [onThreadJump, threadJump]);

  async function goToOrdinal(ordinal: number) {
    if (ordinal < 0 || ordinal >= count) return;
    const command = beginNavigation();
    if (files.has(ordinal)) {
      goTo(ordinal, false);
      return;
    }
    const target = index.lookupPage(pageAt(ordinal));
    if (target && target.page === pageAt(ordinal)) {
      const page = await index.load(target, true);
      if (generation.current !== command) return;
      if (page?.items[ordinal - pageStart(page.pageNumber)]) {
        goTo(ordinal, false);
        return;
      }
    }
    navigate.ended();
  }

  return (
    <div className="file-stream">
      {navigation &&
        createPortal(
          <ChangedFilePicker
            reviewId={reviewId}
            index={shown}
            files={files}
            selected={active}
            position={first + 1}
            total={total}
            pending={index.pending && !active}
            catalog={catalog}
            navigation={{
              previous: first > 0,
              next: first + 1 < count,
              onStep: (direction) => void goToOrdinal(first + direction),
            }}
            onOpen={() => {
              interruptNavigation();
              onCancelNote();
              navigate.errorCleared();
            }}
            onChooseFile={(file) => {
              onClearNote();
              chooseFile(file);
            }}
            onChoosePath={(path) => {
              onClearNote();
              void chooseTarget({ path });
            }}
            onChooseMatch={(match, query) => {
              onClearNote();
              void chooseTarget(
                { fileId: match.fileId },
                { side: match.side, number: match.line, inset: 0 },
                { match, query },
              );
            }}
            noteGeneration={noteGeneration}
            onChooseNote={onChooseNote}
          />,
          navigation,
        )}
      {navigationError && <Notice>{navigationError}</Notice>}
      {jump && (
        <p className="sr-only" role="status">
          Opening the selected patch…
        </p>
      )}
      {index.error && (
        <Notice retry={index.retry}>
          {index.error}{" "}
          <button type="button" onClick={onReload}>
            Reload file index
          </button>
        </Notice>
      )}
      {!count && <Empty title="No changed files" />}
      <div
        className="file-stream-list"
        ref={setHost}
        style={{ height: list.getTotalSize() }}
        aria-label="File diffs"
      >
        {virtual.map((item) => {
          const file = files.get(item.index);
          return (
            <div
              className="file-stream-slot"
              key={item.key}
              data-index={item.index}
              ref={list.measureElement}
              style={
                {
                  transform: `translateY(${item.start - geometry.margin}px)`,
                  minHeight: file ? undefined : item.size,
                  "--file-estimate": `${file ? Math.max(item.size, estimateFile(file)) : item.size}px`,
                } as CSSProperties
              }
            >
              {file ? (
                <FilePatch
                  key={JSON.stringify([file.revision, file.fileId, file.patchETag])}
                  file={file}
                  read={readPatch}
                  scroll={patchScroll}
                  threads={anchors.get(item.index) ?? EMPTY_THREADS}
                  source={source}
                  onSourceChanged={onSourceChanged}
                  position={item.index + 1}
                  admitted={wanted.has(item.index)}
                  entrySide={
                    item.index < (jump?.index ?? viewportFirst)
                      ? "end"
                      : item.index > (jump?.index ?? last)
                        ? "start"
                        : undefined
                  }
                  sourcePosition={
                    jump
                      ? item.index === jump.index
                        ? (jump.source ?? "start")
                        : "away"
                      : undefined
                  }
                  sourceLine={item.index === jump?.index ? jump.line : undefined}
                  visible={
                    (item.index >= viewportFirst && item.index <= last) ||
                    item.index === jump?.index
                  }
                />
              ) : (
                item.index >= viewportFirst &&
                item.index <= last &&
                !index.error && (
                  <p className="meta file-stream-loading" role="status">
                    Loading changed files…
                  </p>
                )
              )}
            </div>
          );
        })}
      </div>
    </div>
  );
}

/** The jump back to the review's bookmarked reading position, when the stream opens on it. */
function savedJump(
  reviewId: string,
  initial: PatchFileIndex,
  restore: boolean,
  threadJump: ThreadJump | undefined,
): Jump | undefined {
  if (!restore || threadJump) return;
  const saved = storedPatch(reviewId, initial.revision);
  const file = initial.items.findIndex(
    (entry) => entry.fileId === (saved?.fileId ?? storedFile(reviewId)),
  );
  if (
    file < 0 ||
    (!saved?.inset && !saved?.line && !saved?.source && initial.pageNumber === 1 && file === 0)
  )
    return;
  return {
    index: pageStart(initial.pageNumber) + file,
    inset: saved?.inset ?? 0,
    focus: false,
    ...(saved?.line && { line: saved.line }),
    ...(saved?.source && { source: saved.source }),
  };
}

function update(state: FileNavigationState, next: FileNavigationState) {
  return state.error === next.error && state.landed === next.landed && state.jump === next.jump
    ? state
    : next;
}
