import { useState } from "react";
import type { PendingLaunch } from "./pending-launches";

/**
 * A list of launch rows that keeps each row it showed until it is cancelled, gone from the
 * service, or replaced by its retry, so a refusal never takes a row away. `shown` is the rows to
 * show now; any not kept yet join the end.
 */
export function useKeptLaunches(shown: readonly PendingLaunch[]) {
  const [kept, setKept] = useState<readonly PendingLaunch[]>(shown);
  const [gone, setGone] = useState<ReadonlySet<string>>(() => new Set());
  const known = new Set(kept.map((item) => item.submissionId));
  const fresh = shown.filter((item) => !known.has(item.submissionId));
  if (fresh.length) setKept([...kept, ...fresh]);
  const rows = [...kept, ...fresh].filter((item) => !gone.has(item.submissionId));
  return {
    rows,
    drop: (submissionId: string) => setGone((values) => new Set(values).add(submissionId)),
    replace: (submissionId: string, item: PendingLaunch) => {
      setKept((values) =>
        values
          .filter((value) => value.submissionId !== item.submissionId)
          .map((value) => (value.submissionId === submissionId ? item : value)),
      );
    },
  };
}
