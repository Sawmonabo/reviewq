import { useEffect, useEffectEvent, useRef, useSyncExternalStore } from "react";
import { delayUntil, secondCheckDue, watchPendingLaunches } from "./pending-launches";

/**
 * Checks the receipt of the launch `submissionId` once more by itself, when a second check can
 * settle it: one timer while the card is mounted and no check of it is `busy`, cleared when the
 * card unmounts or the launch settles. `check` starts a check and answers whether it did; a
 * timer that finds one already running waits for it to finish and then checks. It checks once
 * per uncertain launch, so a failed check never turns into polling.
 */
export function useSecondReceiptCheck(submissionId: string, busy: boolean, check: () => boolean) {
  const due = useSyncExternalStore(watchPendingLaunches, () => secondCheckDue(submissionId));
  const checked = useRef<number | undefined>(undefined);
  const checkNow = useEffectEvent(check);
  useEffect(() => {
    if (due === undefined || busy || checked.current === due) return;
    let timer: ReturnType<typeof setTimeout>;
    // A browser can run a timer slightly early, and a check started early settles nothing.
    const fire = () => {
      const left = delayUntil(due);
      if (left > 0) timer = setTimeout(fire, left);
      else if (checkNow()) checked.current = due;
    };
    timer = setTimeout(fire, delayUntil(due));
    return () => clearTimeout(timer);
  }, [due, busy]);
}
