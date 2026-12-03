import type { Receipt, RunStartRequest } from "../../api/generated/launch";
import { startRun } from "../../api/launch";
import type { LaunchTarget } from "./launch-target";
import type { PendingLaunch } from "./pending-launches";
import {
  dropLaunch,
  draftOf,
  queueStart,
  rememberPendingLaunch,
  settleLaunchReceipt,
  settleStartFailure,
} from "./pending-launches";

/** One start the launch panel sent, as it answered. */
export type Attempt = {
  readonly item: PendingLaunch;
  readonly state:
    | { readonly kind: "answered"; readonly receipt: Receipt }
    /** Not taken by the service: the tab sends it again by itself, and its row reads Queued. */
    | { readonly kind: "to_resend"; readonly error: unknown }
    | { readonly kind: "refused"; readonly error: unknown }
    /** A retry, prepared again and sent by the tab's own sending. */
    | { readonly kind: "queued" };
};

/** A launch with the options it was started with, which Retry and Edit start again from. */
export type Retriable = PendingLaunch & { readonly request: RunStartRequest };

/** Opens the run `run` of the review `review`. */
export type Open = (review: string, run: string) => void;

/**
 * Opens the launch form for one MR, filled in with a refused start's options, `target` when the
 * caller knows it.
 */
export type Edit = (request: RunStartRequest, target?: LaunchTarget) => void;

/** One thing a row's pop-up does, named for the row it acts on. */
export type RowAction = {
  readonly label: string;
  readonly run: () => void;
  readonly disabled?: boolean;
};

/** What the panel says when an earlier launch of the review still holds a new one. */
export const HELD_NOTICE = "A launch for this review still needs to be reconciled.";

/**
 * Sends the start of `item`, remembered first so the tab sends it again until the service has
 * it. A start held by an earlier launch of its review is not sent, and answers `undefined`.
 */
export async function sendStart(item: Retriable): Promise<Attempt | undefined> {
  if (!rememberPendingLaunch(item)) return undefined;
  try {
    const receipt = await startRun(item.request);
    settleLaunchReceipt(receipt);
    return { item, state: { kind: "answered", receipt } };
  } catch (error) {
    // A start the service did not take is sent again by itself; its row reads Queued.
    const refused = settleStartFailure(item, error);
    return { item, state: { kind: refused ? "refused" : "to_resend", error } };
  }
}

/**
 * Retry from a refused row: `place` puts the new start's row in its place, or, while another
 * launch of the review holds it, the panel's notice is answered instead.
 */
export function retry(item: Retriable, place: (attempt: Attempt) => void) {
  const attempt = retryLaunch(item);
  if (!attempt) return HELD_NOTICE;
  place(attempt);
  return undefined;
}

/**
 * What a refused row offers: start again as the MR is now, or change the options first, with
 * the skill arguments as typed. Either one takes the refused launch out of the list.
 */
export function refusedActions(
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

/**
 * Starts the merge request of the refused launch `old` again as it is now, under a new
 * submission: queued to be prepared again with the same provider, options, prompt and context,
 * and then started at the MR's current revision and settings, by the tab's own sending, so it
 * reads Queued and is sent however long the service takes to answer. Options no longer valid
 * refuse it, as any start. Answers `undefined` while another launch of the review holds it.
 */
function retryLaunch(old: Retriable): Attempt | undefined {
  const submissionId = crypto.randomUUID();
  const item = {
    reviewId: old.reviewId,
    submissionId,
    title: old.title,
    label: old.label,
    request: { ...old.request, submissionId },
    ...(old.args === undefined ? {} : { args: old.args }),
    sentAt: Date.now(),
  };
  return queueStart(item) ? { item, state: { kind: "queued" } } : undefined;
}
