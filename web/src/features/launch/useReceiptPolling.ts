import { useEffect, useEffectEvent } from "react";

/** How often a card reads the receipt of a launch still in line or starting. */
export const FOLLOW_MS = 2000;

/**
 * Reads a receipt with `read` while `firstDelay` is set: the first read `firstDelay` from now,
 * each next one `nextDelay(previous wait)` after the last ended. A read is skipped while the tab
 * is hidden, and the polling starts again whenever `firstDelay` changes.
 */
export function useReceiptPolling(
  firstDelay: number | undefined,
  nextDelay: (previous: number) => number,
  read: () => Promise<void>,
) {
  const readNow = useEffectEvent(read);
  const next = useEffectEvent(nextDelay);
  useEffect(() => {
    if (firstDelay === undefined) return;
    let stopped = false;
    let delay = firstDelay;
    let timer: ReturnType<typeof setTimeout>;
    const tick = async () => {
      if (!document.hidden) await readNow();
      delay = next(delay);
      if (!stopped) timer = setTimeout(() => void tick(), delay);
    };
    timer = setTimeout(() => void tick(), delay);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [firstDelay]);
}
