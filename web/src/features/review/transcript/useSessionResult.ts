import { transcriptResult } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { useResource } from "../../../hooks/useResource";

export function useSessionResult(target: SessionAddress | undefined) {
  return useResource(
    target ? `result:${target.runId}:${target.sessionKey}` : "result:none",
    (signal) =>
      target ? transcriptResult(target, signal) : Promise.resolve({ data: null, cursor: "" }),
    target
      ? [
          { kind: "history", id: target.sessionKey },
          { kind: "session", id: target.sessionKey },
        ]
      : [],
  );
}
