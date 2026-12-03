import { ApiResponseError } from "../../api/client";
import type { LaunchWaitMs, Preview, Receipt, RunStartRequest } from "../../api/generated/launch";
import type { LongDeadlineMs } from "../../api/generated/tools";
import { cancelRun, prepareRun, startRun } from "../../api/launch";
import { providers } from "../../api/providers";
import { savedValue, saveValue } from "../../lib/view-preferences";

export type PendingLaunch = {
  readonly reviewId: string;
  readonly submissionId: string;
  /** The MR title its row shows; saved with it, so a reload shows the same row. */
  readonly title: string;
  /** The ticket key or `!iid` its row shows, saved with it like `title`. */
  readonly label?: string | undefined;
  /**
   * The start, saved with it: this tab sends it until the service has the launch, so a reload
   * or a closed panel does not lose it, and Retry and Edit start again from its options. It is
   * missing only when the tab's storage was full.
   */
  readonly request?: RunStartRequest | undefined;
  /** The skill arguments as they were typed, before the ticket was filled in. */
  readonly args?: string | undefined;
  /** Its start is prepared again, at the MR's current revision, before it is sent. */
  readonly reprepare?: true;
  /** The service has the launch: any receipt answered, so its start is not sent again. */
  readonly delivered?: true;
  /** When this tab first sent the start, by `Date.now()`, which a reload keeps. */
  readonly sentAt: number;
  /** When the first receipt check that found the launch still uncertain finished, by `now`. */
  readonly uncertainSince?: number;
  /**
   * A second receipt check, started `SECOND_CHECK_MS` or more after the first finished, also
   * found the launch uncertain. The service had read the conversation twice by then, so the
   * launch no longer holds a new launch of the review in this tab; another tab was never held.
   */
  readonly released?: true;
  /**
   * The service refused it for good, with this code and message, at `refusedAt` by
   * `Date.now()`: it stays listed with its options, for Retry and Edit, for `REFUSAL_KEPT_MS`,
   * and holds no new launch of its review.
   */
  readonly refusal?: { readonly code: string; readonly message: string };
  readonly refusedAt?: number;
  /** Being cancelled: its start is not sent again, and the cancel is sent until answered. */
  readonly cancelling?: true;
};

/**
 * Where this tab's delivery of a saved launch stands, read from its stored fields: refused for
 * good, delivered to the service, waiting to be prepared again and sent, waiting to be sent, or
 * with nothing to send and no receipt to read. Being cancelled is a flag on top of it.
 */
type PendingLaunchState = "refused" | "delivered" | "to_prepare" | "to_send" | "empty";

/**
 * How long after the first uncertain receipt check a second one can settle the launch. It is the
 * service's wait between its two reads of a turnless conversation, `deadlines::LONG` in
 * `crates/reviewq-protocol/src/tools/deadlines.rs`; its type comes from the schema, so a change
 * there fails the type check here.
 */
const SECOND_CHECK_MS: LongDeadlineMs = 55_000;

/** The tab's monotonic clock, which a host waking from sleep or a clock change never steps. */
const now = () => performance.now();

const bookmark = "launch-receipts";
/** The longest title and key saved, in characters, which keeps the saved list small. */
const TITLE_LIMIT = 300;
const LABEL_LIMIT = 64;
/** The longest skill arguments saved, as the service accepts. */
const ARGS_LIMIT = 16 * 1024;
/** How long the tab waits before it sends a start or a cancel again: 1 s, doubling to 30 s. */
const FIRST_RESEND_MS = 1000;
const LAST_RESEND_MS = 30_000;
/**
 * How long after it was first sent an undelivered start ends, refused as not started within a
 * day: the day the service keeps a launch waiting in its line, `LAUNCH_WAIT` in
 * `crates/reviewq-protocol/src/api/launch.rs`, whose type comes from the schema.
 */
