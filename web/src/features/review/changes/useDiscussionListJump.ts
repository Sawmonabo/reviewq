import { useLayoutEffect } from "react";
import type { RefObject } from "react";
import type { DiscussionDestination } from "../../../api/generated/changes";
import { drawerScroller } from "../../../lib/drawer-scroller";
import { highlightNote, noteMatch } from "./note-highlight";
import { changesHeader, readingTop } from "./reading-top";

export type DiscussionReadingPosition = {
  readonly thread: string;
  readonly note: string | undefined;
  readonly inset: number;
  readonly top: number;
};

export function discussionReadingPosition(
  root: HTMLElement | null,
): DiscussionReadingPosition | undefined {
  const viewport = drawerScroller(root);
  if (!root || !viewport) return;
  const top = readingTop(viewport.getBoundingClientRect().top, changesHeader(root));
  const bottom = viewport.getBoundingClientRect().bottom;
  for (const thread of root.querySelectorAll<HTMLElement>("[data-discussion-id]")) {
    const id = thread.dataset.discussionId;
    const rect = thread.getBoundingClientRect();
    if (!id || rect.bottom <= top) continue;
    if (rect.top >= bottom) break;
    const note = [...thread.querySelectorAll<HTMLElement>("[data-discussion-note]")].find(
      (item) => {
        const box = item.getBoundingClientRect();
        return box.bottom > top && box.top < bottom;
      },
    );
    return {
      thread: id,
      note: note?.dataset.discussionNote,
      inset: (note?.getBoundingClientRect().top ?? rect.top) - top,
      top: viewport.scrollTop,
    };
  }
}

export function restoreDiscussionReading(
  root: HTMLElement | null,
  position: DiscussionReadingPosition,
) {
  const viewport = drawerScroller(root);
  if (!root || !viewport) return;
  const thread = root.querySelector<HTMLElement>(
    `[data-discussion-id="${CSS.escape(position.thread)}"]`,
  );
  const note = position.note
    ? thread?.querySelector<HTMLElement>(`[data-discussion-note="${CSS.escape(position.note)}"]`)
    : undefined;
  const element = note ?? thread;
  if (!element) return;
  viewport.scrollTop +=
    element.getBoundingClientRect().top -
    readingTop(viewport.getBoundingClientRect().top, changesHeader(root)) -
    position.inset;
}

export function useDiscussionListJump(
  list: RefObject<HTMLElement | null>,
  note: DiscussionDestination | undefined,
) {
  useLayoutEffect(() => {
    const root = list.current;
    const viewport = drawerScroller(root);
    if (!note || !root || !viewport) return;
    let frame = 0;
    let landed = false;
    function schedule() {
      if (!landed && frame === 0) frame = requestAnimationFrame(land);
    }
    function land() {
      frame = 0;
      if (!note || !root || !viewport) return;
      const match = noteMatch(root, note);
      if (match?.kind !== "found") return;
      const rect = match.range.getClientRects()[0];
      if (!rect) return;
      const before = viewport.scrollTop;
      viewport.scrollTop +=
        rect.top - readingTop(viewport.getBoundingClientRect().top, changesHeader(root)) - 5;
      if (Math.abs(viewport.scrollTop - before) > 1) {
        schedule();
        return;
      }
      landed = true;
      highlightNote(match.range);
      match.article.focus({ preventScroll: true });
    }
    const mutations = new MutationObserver(schedule);
    mutations.observe(root, { childList: true, subtree: true });
    schedule();
    return () => {
      cancelAnimationFrame(frame);
      mutations.disconnect();
    };
  }, [list, note]);
}
