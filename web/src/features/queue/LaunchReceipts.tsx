import { useEffect, useEffectEvent, useRef, useState, useSyncExternalStore } from "react";
import { ApiResponseError } from "../../api/client";
import type { RunStartRequest } from "../../api/generated/contracts";
import type { Receipt } from "../../api/generated/contracts/launch";
import { launchReceipt, startRun } from "../../api/launch";
import { Modal } from "../../components/Modal";
import { Empty } from "../../components/PanelState";
import { describeError } from "../../lib/presentation";
import type { LaunchStatus } from "./LaunchRows";
import {
  LaunchRefusalRow,
  LaunchRow,
  LaunchRows,
  refusalStatus,
  targetLabel,
  useLaunchStatuses,
} from "./LaunchRows";
import type { PendingLaunch } from "./pending-launches";
import {
  pendingLaunches,
  settleLaunchReceipt,
  settleLaunchRefusal,
  startReceiptCheck,
  startWasBusy,
  watchPendingLaunches,
} from "./pending-launches";
import type { LaunchTarget } from "./types";
import { useSecondReceiptCheck } from "./useSecondReceiptCheck";

type Open = (review: string, run: string) => void;

/** How often a card reads the receipt of a launch still in line or starting. */
const FOLLOW_MS = 2000;

/** The short reason a row shows when the service has no record of its launch. */
const NO_RECEIPT = "No saved receipt";

export function LaunchReceipts({
  onOpen,
  onClose,
}: {
  readonly onOpen: Open;
  readonly onClose: () => void;
}) {
  const pending = useSyncExternalStore(watchPendingLaunches, pendingLaunches);
  const [visible] = useState(() => pending);
  const [statuses, report] = useLaunchStatuses();
  return (
    <Modal title="Pending launches" onClose={onClose}>
      {visible.length === 0 ? (
        <Empty title="No pending launches" />
      ) : (
        <LaunchRows statuses={visible.flatMap((item) => statuses.get(item.submissionId) ?? [])}>
          {visible.map((item) => (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              onStatus={report}
            />
          ))}
        </LaunchRows>
      )}
    </Modal>
  );
}

/** One start the launch panel sent, as it answered. */
export type Attempt = {
  readonly request: RunStartRequest;
  readonly receipt?: Receipt;
  readonly error?: unknown;
  readonly refused?: boolean;
};

/** The launches the panel started, in the order of `targets`, under their count. */
export function StartedLaunches({
  attempts,
  targets,
  onOpen,
}: {
  readonly attempts: readonly Attempt[];
  readonly targets: readonly LaunchTarget[];
  readonly onOpen: Open;
}) {
  const [statuses, report] = useLaunchStatuses();
  // Starts answer in any order; their rows keep the order of the targets.
  const place = (attempt: Attempt) =>
    targets.findIndex((target) => target.reviewId === attempt.request.reviewId);
  return (
    <LaunchRows
      statuses={attempts.flatMap((attempt) =>
        attempt.refused
          ? [refusalStatus(attempt.error)]
          : (statuses.get(attempt.request.submissionId) ?? []),
      )}
    >
      {[...attempts]
        .sort((first, second) => place(first) - place(second))
        .map((attempt) => {
          const target = targets.find((item) => item.reviewId === attempt.request.reviewId);
          const item: PendingLaunch = {
            reviewId: attempt.request.reviewId,
            submissionId: attempt.request.submissionId,
            title: target?.title ?? attempt.request.reviewId,
            label: target && targetLabel(target),
            request: attempt.request,
          };
          return attempt.refused ? (
            <LaunchRefusalRow key={item.submissionId} item={item} error={attempt.error} />
          ) : (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              initialReceipt={attempt.receipt}
              initialError={attempt.error}
              onStatus={report}
            />
          );
        })}
    </LaunchRows>
  );
}