const LONGEST_UNDELIVERED_MS: LaunchWaitMs = 86_400_000;
/** How long a refused launch stays listed after it was refused. */
const REFUSAL_KEPT_MS = 24 * 60 * 60 * 1000;
/** The refusal an undelivered start ends with after a day, in the service's own words. */
const EXPIRED = {
  code: "expired",
  message:
    "The launch did not start within a day of entering ReviewQ's line, so it left the line. Start it again.",
};
/** The refusal kept for a launch whose saved attempt was rejected. */
const REJECTED = { code: "rejected", message: "The launch was rejected." };
/** The keys a start request may hold; the service refuses any other. */
const REQUEST_KEYS = new Set([
  "reviewId",
  "provider",
  "expectedSettingsRevision",
  "sourceSha",
  "submissionId",
  "invocation",
  "context",
  "model",
  "effort",
]);

const [pending, restoredAll] = restoreLocators();
const listeners = new Set<() => void>();
let snapshot: readonly PendingLaunch[] = [...pending.values()];
/** Each undelivered start's next send, by submission ID. */
const resends = new Map<
  string,
  {
    delay: number;
    timer?: ReturnType<typeof setTimeout> | undefined;
    /** Settles once the start on its way answers. */
    sending?: Promise<void> | undefined;
  }
>();
/** Each cancel being sent, by submission ID. */
const cancels = new Map<string, Promise<"gone" | "started">>();
/** Each refused launch's refusal as one object, by submission ID, so a reader sees it unchanged. */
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
  const state = existing && pendingLaunchState(existing);
  if (
    existing &&
    !existing.released &&
    state !== "refused" &&
    (existing.submissionId !== value.submissionId || state !== "delivered")
  )
    return false;
  if (existing && existing.submissionId !== value.submissionId)
    refusals.delete(existing.submissionId);
  pending.set(value.reviewId, value);
  publish();
  return true;
}

/**
 * Whether the earlier launch `item` holds a new launch of its review: until its outcome is known,
 * unless it was refused, the service has no receipt of a submission this tab cannot retry, or
 * two receipt checks the service's wait apart found it still uncertain.
 */
export function holdsNewLaunch(item: PendingLaunch, noReceipt: ReadonlySet<string>) {
  const state = pendingLaunchState(item);
  return (
    !item.released &&
    state !== "refused" &&
    (state !== "delivered" || !noReceipt.has(item.submissionId))
  );
}

/** The submission a new launch of `previous`'s review reuses: its own, unless it no longer holds. */
export function resumedSubmission(previous: PendingLaunch | undefined) {
  return previous && !previous.released && pendingLaunchState(previous) !== "refused"
    ? previous.submissionId
    : undefined;
}

/** The start request for `preview` under `submissionId`. */
export function startRequest(preview: Preview, submissionId: string): RunStartRequest {
  return {
    reviewId: preview.reviewId,
    provider: preview.provider,
    sourceSha: preview.sourceSha,
    expectedSettingsRevision: preview.settingsRevision,
    invocation: preview.invocation,
    model: preview.model,
    effort: preview.effort,
    context: preview.context,
    submissionId,
  };
}

/** The options of `item` as they were chosen, with the skill arguments as they were typed. */
export function draftOf(item: PendingLaunch & { readonly request: RunStartRequest }) {
  const { request, args } = item;
  return request.invocation.kind === "skill" && args !== undefined
    ? { ...request, invocation: { ...request.invocation, args } }
    : request;
}

/**
 * Queues the start of `item`, prepared again before it is sent: the tab prepares and sends it as
 * it sends any undelivered start, so it reads Queued until the service has it, and is refused
 * as a start is when its options are no longer valid. Says whether it was queued: not while
 * another launch of its review holds a new one.
 */
export function queueStart(item: PendingLaunch & { readonly request: RunStartRequest }) {
  if (!rememberPendingLaunch({ ...item, reprepare: true })) return false;
  resendLater(item.submissionId, true);
  return true;
}

