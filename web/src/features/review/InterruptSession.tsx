import { useRef, useState } from "react";
import { interrupt, readInterruptTarget } from "../../api/review";
import { Notice } from "../../components/Notice";
import { useResource } from "../../hooks/useResource";
import { readable } from "../../lib/presentation";
import { useBusyAction } from "./useBusyAction";

export function InterruptSession({
  runId,
  sessionKey,
  agentSessionId,
  className,
}: {
  readonly runId: string;
  readonly sessionKey: string;
  readonly agentSessionId: string;
  readonly className?: string;
}) {
  const current = useResource(
    JSON.stringify(["interrupt", runId, sessionKey]),
    (signal) => readInterruptTarget(runId, sessionKey, signal),
    [
      { kind: "session", id: sessionKey },
      { kind: "run", id: runId },
    ],
  );
  const sending = useRef(false);
  const { busy, notice, setNotice, run } = useBusyAction();
  const [interrupted, setInterrupted] = useState<string>();
  const turn = current.error || current.data?.turnId === interrupted ? null : current.data?.turnId;

  async function stop() {
    if (
      !turn ||
      sending.current ||
      !window.confirm(`Interrupt turn ${turn} in session ${agentSessionId}?`)
    )
      return;
    sending.current = true;
    await run(() => interrupt(runId, sessionKey, { expectedTurnId: turn }), {
      onDone: (result) => {
        if (result.state === "interrupted") setInterrupted(turn);
        setNotice(`Interrupt · ${readable(result.state)}`);
      },
    });
    sending.current = false;
    current.retry();
  }

  return (
    <>
      {turn && (
        <button type="button" className={className} disabled={busy} onClick={() => void stop()}>
          Interrupt session
        </button>
      )}
      {notice && <Notice>{notice}</Notice>}
      {current.error && (
        <Notice retry={current.retry}>
          Could not check interrupt availability. {current.error}
        </Notice>
      )}
    </>
  );
}
