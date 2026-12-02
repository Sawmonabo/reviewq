import { useRef } from "react";
import type { KeyboardEvent, RefObject, TouchEvent, WheelEvent } from "react";

type Point = { readonly clientX: number; readonly clientY: number };
/** The parts of the view's scroll record a key press changes. */
type KeyScroll = {
  anchor: { readonly adjacent?: unknown } | undefined;
  scrollIntent: unknown;
};

export function useScrollGestures(
  scrollRef: RefObject<KeyScroll>,
  gesture: (up: boolean, distance?: number) => void,
  latest: () => void,
) {
  const touch = useRef<Point | undefined>(undefined);

  return {
    onWheel(event: WheelEvent<HTMLDivElement>) {
      if (
        event.defaultPrevented ||
        event.ctrlKey ||
        event.metaKey ||
        event.shiftKey ||
        Math.abs(event.deltaY) <= Math.abs(event.deltaX)
      )
        return;
      const unit =
        event.deltaMode === 2 ? event.currentTarget.clientHeight : event.deltaMode === 1 ? 16 : 1;
      gesture(event.deltaY < 0, Math.abs(event.deltaY) * unit);
    },
    onTouchStart(event: TouchEvent<HTMLDivElement>) {
      touch.current = event.touches.length === 1 ? event.touches[0] : undefined;
    },
    onTouchMove(event: TouchEvent<HTMLDivElement>) {
      const previous = touch.current;
      const current = event.touches.length === 1 ? event.touches[0] : undefined;
      touch.current = current;
      if (!previous || !current || event.defaultPrevented) return;
      const vertical = current.clientY - previous.clientY;
      if (Math.abs(vertical) > Math.abs(current.clientX - previous.clientX))
        gesture(vertical > 0, Math.abs(vertical));
    },
    onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
      if (scrollRef.current.anchor?.adjacent) scrollRef.current.anchor = undefined;
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      if (event.target instanceof Element && event.target.closest(".question-history")) return;
      if (event.key === "End" && !event.shiftKey && event.target === event.currentTarget) {
        event.preventDefault();
        scrollRef.current.scrollIntent = undefined;
        latest();
        return;
      }
      if (event.shiftKey && event.key !== " ") return;
      if (event.key === " " && event.target !== event.currentTarget) return;
      if (
        ["PageUp", "ArrowUp", "Home"].includes(event.key) ||
        (event.key === " " && event.shiftKey)
      )
        gesture(true, event.key === "ArrowUp" ? 40 : undefined);
      else if (["PageDown", "ArrowDown", "End", " "].includes(event.key))
        gesture(false, event.key === "ArrowDown" ? 40 : undefined);
    },
  };
}