/** Records a receipt of a launch: the service has it, so its start is not sent again. */
export function settleLaunchReceipt(receipt: Receipt) {
  const existing = pending.get(receipt.reviewId);
  if (receipt.state === "confirmed" && receipt.runId) {
    forget(receipt.reviewId, receipt.submissionId);
    return;
  }
  if (receipt.state === "rejected" && existing?.submissionId === receipt.submissionId) {
    refuse(existing, REJECTED);
    return;
  }
  if (existing?.submissionId !== receipt.submissionId || existing.delivered) return;
  pending.set(receipt.reviewId, { ...existing, delivered: true });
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

/**
 * Records a launch the service refused for a reason no retry changes, kept listed with its
 * options, and says whether it was refused so.
 */
export function settleLaunchRefusal(attempt: PendingLaunch, error: unknown) {
  if (!finalRefusal(error)) return false;
  refusals.set(attempt.submissionId, { error });
  refuse(attempt, { code: error.code, message: error.message });
  return true;
}

/**
 * Records a start of `attempt` that failed: refused for good, or else sent again later with the
 * same submission, which the service starts once however often it comes. Says whether it was
 * refused.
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
  const item = snapshot.find((value) => value.submissionId === submissionId);
  const known = refusals.get(submissionId);
  if (known) return known;
  if (item?.refusal) {
    const { code, message } = item.refusal;
    const refusal = { error: new ApiResponseError(code, message, false) };
    refusals.set(submissionId, refusal);
    return refusal;
  }
  return item && undelivered(item) ? "undelivered" : undefined;
}

/** Drops a launch the service has no record of and this tab cannot send, with no notice. */
export function dropLaunch(item: PendingLaunch) {
  forget(item.reviewId, item.submissionId);
}

/**
 * Cancels the launch `item` before it starts. A start this tab still sends is stopped, and one on
 * its way is let finish first, so the service is asked about every start it may have; the
 * service withdraws one still in line. The cancel is sent again, 1 s doubling to 30 s apart,
 * across reloads, until the service answers it; one it refuses for good throws, still queued.
 * Says `gone` once the service has nothing of it
 * left to start, so its row leaves the list and it no longer holds a new launch of its review,
 * or `started` when it got a slot first.
 */
export function cancelLaunch(item: PendingLaunch): Promise<"gone" | "started"> {
  const running = cancels.get(item.submissionId);
  if (running) return running;
  const done = cancelUntilAnswered(item).finally(() => cancels.delete(item.submissionId));
  cancels.set(item.submissionId, done);
  return done;
}

async function cancelUntilAnswered(item: PendingLaunch): Promise<"gone" | "started"> {
  mark(item, true);
  const state = resends.get(item.submissionId);
  if (state) {
    clearTimeout(state.timer);
    state.timer = undefined;
    await state.sending;
  }
  for (let delay = FIRST_RESEND_MS; ; delay = Math.min(delay * 2, LAST_RESEND_MS)) {
    try {
      await cancelRun(item.reviewId, item.submissionId);
      break;
    } catch (error) {
      if (error instanceof ApiResponseError && error.code === "not_found") break;
      if (error instanceof ApiResponseError && error.code === "conflict") {
        mark(item, false);
        resendLater(item.submissionId);
        return "started";
      }
      // Refused for a reason no repeat changes, such as an expired session: it stays queued
      // and the refusal is told.
      if (finalRefusal(error)) {
        mark(item, false);
        resendLater(item.submissionId);
        throw error;
      }
    }
    await new Promise((resolve) => setTimeout(resolve, delay));
  }
  forget(item.reviewId, item.submissionId);
  return "gone";
}

/** Whether the service may not have `item`'s start yet. */
function undelivered(item: PendingLaunch) {
  const state = pendingLaunchState(item);
  return state === "to_prepare" || state === "to_send";
}

/** Whether this tab still sends `item`'s start. */
function sending(item: PendingLaunch) {
  return undelivered(item) && !item.cancelling;
}

/** Marks `item` as being cancelled, or no longer. */
function mark(item: PendingLaunch, cancelling: boolean) {
  const existing = pending.get(item.reviewId);
  if (existing?.submissionId !== item.submissionId) return;
  const rest = without(existing, "cancelling");
  pending.set(item.reviewId, cancelling ? { ...rest, cancelling: true } : rest);
  publish();
}

/** Keeps `item` listed as refused for good with `refusal`, unless a later launch replaced it. */
function refuse(item: PendingLaunch, refusal: { code: string; message: string }) {
  const existing = pending.get(item.reviewId);
  if (existing && existing.submissionId !== item.submissionId && !existing.refusal) return;
  const base = existing?.submissionId === item.submissionId ? existing : item;
  const rest = without(base, "delivered", "cancelling", "reprepare");
  pending.set(item.reviewId, { ...rest, refusal, refusedAt: Date.now() });
  clearTimeout(resends.get(item.submissionId)?.timer);
  resends.delete(item.submissionId);
  publish();
}

/** Sends every undelivered start again now, unless one is already on its way or waiting. */
function resendUndelivered() {
  for (const item of snapshot) if (sending(item)) resendLater(item.submissionId, true);
}

function resendLater(submissionId: string, soon = false) {
  if (!snapshot.some((item) => item.submissionId === submissionId && sending(item))) return;
  const state = resends.get(submissionId) ?? { delay: FIRST_RESEND_MS };
  resends.set(submissionId, state);
  if (state.timer !== undefined || state.sending) return;
  state.timer = setTimeout(() => void resend(submissionId), soon ? 0 : state.delay);
}

/**
 * Sends one undelivered start, while the tab is visible; one hidden waits to be shown. One to
 * prepare again is prepared first, and saved as prepared.
 */
async function resend(submissionId: string) {
  const state = resends.get(submissionId);
  if (!state) return;
  state.timer = undefined;
  const item = snapshot.find((value) => value.submissionId === submissionId);
  if (!item?.request || !sending(item)) {
    resends.delete(submissionId);
    return;
  }
  if (Date.now() - item.sentAt > LONGEST_UNDELIVERED_MS) {
    refuse(item, EXPIRED);
    return;
  }
  if (document.hidden) return;
  let finish = () => {};
  state.sending = new Promise<void>((resolve) => (finish = resolve));
  try {
    let request = item.request;
    if (pendingLaunchState(item) === "to_prepare") {
      request = await prepared(request);
      // Saved as prepared, unless it left the list or is being cancelled meanwhile.
      const current = pending.get(item.reviewId);
      if (current?.submissionId !== submissionId || current.cancelling) return;
      pending.set(item.reviewId, { ...without(current, "reprepare"), request });
      publish();
    }
    settleLaunchReceipt(await startRun(request));
    resends.delete(submissionId);
  } catch (error) {
    if (settleLaunchRefusal(item, error)) return;
    state.sending = undefined;
    resendLater(submissionId);
    state.delay = Math.min(state.delay * 2, LAST_RESEND_MS);
  } finally {
    state.sending = undefined;
    finish();
  }
}

/** `request` prepared again as the MR and settings are now, under the same submission. */
async function prepared(request: RunStartRequest) {
  const { reviewId, provider, invocation, context, model, effort } = request;
  const preview = await prepareRun(
    {
      reviewId,
      provider,
      invocation,
      ...(context == null ? {} : { context }),
      ...(model == null ? {} : { model }),
      ...(effort == null ? {} : { effort }),
    },
    new AbortController().signal,
  );
  return startRequest(preview, request.submissionId);
}

function forget(reviewId: string, submissionId: string) {
  if (pending.get(reviewId)?.submissionId !== submissionId) return;
  pending.delete(reviewId);
  refusals.delete(submissionId);
  clearTimeout(resends.get(submissionId)?.timer);
  resends.delete(submissionId);
  publish();
}

/** Whether `item` was refused longer ago than a refused launch stays listed. */
function stale(item: PendingLaunch) {
  return item.refusedAt !== undefined && Date.now() - item.refusedAt > REFUSAL_KEPT_MS;
}

function publish() {
  for (const [reviewId, item] of pending) if (stale(item)) pending.delete(reviewId);
  snapshot = [...pending.values()];
  const saved = (requests: boolean) =>
    snapshot.map((item) => {
      const { title, label, request, args, ...rest } = without(item, "uncertainSince", "released");
      const options = requests || undelivered(item);
      return {
        ...rest,
        title: [...title].slice(0, TITLE_LIMIT).join(""),
        ...(label ? { label: [...label].slice(0, LABEL_LIMIT).join("") } : {}),
        ...(request && options ? { request } : {}),
        ...(args !== undefined && options ? { args } : {}),
      };
    });
  // Should the tab's storage be full, launches the service has keep no options.
  if (!saveValue(bookmark, saved(true))) saveValue(bookmark, saved(false));
  for (const listener of listeners) listener();
}

/**
 * The launches saved by this tab before a reload, and whether every saved one was kept. One in
 * an earlier shape, such as with no title or no time sent, or one refused more than a day ago,
 * is dropped, and an undelivered one sent more than a day ago is refused as not started.
 */
function restoreLocators() {
  const references = new Map<string, PendingLaunch>();
  const values = savedValue(bookmark);
  if (!Array.isArray(values)) return [references, true] as const;
  let changed = false;
  for (const item of values as unknown[]) {
    const restored = restoreLocator(item);
    if (!restored) {
      changed = true;
      continue;
    }
    if (undelivered(restored) && Date.now() - restored.sentAt > LONGEST_UNDELIVERED_MS) {
      const refusedAt = restored.sentAt + LONGEST_UNDELIVERED_MS;
      const rest = without(restored, "cancelling", "reprepare");
      const expired = { ...rest, refusal: EXPIRED, refusedAt };
      changed = true;
      if (!stale(expired)) references.set(expired.reviewId, expired);
      continue;
    }
    if (stale(restored)) {
      changed = true;
      continue;
    }
    references.set(restored.reviewId, restored);
  }
  return [references, !changed && references.size === values.length] as const;
}

/** One saved launch, when it is in the current shape. */
function restoreLocator(item: unknown): PendingLaunch | undefined {
  if (typeof item !== "object" || !item || !("reviewId" in item) || !("submissionId" in item))
    return undefined;
  const { reviewId, submissionId } = item;
  if (
    typeof reviewId !== "string" ||
    !/^[^\p{Cc}]{1,256}$/u.test(reviewId) ||
    typeof submissionId !== "string" ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(submissionId)
  )
    return undefined;
  const field = (name: string) =>
    name in item ? (item as Record<string, unknown>)[name] : undefined;
  const title = savedText(field("title"), TITLE_LIMIT);
  const label = savedText(field("label"), LABEL_LIMIT);
  const sentAt = field("sentAt");
  const refusedAt = field("refusedAt");
  const args = field("args");
  const refusal = field("refusal");
  const request = field("request");
  const start = savedRequest(request);
  const valid =
    start?.reviewId === reviewId && start.submissionId === submissionId ? start : undefined;
  const saved =
    typeof refusal === "object" &&
    refusal !== null &&
    "code" in refusal &&
    "message" in refusal &&
    typeof refusal.code === "string" &&
    typeof refusal.message === "string"
      ? { code: refusal.code, message: refusal.message }
      : undefined;
  if (
    title === undefined ||
    typeof sentAt !== "number" ||
    !Number.isSafeInteger(sentAt) ||
    (saved !== undefined && (typeof refusedAt !== "number" || !Number.isSafeInteger(refusedAt)))
  )
    return undefined;
  const restored: PendingLaunch = {
    reviewId,
    submissionId,
    title,
    label,
    request: valid,
    sentAt,
    ...(typeof args === "string" && args.length <= ARGS_LIMIT ? { args } : {}),
    ...(field("delivered") === true ? { delivered: true } : {}),
    ...(field("reprepare") === true ? { reprepare: true } : {}),
    ...(field("cancelling") === true ? { cancelling: true } : {}),
    ...(saved && typeof refusedAt === "number" ? { refusal: saved, refusedAt } : {}),
  };
  // One with nothing to send and no receipt to read is of no use.
  return pendingLaunchState(restored) === "empty" ? undefined : restored;
}

/**
 * Whether the service refused a launch for good: any error it answered as not retryable, as its
 * line ends a launch for no other. A receipt read's `not_found` means no record instead, which
 * its row handles first.
 */
function finalRefusal(error: unknown): error is ApiResponseError {
  return error instanceof ApiResponseError && !error.retryable;
}

/** Where the delivery of `launch` stands, from its stored fields, tested in this order. */
function pendingLaunchState(launch: PendingLaunch): PendingLaunchState {
  if (launch.refusal) return "refused";
  if (launch.delivered) return "delivered";
  if (launch.request === undefined) return "empty";
  return launch.reprepare ? "to_prepare" : "to_send";
}

/** `value` without the fields `keys`. */
function without<T extends object, K extends keyof T>(value: T, ...keys: K[]): Omit<T, K> {
  const copy = { ...value };
  for (const key of keys) delete copy[key];
  return copy;
}

/** A saved title or key, when it is short text with no control characters. */
function savedText(value: unknown, limit: number) {
  return typeof value === "string" && [...value].length <= limit && /^[^\p{Cc}]+$/u.test(value)
    ? value
    : undefined;
}

/** A saved start request, when it still has the shape the service accepts. */
function savedRequest(value: unknown): RunStartRequest | undefined {
  if (!plainObject(value) || !Object.keys(value).every((key) => REQUEST_KEYS.has(key)))
    return undefined;
  const { reviewId, provider, expectedSettingsRevision, sourceSha, submissionId, invocation } =
    value;
  const optionalText = (key: string) =>
    value[key] === undefined || value[key] === null || typeof value[key] === "string";
  const valid =
    typeof reviewId === "string" &&
    /^[A-Za-z0-9_-]{1,512}$/.test(reviewId) &&
    typeof provider === "string" &&
    providers().agentFor(provider) !== undefined &&
    typeof expectedSettingsRevision === "string" &&
    /^(?:0|[1-9][0-9]{0,18})$/.test(expectedSettingsRevision) &&
    BigInt(expectedSettingsRevision) <= 9223372036854775807n &&
    typeof sourceSha === "string" &&
    /^(?:[0-9A-Fa-f]{40}|[0-9A-Fa-f]{64})$/.test(sourceSha) &&
    typeof submissionId === "string" &&
    /^[^\p{Cc}\p{Cs}]+$/u.test(submissionId) &&
    new TextEncoder().encode(submissionId).length <= 512 &&
    optionalText("context") &&
    optionalText("model") &&
    optionalText("effort") &&
    savedInvocation(invocation);
  return valid ? (value as unknown as RunStartRequest) : undefined;
}

/** Whether `value` is a skill or custom invocation with only the keys the service accepts. */
function savedInvocation(value: unknown) {
  if (!plainObject(value)) return false;
  const keys = Object.keys(value);
  if (value.kind === "custom")
    return (
      keys.every((key) => key === "kind" || key === "prompt") && typeof value.prompt === "string"
    );
  const optionalText = (key: string) =>
    value[key] === undefined || value[key] === null || typeof value[key] === "string";
  return (
    value.kind === "skill" &&
    keys.every((key) => ["kind", "name", "args", "path"].includes(key)) &&
    typeof value.name === "string" &&
    optionalText("args") &&
    optionalText("path")
  );
}

function plainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

// Undelivered starts are sent when the app loads and again whenever the tab is shown, cancels
// still unanswered are sent again, and the launches dropped as the app loaded leave the tab's
// storage then.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) resendUndelivered();
});
if (!restoredAll) publish();
resendUndelivered();
for (const item of snapshot) if (item.cancelling) void cancelLaunch(item).catch(() => {});
