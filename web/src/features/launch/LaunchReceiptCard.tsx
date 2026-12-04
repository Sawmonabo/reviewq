import { useEffect, useEffectEvent, useRef, useState, useSyncExternalStore } from "react";
import { ApiResponseError } from "../../api/client";
import type { Receipt } from "../../api/generated/launch";
import { watchResources } from "../../api/events";
import { launchReceipt } from "../../api/launch";
import type { Edit, Open, Retriable, RowAction } from "./launch-actions";
import { refusedActions } from "./launch-actions";
import type { LaunchRowState } from "./launch-row-state";
import { launchReason, launchRowState, waitingReason } from "./launch-row-state";
import { LaunchRow } from "./LaunchRow";
import type { PendingLaunch } from "./pending-launches";
import {
  cancelLaunch,
  deliveryOf,
  dropLaunch,
  settleLaunchRefusal,
  startReceiptCheck,
  watchPendingLaunches,
} from "./pending-launches";
import { FOLLOW_MS, useReceiptPolling } from "./useReceiptPolling";
import { useSecondReceiptCheck } from "./useSecondReceiptCheck";

/**
 * One launch's row, which follows its receipt until the outcome is known. A start the service
 * has not accepted yet reads Queued while this tab sends it again; a launch the service has no
 * record of and this tab cannot send is dropped with no row.
 */
export function LaunchReceiptCard({
  item,
  onOpen,
  onReceipt,
  onNoReceipt,
  initialReceipt,
  onStatus,
  onGone,
  onRetry,
  onEdit,
}: {
  readonly item: PendingLaunch;
  readonly onOpen: Open;
  /** Hears each state this row shows, for the count above the rows. */
  readonly onStatus?: ((submissionId: string, status: LaunchRowState) => void) | undefined;
  readonly onReceipt?: (receipt: Receipt) => void;
  readonly onNoReceipt?: () => void;
  readonly initialReceipt?: Receipt | undefined;
  /** The row left the list: cancelled, or no longer known to the service or this tab. */
  readonly onGone?: () => void;
  readonly onRetry?: ((item: Retriable) => void) | undefined;
  readonly onEdit?: Edit | undefined;
}) {
  const [result, setResult] = useState(initialReceipt);
  const [busy, setBusy] = useState(false);
  // The service has no record of it and this tab cannot send it.
  const [missing, setMissing] = useState(false);
  // Why the service refused this launch for good, as this row or the tab's resend heard it.
  const [ownRefusal, setRefusal] = useState<{ readonly error: unknown }>();
  // Why the service refused its cancel for good, while it stays queued.
  const [cancelRefusal, setCancelRefusal] = useState<{ readonly error: unknown }>();
  const delivery = useSyncExternalStore(watchPendingLaunches, () => deliveryOf(item.submissionId));
  const undelivered = delivery === "undelivered";
  const refusal = ownRefusal ?? (typeof delivery === "object" ? delivery : undefined);
  const request = useRef<AbortController | undefined>(undefined);
  useEffect(() => () => request.current?.abort(), []);
  useSecondReceiptCheck(item.submissionId, busy, () => {
    if (request.current) return false;
    void reconcile();
    return true;
  });
  // A launch in line or starting is followed until its outcome is known; so is one this card
  // has not read yet, such as after a reload, once the service has it.
  const unread = result === undefined;
  const following =
    !refusal &&
    !missing &&
    !undelivered &&
    (unread || result.state === "queued" || result.state === "pending");
  useReceiptPolling(following ? (unread ? 0 : FOLLOW_MS) : undefined, () => FOLLOW_MS, follow);
  // A launch the service rejected can still turn Running when its session shows itself later:
  // each change of its review reads the receipt once, and so does a reconnect, which may have
  // missed one.
  const rejected = result?.state === "rejected";
  const readOnChange = useEffectEvent(() => void follow());
  useEffect(() => {
    if (!rejected) return;
    const watch = watchResources([{ kind: "review", id: item.reviewId }], (reason) => {
      if (reason === "invalidate" || reason === "reset") readOnChange();
    });
    return () => watch.close();
  }, [rejected, item.reviewId]);

  function resolved(receipt: Receipt, settle: (receipt: Receipt) => void) {
    onReceipt?.(receipt);
    settle(receipt);
    setResult(receipt);
  }

  /** What a read that failed with `error` means once its answer is final for this launch. */
  function heard(error: ApiResponseError) {
    if (error.code === "not_found") {
      // Still being sent by this tab, it is undelivered rather than missing.
      if (deliveryOf(item.submissionId) === "undelivered") return;
      dropLaunch(item);
      setMissing(true);
      onNoReceipt?.();
      onGone?.();
    } else if (settleLaunchRefusal(item, error)) setRefusal({ error });
  }

  /** One read of the receipt now. */
  async function reconcile() {
    if (request.current) return;
    const controller = new AbortController();
    request.current = controller;
    setBusy(true);
    const settle = startReceiptCheck();
    try {
      const receipt = await launchReceipt(item.reviewId, item.submissionId, controller.signal);
      if (!controller.signal.aborted) resolved(receipt, settle);
      else settle(receipt);
    } catch (error) {
      if (!controller.signal.aborted && error instanceof ApiResponseError && !error.retryable)
        heard(error);
    } finally {
      request.current = undefined;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  /**
   * One quiet read of the receipt, which a lost connection or a read the service answers as
   * retryable does not end. Any other answer is final for a launch seen in line or not read
   * yet: no record, or the reason it ended unsaved. The service keeps its line across a
   * restart, so nothing is sent again from here.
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
      else resolved(receipt, settle);
    } catch (error) {
      if (controller.signal.aborted || !(error instanceof ApiResponseError)) return;
      if (final && !error.retryable) heard(error);
    } finally {
      request.current = undefined;
    }
  }

  const run = result?.state === "confirmed" ? result.runId : null;
  const status = launchRowState(result, refusal, undelivered);
  const report = useEffectEvent(() => onStatus?.(item.submissionId, status));
  useEffect(() => report(), [status]);

  /**
   * Cancel: out of the line before it starts, or, when it got a slot first, read again. One
   * the service cannot answer now stays Queued, and the cancel is sent until it answers.
   */
  async function cancel() {
    setCancelRefusal(undefined);
    const outcome = await cancelLaunch(item).catch((error: unknown) => {
      setCancelRefusal({ error });
      return undefined;
    });
    if (outcome === "gone") {
      setMissing(true);
      onGone?.();
    } else if (outcome === "started") void reconcile();
  }

  const actions: RowAction[] =
    status === "queued"
      ? [{ label: "Cancel", run: () => void cancel() }]
      : status === "changed" || status === "rejected"
        ? refusedActions(item, onRetry, onEdit)
        : [];
  if (missing) return null;
  return (
    <LaunchRow
      item={item}
      status={status}
      why={
        refusal
          ? launchReason(refusal.error)
          : status === "queued"
            ? ((cancelRefusal && launchReason(cancelRefusal.error)) ??
              waitingReason(result?.waiting ?? undefined))
            : undefined
      }
      onOpen={run ? () => onOpen(item.reviewId, run) : undefined}
      actions={actions}
    />
  );
}
