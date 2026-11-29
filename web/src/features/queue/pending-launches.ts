import { ApiResponseError } from "../../api/client";
import type { RunStartRequest } from "../../api/generated/contracts";
import type { Receipt } from "../../api/generated/contracts/launch";
import { isRunStartRequest } from "../../api/generated/validators.mjs";
import { startRun } from "../../api/launch";
import { savedValue, saveValue } from "../../lib/view-preferences";

export type PendingLaunch = {
  readonly reviewId: string;
  readonly submissionId: string;
  /** The MR title its row shows; saved with it, so a reload shows the same row. */
  readonly title: string;
  /** The ticket key or `!iid` its row shows, saved with it like `title`. */
  readonly label?: string | undefined;
  /**
   * The start this tab sends until the service has the launch, saved with it so a reload or a
   * closed panel does not lose it; dropped once any receipt or a final refusal answers.
   */
  readonly request?: RunStartRequest | undefined;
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
/** The longest title and key saved, in characters, which keeps the saved list small. */
const TITLE_LIMIT = 300;
const LABEL_LIMIT = 64;
/** How long the tab waits before it sends an undelivered start again: 1 s, doubling to 30 s. */
const FIRST_RESEND_MS = 1000;
const LAST_RESEND_MS = 30_000;
/**
 * Whether the service refused a launch for good: any error it answered as not retryable, as its
 * line ends a launch for no other. A receipt read's `not_found` means no record instead, which
 * its row handles first.
 */
function finalRefusal(error: unknown) {
  return (
    error instanceof ApiResponseError &&
    !error.retryable &&
    error.code !== "busy" &&
    error.code !== "unavailable"
  );
}
const pending = restoreLocators();
const listeners = new Set<() => void>();
let snapshot: readonly PendingLaunch[] = [...pending.values()];
/** Each undelivered start's next send, by submission ID. */
const resends = new Map<
  string,
  { delay: number; timer?: ReturnType<typeof setTimeout> | undefined; sending?: boolean }
>();
/** Why the service refused a launch for good, by submission ID, once this tab heard it. */
const refusals = new Map<string, { readonly error: unknown }>();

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

/** Records a receipt of a launch: the service has it, so its start is not sent again. */
export function settleLaunchReceipt(receipt: Receipt) {
  if (receipt.state === "rejected" || (receipt.state === "confirmed" && receipt.runId)) {
    forget(receipt.reviewId, receipt.submissionId);
    return;
  }
  const existing = pending.get(receipt.reviewId);
  if (existing?.submissionId !== receipt.submissionId || !existing.request) return;
  pending.set(receipt.reviewId, { ...existing, request: undefined });
  publish();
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
  if (finalRefusal(error)) {
    refusals.set(attempt.submissionId, { error });
    forget(attempt.reviewId, attempt.submissionId);
    return true;
  }
  return false;
}

/**
 * Records a start of `attempt` that failed: forgotten when refused for good, and otherwise sent
 * again later with the same submission, which the service starts once however often it comes.
 * Says whether it was refused.
 */
export function settleStartFailure(attempt: PendingLaunch, error: unknown) {
  if (settleLaunchRefusal(attempt, error)) return true;
  resendLater(attempt.submissionId);
  const state = resends.get(attempt.submissionId);
  if (state) state.delay = Math.min(state.delay * 2, LAST_RESEND_MS);
  return false;
}

/**
 * Where this tab's delivery of the launch `submissionId` stands: `undelivered` while its start
 * waits to be sent again, the final refusal it heard, or `undefined` once the service has it.
 */
export function deliveryOf(submissionId: string) {
  const refusal = refusals.get(submissionId);
  if (refusal) return refusal;
  return snapshot.some((item) => item.submissionId === submissionId && item.request)
    ? "undelivered"
    : undefined;
}

/** Drops a launch the service has no record of and this tab cannot send, with no notice. */
export function dropLaunch(item: PendingLaunch) {
  forget(item.reviewId, item.submissionId);
}

/** Sends every undelivered start again now, unless one is already on its way or waiting. */
function resendUndelivered() {
  for (const item of snapshot) if (item.request) resendLater(item.submissionId, true);
}

function resendLater(submissionId: string, soon = false) {
  if (!snapshot.some((item) => item.submissionId === submissionId && item.request)) return;
  const state = resends.get(submissionId) ?? { delay: FIRST_RESEND_MS };
  resends.set(submissionId, state);
  if (state.timer !== undefined || state.sending) return;
  state.timer = setTimeout(() => void resend(submissionId), soon ? 0 : state.delay);
}

/** Sends one undelivered start, while the tab is visible; one hidden waits to be shown. */
async function resend(submissionId: string) {
  const state = resends.get(submissionId);
  if (!state) return;
  state.timer = undefined;
  const item = snapshot.find((value) => value.submissionId === submissionId);
  if (!item?.request) {
    resends.delete(submissionId);
    return;
  }
  if (document.hidden) return;
  state.sending = true;
  try {
    settleLaunchReceipt(await startRun(item.request));
    resends.delete(submissionId);
  } catch (error) {
    state.sending = false;
    if (settleLaunchRefusal(item, error)) return;
    resendLater(submissionId);
    state.delay = Math.min(state.delay * 2, LAST_RESEND_MS);
  }
}

function forget(reviewId: string, submissionId: string) {
  if (pending.get(reviewId)?.submissionId !== submissionId) return;
  pending.delete(reviewId);
  clearTimeout(resends.get(submissionId)?.timer);
  resends.delete(submissionId);
  publish();
}

function publish() {
  snapshot = [...pending.values()];
  const saved = (requests: boolean) =>
    snapshot.map(({ reviewId, submissionId, title, label, request }) => ({
      reviewId,
      submissionId,
      title: [...title].slice(0, TITLE_LIMIT).join(""),
      ...(label ? { label: [...label].slice(0, LABEL_LIMIT).join("") } : {}),
      ...(requests && request ? { request } : {}),
    }));
  // Should the tab's storage be full, the rows are kept without their starts.
  if (!saveValue(bookmark, saved(true))) saveValue(bookmark, saved(false));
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
    const title = "title" in item ? savedText(item.title, TITLE_LIMIT) : undefined;
    const label = "label" in item ? savedText(item.label, LABEL_LIMIT) : undefined;
    const request =
      "request" in item &&
      isRunStartRequest(item.request) &&
      item.request.reviewId === reviewId &&
      item.request.submissionId === submissionId
        ? item.request
        : undefined;
    references.set(reviewId, { reviewId, submissionId, title: title ?? reviewId, label, request });
  }
  return references;
}

/** A saved title or key, when it is short text with no control characters. */
function savedText(value: unknown, limit: number) {
  return typeof value === "string" && [...value].length <= limit && /^[^\p{Cc}]+$/u.test(value)
    ? value
    : undefined;
}

// Undelivered starts are sent when the app loads and again whenever the tab is shown.
if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) resendUndelivered();
  });
  resendUndelivered();
}
