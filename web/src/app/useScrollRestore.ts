import { useEffect, useRef } from "react";
import { savedValue, saveValue } from "../lib/view-preferences";

/**
 * The workspace's scroller and its content, whose scroll position for the list `view` is kept
 * across reloads and view changes: restored once the content is long enough or done loading,
 * unless `anchored` (a notification names where to look), and saved when scrolling ends or the
 * page hides. Any pointer, wheel or key input stops the restore. It also shows the scrollbar
 * while scrolling.
 */
export function useScrollRestore(view: string, anchored: boolean) {
  const workspace = useRef<HTMLElement>(null);
  const workspaceBody = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const target = workspace.current;
    const content = workspaceBody.current;
    if (!target || !content) return;
    const saved = savedValue(`scroll.${view}`);
    const position = !anchored && typeof saved === "number" && Number.isFinite(saved) ? saved : 0;
    let restoring = position > 0;
    const observer = new ResizeObserver(restoreScroll);
    const contentChanges = new MutationObserver(restoreScroll);
    function stopRestoring() {
      restoring = false;
      observer.disconnect();
      contentChanges.disconnect();
    }
    function restoreScroll() {
      if (!restoring || !target?.clientHeight || !content) return;
      const limit = Math.max(0, target.scrollHeight - target.clientHeight);
      if (limit >= position || !content.querySelector(".panel-loading")) {
        target.scrollTop = Math.min(position, limit);
        stopRestoring();
      }
    }
    target.scrollTop = 0;
    restoreScroll();
    if (restoring) {
      observer.observe(content);
      observer.observe(target);
      contentChanges.observe(content, { childList: true, subtree: true });
    }
    let scrollbar: number | undefined;
    function showScrollbar() {
      target?.classList.add("is-scrolling");
      window.clearTimeout(scrollbar);
      scrollbar = window.setTimeout(() => target?.classList.remove("is-scrolling"), 900);
    }
    function save() {
      if (target && !restoring) saveValue(`scroll.${view}`, target.scrollTop);
    }
    target.addEventListener("pointerdown", stopRestoring, { passive: true });
    target.addEventListener("wheel", stopRestoring, { passive: true });
    target.addEventListener("keydown", stopRestoring);
    target.addEventListener("scroll", showScrollbar, { passive: true });
    target.addEventListener("scrollend", save);
    window.addEventListener("pagehide", save);
    return () => {
      stopRestoring();
      target.removeEventListener("pointerdown", stopRestoring);
      target.removeEventListener("wheel", stopRestoring);
      target.removeEventListener("keydown", stopRestoring);
      target.removeEventListener("scroll", showScrollbar);
      target.classList.remove("is-scrolling");
      window.clearTimeout(scrollbar);
      target.removeEventListener("scrollend", save);
      window.removeEventListener("pagehide", save);
    };
  }, [view, anchored]);
  return { workspace, workspaceBody };
}
