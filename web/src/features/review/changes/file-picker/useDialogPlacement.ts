import { useEffect } from "react";
import type { RefObject } from "react";
import { drawerScroller } from "../../../../lib/drawer-scroller";
import { CHANGES_HEADER } from "../reading-top";

/**
 * Opens the file dialog beside its trigger, keeps it placed while the window, the visual
 * viewport or the drawer moves, and focuses its search field.
 */
export function useDialogPlacement(
  trigger: RefObject<HTMLButtonElement | null>,
  dialog: RefObject<HTMLDialogElement | null>,
  input: RefObject<HTMLInputElement | null>,
) {
  useEffect(() => {
    const anchor = trigger.current;
    const element = dialog.current;
    if (!anchor || !element) return;
    function place() {
      if (!anchor || !element) return;
      const viewport = window.visualViewport;
      const height = viewport?.height ?? window.innerHeight;
      const box = anchor.getBoundingClientRect();
      const header = anchor.closest(CHANGES_HEADER)?.getBoundingClientRect();
      const width = Math.min(414, window.innerWidth - 24);
      const spaceBelow = window.innerHeight - box.bottom - 18;
      element.style.setProperty("--dialog-visible-height", `${height}px`);
      element.style.setProperty(
        "--dialog-keyboard-inset",
        `${Math.max(0, window.innerHeight - height - (viewport?.offsetTop ?? 0))}px`,
      );
      const above = spaceBelow < 260 && box.top > spaceBelow;
      element.style.setProperty(
        "--dialog-left",
        `${Math.min(window.innerWidth - width - 12, Math.max(12, box.right - width))}px`,
      );
      element.style.setProperty("--dialog-top", above ? "auto" : `${box.bottom + 6}px`);
      element.style.setProperty(
        "--dialog-bottom",
        above ? `${window.innerHeight - box.top + 6}px` : "auto",
      );
      element.style.setProperty(
        "--dialog-height",
        `${Math.min(window.innerHeight * 0.66, above ? box.top - 18 : spaceBelow)}px`,
      );
      element.style.setProperty("--dialog-attachment", `${(header?.bottom ?? box.bottom) + 6}px`);
    }
    const observer = new ResizeObserver(place);
    observer.observe(anchor);
    window.addEventListener("resize", place);
    window.visualViewport?.addEventListener("resize", place);
    window.visualViewport?.addEventListener("scroll", place);
    const scroller = drawerScroller(anchor);
    scroller?.addEventListener("scroll", place, { passive: true });
    place();
    element.showModal();
    input.current?.focus();
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", place);
      window.visualViewport?.removeEventListener("resize", place);
      window.visualViewport?.removeEventListener("scroll", place);
      scroller?.removeEventListener("scroll", place);
      if (element.open) element.close();
    };
  }, [trigger, dialog, input]);
}
