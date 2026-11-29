import { useEffect, useEffectEvent, useRef, useState, useSyncExternalStore } from "react";
import { ApiResponseError } from "../../api/client";
import type { RunStartRequest } from "../../api/generated/contracts";
import type { Receipt } from "../../api/generated/contracts/launch";
import { launchReceipt } from "../../api/launch";
import { Modal } from "../../components/Modal";
import { Empty, Notice } from "../../components/PanelState";
import type { Attempt } from "./launch-actions";
import { retryLaunch, useKeptLaunches } from "./launch-actions";
import type { LaunchStatus, RowAction } from "./LaunchRows";
import {
  launchReason,
  LaunchRefusalRow,
  LaunchRow,
  LaunchRows,
  refusalStatus,
  useLaunchStatuses,
  waitingReason,
} from "./LaunchRows";
import type { PendingLaunch } from "./pending-launches";
import {
  cancelLaunch,
  deliveryOf,
  draftOf,
  dropLaunch,
  pendingLaunches,
  settleLaunchRefusal,
  startReceiptCheck,
  watchPendingLaunches,
} from "./pending-launches";
import type { LaunchTarget } from "./types";
import { useSecondReceiptCheck } from "./useSecondReceiptCheck";

type Open = (review: string, run: string) => void;

/** How often a card reads the receipt of a launch still in line or starting. */
const FOLLOW_MS = 2000;

/**
 * How often a card reads again the receipt of an uncertain launch while the tab is shown, which
 * the service settles against the host's own record: 5 s, doubling to 60 s.
 */
const UNCERTAIN_FIRST_MS = 5000;
const UNCERTAIN_LAST_MS = 60_000;

export function LaunchReceipts({
  onOpen,
  onEdit,
  onClose,
}: {
  readonly onOpen: Open;
  readonly onEdit: Edit;
  readonly onClose: () => void;
}) {
  const pending = useSyncExternalStore(watchPendingLaunches, pendingLaunches);
  const { rows, drop, replace } = useKeptLaunches(pending);
  const [statuses, report] = useLaunchStatuses();
  const [notice, setNotice] = useState<string>();
  function retry(item: Retriable) {
    const attempt = retryLaunch(item);
    if (attempt) replace(item.submissionId, attempt.item);
    else setNotice("A launch for this review still needs to be reconciled.");
  }
  return (
    <Modal title="Pending launches" onClose={onClose}>
      {notice && <Notice>{notice}</Notice>}
      {rows.length === 0 ? (
        <Empty title="No pending launches" />
      ) : (
        <LaunchRows statuses={rows.flatMap((item) => statuses.get(item.submissionId) ?? [])}>
          {rows.map((item) => (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              onStatus={report}
              onGone={() => drop(item.submissionId)}
              onRetry={retry}
              onEdit={onEdit}
            />
          ))}
        </LaunchRows>
      )}
    </Modal>
  );
}

/** A launch with the options it was started with, which Retry and Edit start again from. */
type Retriable = PendingLaunch & { readonly request: RunStartRequest };

/**
 * Opens the launch form for one MR, filled in with a refused start's options, `target` when the
 * caller knows it.
 */
export type Edit = (request: RunStartRequest, target?: LaunchTarget) => void;

/**
 * What a refused row offers: start again as the MR is now, or change the options first, with
 * the skill arguments as typed. Either one takes the refused launch out of the list.
 */
function refusedActions(
  item: PendingLaunch,
  onRetry: ((item: Retriable) => void) | undefined,
  onEdit: Edit | undefined,
): RowAction[] {
  const { request } = item;
  if (!request) return [];
  const edit = (handle: Edit) => {
    dropLaunch(item);
    handle(draftOf({ ...item, request }));
  };
  return [
    ...(onRetry ? [{ label: "Retry", run: () => onRetry({ ...item, request }) }] : []),
    ...(onEdit ? [{ label: "Edit", run: () => edit(onEdit) }] : []),
  ];
}

/** The launches the panel started, in the order of `targets`, under their count. */
export function StartedLaunches({
  attempts,
  targets,
  onOpen,
  onRetry,
  onEdit,
  onGone,
}: {
  readonly attempts: readonly Attempt[];
  readonly targets: readonly LaunchTarget[];
  readonly onOpen: Open;
  readonly onRetry: (item: Retriable) => void;
  readonly onEdit: Edit;
  readonly onGone: (submissionId: string) => void;
}) {
  const [statuses, report] = useLaunchStatuses();
  // Starts answer in any order; their rows keep the order of the targets.
  const place = (attempt: Attempt) =>
    targets.findIndex((target) => target.reviewId === attempt.item.reviewId);
  return (
    <LaunchRows
      statuses={attempts.flatMap((attempt) =>
        attempt.refused
          ? [refusalStatus(attempt.error)]
          : (statuses.get(attempt.item.submissionId) ?? []),
      )}
    >
      {[...attempts]
        .sort((first, second) => place(first) - place(second))
        .map(({ item, refused, error, receipt }) =>
          refused ? (
            <LaunchRefusalRow
              key={item.submissionId}
              item={item}
              error={error}
              actions={refusedActions(item, onRetry, onEdit)}
            />
          ) : (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              initialReceipt={receipt}
              onStatus={report}
              onGone={() => onGone(item.submissionId)}
              onRetry={onRetry}
              onEdit={onEdit}
            />
          ),
        )}
    </LaunchRows>
  );
}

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
  /** Hears each status this row shows, for the count above the rows. */
  readonly onStatus?: ((submissionId: string, status: LaunchStatus) => void) | undefined;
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
  const uncertain = !refusal && result?.state === "uncertain";
  const followNow = useEffectEvent(follow);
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
  useEffect(() => {
    if (!uncertain) return;
    let stopped = false;
    let delay = UNCERTAIN_FIRST_MS;
    let timer: ReturnType<typeof setTimeout>;
    const tick = async () => {
      if (!document.hidden) await followNow();
      delay = Math.min(delay * 2, UNCERTAIN_LAST_MS);
      if (!stopped) timer = setTimeout(() => void tick(), delay);
    };
    timer = setTimeout(() => void tick(), delay);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [uncertain]);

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

  /** Check: one read of the receipt now. */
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
  const status: LaunchStatus = run
    ? "running"
    : refusal
      ? refusalStatus(refusal.error)
      : result?.state === "rejected"
        ? "rejected"
        : result === undefined
          ? undelivered
            ? "queued"
            : "checking"
          : result.state === "pending"
            ? "starting"
            : result.state === "queued"
              ? "queued"
              : "unconfirmed";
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
        : status === "unconfirmed"
          ? [{ label: busy ? "Checking…" : "Check", run: () => void reconcile(), disabled: busy }]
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
