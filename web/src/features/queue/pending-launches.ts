import { ApiResponseError } from "../../api/client";
import type { RunStartRequest } from "../../api/generated/contracts";
import type { Receipt } from "../../api/generated/contracts/launch";
import { savedValue, saveValue } from "../../lib/view-preferences";

export type PendingLaunch = {
  readonly reviewId: string;
  readonly submissionId: string;
  readonly title: string;
  /** The ticket key or `!iid` its row shows; kept only in this tab's memory. */
  readonly label?: string | undefined;
  readonly request?: RunStartRequest;
  /** When the first receipt check that found the launch still uncertain finished, by `now`. */
  readonly uncertainSince?: number;
  /**
   * A second receipt check, started `SECOND_CHECK_MS` or more after the first finished, also
   * found the launch uncertain. The service had read the conversation twice by then, so the
   * launch no longer holds a new launch of the review in this tab; another tab was never held.
   */
  readonly released?: true;
};

/**
 * How long after the first uncertain receipt check a second one can settle the launch. It is the
 * service's wait between its two reads of a turnless conversation, `wait::LONGEST` in
 * `crates/reviewq-app/src/wait.rs`; no shared constant reaches the browser, so change both.
 */
const SECOND_CHECK_MS = 55_000;

/** The tab's monotonic clock, which a host waking from sleep or a clock change never steps. */
const now = () => performance.now();

const bookmark = "launch-receipts";
const pending = restoreLocators();
const listeners = new Set<() => void>();
let snapshot: readonly PendingLaunch[] = [...pending.values()];

export function pendingLaunches(): readonly PendingLaunch[] {
  return snapshot;
}

export function watchPendingLaunches(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function rememberPendingLaunch(value: PendingLaunch): boolean {
  const existing = pending.get(value.reviewId);
  if (
    existing &&
    !existing.released &&
    (existing.submissionId !== value.submissionId || existing.request)
  )
    return false;
  pending.set(value.reviewId, value);
  publish();
  return true;
}

/**
 * Whether the earlier launch `item` holds a new launch of its review: until its outcome is known,
 * unless the service has no receipt of a submission this tab cannot retry, or two receipt checks
 * the service's wait apart found it still uncertain.
 */
export function holdsNewLaunch(item: PendingLaunch, noReceipt: ReadonlySet<string>) {
  return !item.released && (item.request !== undefined || !noReceipt.has(item.submissionId));
}

/** The submission a new launch of `previous`'s review reuses: its own, unless it no longer holds. */
export function resumedSubmission(previous: PendingLaunch | undefined) {
  return previous && !previous.released ? previous.submissionId : undefined;
}

export function settleLaunchReceipt(receipt: Receipt) {
  if (receipt.state === "rejected" || (receipt.state === "confirmed" && receipt.runId)) {
    forget(receipt.reviewId, receipt.submissionId);
  }
}

/**
 * Starts a receipt check now and returns how to record what it found, which a start's own reply
 * never counts as. Only a check started `SECOND_CHECK_MS` or more after the first uncertain one
 * finished releases the launch; an earlier one changes nothing.
 */
export function startReceiptCheck() {
  const startedAt = now();
  return (receipt: Receipt) => {
    settleLaunchReceipt(receipt);
    const existing = pending.get(receipt.reviewId);
    if (
      receipt.state !== "uncertain" ||
      existing?.submissionId !== receipt.submissionId ||
      existing.released
    )
      return;
    if (existing.uncertainSince === undefined) {
      pending.set(receipt.reviewId, { ...existing, uncertainSince: now() });
    } else if (startedAt - existing.uncertainSince >= SECOND_CHECK_MS) {
      pending.set(receipt.reviewId, { ...existing, released: true });
    } else return;
    publish();
  };
}

/**
 * When, by `now`, the launch `submissionId` is due a second receipt check that can settle it, or
 * `undefined` when it is not waiting for one.
 */
export function secondCheckDue(submissionId: string) {
  const item = snapshot.find((value) => value.submissionId === submissionId);
  return item?.uncertainSince === undefined || item.released
    ? undefined
    : item.uncertainSince + SECOND_CHECK_MS;
}

/** How long from now until `due`, a time `secondCheckDue` gave. */
export function delayUntil(due: number) {
  return Math.max(0, due - now());
}

/** Forgets a launch the service refused for a reason no retry changes, and says whether it did. */
export function settleLaunchRefusal(attempt: PendingLaunch, error: unknown) {
  if (
    error instanceof ApiResponseError &&
    [
      "invalid_request",
      "stale_revision",
      "precondition_failed",
      "unauthorized",
      "forbidden",
    ].includes(error.code)
  ) {
    forget(attempt.reviewId, attempt.submissionId);
    return true;
  }
  return false;
}

/** The service answers a start `busy` only when it saved nothing, so the submission can start again. */
export function startWasBusy(error: unknown) {
  return error instanceof ApiResponseError && error.code === "busy";
}

function forget(reviewId: string, submissionId: string) {
  if (pending.get(reviewId)?.submissionId !== submissionId) return;
  pending.delete(reviewId);
  publish();
}

function publish() {
  snapshot = [...pending.values()];
  saveValue(
    bookmark,
    snapshot.map(({ reviewId, submissionId }) => ({ reviewId, submissionId })),
  );
  for (const listener of listeners) listener();
}

function restoreLocators() {
  const references = new Map<string, PendingLaunch>();
  const values = savedValue(bookmark);
  if (!Array.isArray(values)) return references;
  for (const item of values as unknown[]) {
    if (typeof item !== "object" || !item || !("reviewId" in item) || !("submissionId" in item))
      continue;
    const { reviewId, submissionId } = item;
    if (
      typeof reviewId !== "string" ||
      !/^[^\p{Cc}]{1,256}$/u.test(reviewId) ||
      typeof submissionId !== "string" ||
      !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(submissionId)
    )
      continue;
    references.set(reviewId, { reviewId, submissionId, title: reviewId });
  }
  return references;
}