export function LaunchReceiptCard({
  item,
  onOpen,
  onReceipt,
  onNoReceipt,
  initialReceipt,
  initialError,
  onStatus,
}: {
  readonly item: PendingLaunch;
  readonly onOpen: Open;
  /** Hears each status this row shows, for the count above the rows. */
  readonly onStatus?: ((submissionId: string, status: LaunchStatus) => void) | undefined;
  readonly onReceipt?: (receipt: Receipt) => void;
  readonly onNoReceipt?: () => void;
  readonly initialReceipt?: Receipt | undefined;
  /** How the start that made this card failed, if it did. */
  readonly initialError?: unknown;
}) {
  const [result, setResult] = useState(initialReceipt);
  const [notice, setNotice] = useState(() =>
    initialError === undefined ? undefined : describeError(initialError),
  );
  const [busy, setBusy] = useState(false);
  // A busy service saved nothing, so the same submission can be retried.
  const [missing, setMissing] = useState(() => startWasBusy(initialError));
  // Why the service refused this launch, which then saved nothing.
  const [refusal, setRefusal] = useState<LaunchStatus>();
  const refused = refusal !== undefined;
  const request = useRef<AbortController | undefined>(undefined);
  useEffect(() => () => request.current?.abort(), []);
  useSecondReceiptCheck(item.submissionId, busy, () => {
    if (request.current) return false;
    void reconcile(false);
    return true;
  });
  // A launch in line or starting is followed until its outcome is known; so is one this card
  // has not read yet, such as after a reload.
  const following =
    !refused &&
    !missing &&
    (result === undefined
      ? initialError === undefined
      : result.state === "queued" || result.state === "pending");
  const followNow = useEffectEvent(follow);
  const unread = result === undefined;
  useEffect(() => {
    if (!following) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const tick = async () => {
      if (!document.hidden) await followNow();
      if (!stopped) timer = setTimeout(() => void tick(), FOLLOW_MS);
    };
    timer = setTimeout(() => void tick(), unread ? 0 : FOLLOW_MS);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [following, unread]);

  function resolved(receipt: Receipt, settle: (receipt: Receipt) => void) {
    setMissing(false);
    onReceipt?.(receipt);
    settle(receipt);
    setResult(receipt);
  }

  async function reconcile(retry: boolean) {
    if (request.current || (retry && (!missing || !item.request))) return;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    setNotice(undefined);
    const settle = retry ? settleLaunchReceipt : startReceiptCheck();
    try {
      const receipt =
        retry && item.request
          ? await startRun(item.request)
          : await launchReceipt(item.reviewId, item.submissionId, controller.signal);
      if (!controller.signal.aborted) resolved(receipt, settle);
      else settle(receipt);
    } catch (error) {
      // A busy service saved nothing, so the same submission can be retried again.
      const busyStart = retry && startWasBusy(error);
      if (retry && !busyStart && settleLaunchRefusal(item, error)) setRefusal(refusalStatus(error));
      if (!controller.signal.aborted) {
        const noReceipt = !retry && error instanceof ApiResponseError && error.code === "not_found";
        setMissing(noReceipt || busyStart);
        if (noReceipt && !item.request) onNoReceipt?.();
        setNotice(noReceipt ? NO_RECEIPT : describeError(error));
      }
    } finally {
      request.current = undefined;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  /**
   * One quiet read of the receipt, which a lost connection does not end. The service's answer
   * is final for a launch seen in line or not read yet: no receipt, or the reason it ended
   * unsaved. The service keeps its line across a restart, so nothing is sent again.
   */
  async function follow() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    const final = result?.state === "queued" || result === undefined;
    const settle = startReceiptCheck();
    try {
      const receipt = await launchReceipt(item.reviewId, item.submissionId, controller.signal);
      if (controller.signal.aborted) settle(receipt);
      else {
        setNotice(undefined);
        resolved(receipt, settle);
      }
    } catch (error) {
      if (controller.signal.aborted || !(error instanceof ApiResponseError) || !final) return;
      const noReceipt = error.code === "not_found";
      if (!noReceipt && settleLaunchRefusal(item, error)) setRefusal(refusalStatus(error));
      else setMissing(true);
      if (noReceipt && !item.request) onNoReceipt?.();
      setNotice(noReceipt ? NO_RECEIPT : describeError(error));
    } finally {
      request.current = undefined;
    }
  }

  const run = result?.state === "confirmed" ? result.runId : null;
  const status: LaunchStatus = run
    ? "running"
    : (refusal ??
      (result?.state === "rejected"
        ? "rejected"
        : missing
          ? "unconfirmed"
          : result === undefined
            ? initialError === undefined
              ? "checking"
              : "unconfirmed"
            : result.state === "pending"
              ? "starting"
              : result.state === "queued"
                ? "queued"
                : "unconfirmed"));
  const report = useEffectEvent(() => onStatus?.(item.submissionId, status));
  useEffect(() => report(), [status]);
  return (
    <LaunchRow
      item={item}
      status={status}
      why={notice}
      onOpen={run ? () => onOpen(item.reviewId, run) : undefined}
    >
      {status === "unconfirmed" && !(missing && item.request) && (
        <button type="button" disabled={busy} onClick={() => void reconcile(false)}>
          Check
        </button>
      )}
      {status === "unconfirmed" && missing && item.request && (
        <button type="button" disabled={busy} onClick={() => void reconcile(true)}>
          Retry
        </button>
      )}
    </LaunchRow>
  );
}
