import { useCallback, useState } from "react";
import type { LaunchRowState } from "./launch-row-state";

/** The latest state each row reported, by submission ID. */
export function useLaunchRowStates() {
  const [known, setKnown] = useState<ReadonlyMap<string, LaunchRowState>>(() => new Map());
  const report = useCallback((submissionId: string, state: LaunchRowState) => {
    setKnown((values) =>
      values.get(submissionId) === state ? values : new Map(values).set(submissionId, state),
    );
  }, []);
  return [known, report] as const;
}
