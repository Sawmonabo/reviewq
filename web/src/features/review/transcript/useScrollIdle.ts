import { useEffectEvent, useLayoutEffect } from "react";
import type { RefObject } from "react";

export const SCROLL_IDLE_MS = 160;

/**
 * Shows the scrollbar while the view scrolls and calls `onIdle` once scrolling settles,
 * when the page is hidden and when the view goes away. The scroll intent ends at that moment.
 */
export function useScrollIdle(
  viewport: RefObject<HTMLDivElement | null>,
  bookmark: string,
  scrollRef: RefObject<{ scrollIntent: unknown }>,
  onIdle: (host: HTMLDivElement | null) => void,
) {
  const idle = useEffectEvent(onIdle);

  useLayoutEffect(() => {
    const host = viewport.current;
    let timer: number | undefined;
    function flush() {
      window.clearTimeout(timer);
      timer = undefined;
      scrollRef.current.scrollIntent = undefined;
      idle(host);
    }
    function settle() {
      window.clearTimeout(timer);
      timer = window.setTimeout(flush, SCROLL_IDLE_MS);
    }
    const showThumb = () => host?.classList.add("is-scrolling");
    const hideThumb = () => {
      host?.classList.remove("is-scrolling");
      settle();
    };
    host?.addEventListener("scroll", showThumb, { passive: true });
    host?.addEventListener("scrollend", hideThumb);
    host?.addEventListener("wheel", settle, { passive: true });
    host?.addEventListener("touchmove", settle, { passive: true });
    window.addEventListener("pagehide", flush);
    return () => {
      flush();
      host?.removeEventListener("scroll", showThumb);
      host?.removeEventListener("scrollend", hideThumb);
      host?.removeEventListener("wheel", settle);
      host?.removeEventListener("touchmove", settle);
      window.removeEventListener("pagehide", flush);
    };
  }, [bookmark, scrollRef, viewport]);
}
