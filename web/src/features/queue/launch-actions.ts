import { useState } from "react";
import type { RunStartRequest } from "../../api/generated/contracts";
import type { Receipt } from "../../api/generated/contracts/launch";
import { startRun } from "../../api/launch";
import type { PendingLaunch } from "./pending-launches";
import {
  queueStart,
  rememberPendingLaunch,
  settleLaunchReceipt,
  settleStartFailure,
} from "./pending-launches";

/** One start the launch panel sent, as it answered. */
export type Attempt = {
  readonly item: PendingLaunch;
  readonly receipt?: Receipt;
  readonly error?: unknown;
  readonly refused?: boolean;
};

/**
 * Sends the start of `item`, remembered first so the tab sends it again until the service has
 * it. A start held by an earlier launch of its review is not sent, and answers `undefined`.
 */
export async function sendStart(item: PendingLaunch & { readonly request: RunStartRequest }) {
  if (!rememberPendingLaunch(item)) return undefined;
  try {
    const receipt = await startRun(item.request);
    settleLaunchReceipt(receipt);
    return { item, receipt } satisfies Attempt;
  } catch (error) {
    // A start the service did not take is sent again by itself; its row reads Queued.
    const refused = settleStartFailure(item, error);
    return { item, error, refused } satisfies Attempt;
  }
}

/**
 * Starts the merge request of the refused launch `old` again as it is now, under a new
 * submission: queued to be prepared again with the same provider, options, prompt and context,
 * and then started at the MR's current revision and settings, by the tab's own sending, so it
 * reads Queued and is sent however long the service takes to answer. Options no longer valid
 * refuse it, as any start. Answers `undefined` while another launch of the review holds it.
 */
export function retryLaunch(old: PendingLaunch & { readonly request: RunStartRequest }) {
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
  return queueStart(item) ? ({ item } satisfies Attempt) : undefined;
}

/**
 * A list of launch rows that keeps each row it showed until it is cancelled, gone from the
 * service, or replaced by its retry, so a refusal never takes a row away. `shown` is the rows to
 * show now; any not kept yet join the end.
 */
export function useKeptLaunches(shown: readonly PendingLaunch[]) {
  const [kept, setKept] = useState<readonly PendingLaunch[]>(shown);
  const [gone, setGone] = useState<ReadonlySet<string>>(() => new Set());
  const known = new Set(kept.map((item) => item.submissionId));
  const fresh = shown.filter((item) => !known.has(item.submissionId));
  if (fresh.length) setKept([...kept, ...fresh]);
  const rows = [...kept, ...fresh].filter((item) => !gone.has(item.submissionId));
  return {
    rows,
    drop: (submissionId: string) => setGone((values) => new Set(values).add(submissionId)),
    replace: (submissionId: string, item: PendingLaunch) => {
      setKept((values) =>
        values
          .filter((value) => value.submissionId !== item.submissionId)
          .map((value) => (value.submissionId === submissionId ? item : value)),
      );
    },
  };
}
