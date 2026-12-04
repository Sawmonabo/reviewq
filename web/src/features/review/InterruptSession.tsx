import { useEffect, useRef, useState } from "react";
import { ApiResponseError, ApiTransportError } from "../../api/client";
import { interrupt, readInterruptTarget } from "../../api/review";
import { Notice } from "../../components/Notice";
import { useResource } from "../../hooks/useResource";
import { describeError, readable } from "../../lib/presentation";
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
  const { busy, notice, setNotice, run } = useBusyAction<string | undefined>();
  const [interrupted, setInterrupted] = useState<string>();
  // The turn this tab pressed, kept until its stop ends, whatever the target read says.
  const [pressed, setPressed] = useState<string>();
  const target =
    current.error || current.data?.turnId === interrupted ? null : current.data?.turnId;
  const turn = pressed ?? target;

  async function send(pressedTurn: string) {
    sending.current = true;
    await run(() => interrupt(runId, sessionKey, { expectedTurnId: pressedTurn }), {
      onDone: (result) => {
        setPressed(undefined);
        setInterrupted(pressedTurn);
        setNotice(`Interrupt · ${readable(result.state)}`);
      },
      onFailed: (error) => {
        // An open stop answers a retryable refusal, and a lost connection says nothing: the
        // same press is sent again at the next read of the target.
        if (!stillOpen(error)) setPressed(undefined);
        return stillOpen(error) ? undefined : describeError(error);
      },
    });
    sending.current = false;
  }

  async function stop() {
    if (
      !turn ||
      pressed ||
      sending.current ||
      !window.confirm(`Interrupt turn ${turn} in session ${agentSessionId}?`)
    )
      return;
    setPressed(turn);
    await send(turn);
    current.retry();
  }

  // Each read of the target, after a run or session event, sends an open press again.
  useEffect(() => {
    if (pressed && !sending.current) void send(pressed);
    // Only a new read sends again.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [current.confirmedAt]);

  return (
    <>
      {turn && (
        <button
          type="button"
          className={className}
          disabled={busy || !!pressed}
          onClick={() => void stop()}
        >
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

function stillOpen(error: unknown): boolean {
  return (
    (error instanceof ApiResponseError && error.retryable && error.code === "busy") ||
    (error instanceof ApiTransportError && error.status === undefined)
  );
}
