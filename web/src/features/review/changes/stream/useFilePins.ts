import { useEffect, useEffectEvent } from "react";
import type { Dispatch, RefObject, SetStateAction } from "react";
import type { PatchFile } from "../../../../api/generated/changes";
import { lineAt, sourceAt, storePatch } from "../patch/position";
import { PATCH_WAITING } from "../patch/readiness";
import { readingTop } from "../reading-top";

/**
 * Keeps the files that hold the focus or the text selection drawn, and records the reading
 * position as the bookmark of the review while the reader scrolls and when the page is left.
 */
export function useFilePins({
  host,
  scroller,
  active,
  first,
  jumping,
  geometry,
  toolbar,
  reviewId,
  revision,
  setPinned,
}: {
  readonly host: HTMLDivElement | null;
  readonly scroller: HTMLElement | null;
  readonly active: PatchFile | undefined;
  readonly first: number;
  readonly jumping: boolean;
  readonly geometry: { readonly margin: number; readonly toolbar: number };
  readonly toolbar: RefObject<HTMLDivElement | null>;
  readonly reviewId: string;
  readonly revision: string;
  readonly setPinned: Dispatch<SetStateAction<readonly number[]>>;
}) {
  const remember = useEffectEvent(() => {
    if (
      !active ||
      !scroller ||
      !host?.isConnected ||
      jumping ||
      scroller.scrollTop + geometry.toolbar < geometry.margin - 2
    )
      return;
    const item = host.querySelector<HTMLElement>(`[data-file-position="${first + 1}"]`);
    if (item && !item.querySelector(`.${PATCH_WAITING}`)) {
      const viewTop = scroller.getBoundingClientRect().top;
      const top = readingTop(viewTop, toolbar.current);
      const inset = top - item.getBoundingClientRect().top;
      const line = lineAt(item, scroller, top - viewTop);
      const source = sourceAt(item, scroller, top - viewTop);
      storePatch(reviewId, revision, {
        fileId: active.fileId,
        inset: Math.max(0, inset),
        ...(line && { line }),
        ...(source && { source }),
      });
    }
  });

  useEffect(() => {
    if (!scroller || !host) return;
    const element = host;
    const scroll = scroller;
    let timer: number | undefined;
    function record() {
      window.clearTimeout(timer);
      timer = window.setTimeout(remember, 160);
    }
    function keepLiveNodes() {
      const selection = getSelection();
      const start = fileIndex(selection?.anchorNode);
      const end = fileIndex(selection?.focusNode);
      const focus = fileIndex(document.activeElement);
      const held = new Set<number>();
      if (focus !== undefined && element.contains(document.activeElement)) held.add(focus);
      if (
        selection &&
        !selection.isCollapsed &&
        start !== undefined &&
        end !== undefined &&
        element.contains(selection.anchorNode) &&
        element.contains(selection.focusNode)
      ) {
        const low = Math.min(start, end);
        const high = Math.max(start, end);
        for (const row of element.querySelectorAll("[data-file-position]")) {
          const ordinal = fileIndex(row);
          if (ordinal !== undefined && ordinal >= low && ordinal <= high) held.add(ordinal);
        }
      }
      setPinned((current) =>
        current.length === held.size && current.every((item) => held.has(item))
          ? current
          : [...held],
      );
    }
    scroll.addEventListener("scroll", record, { passive: true });
    window.addEventListener("pagehide", remember);
    document.addEventListener("selectionchange", keepLiveNodes);
    document.addEventListener("focusin", keepLiveNodes);
    return () => {
      window.clearTimeout(timer);
      remember();
      scroll.removeEventListener("scroll", record);
      window.removeEventListener("pagehide", remember);
      document.removeEventListener("selectionchange", keepLiveNodes);
      document.removeEventListener("focusin", keepLiveNodes);
    };
  }, [host, scroller, setPinned]);
}

function fileIndex(node: Node | null | undefined) {
  const element = node instanceof Element ? node : node?.parentElement;
  const position = element?.closest<HTMLElement>("[data-file-position]")?.dataset.filePosition;
  return position === undefined ? undefined : Number(position) - 1;
}
