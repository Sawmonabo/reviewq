import type { CompactTicket } from "../../api/generated/queue";
import { readOverview } from "../../api/review";

export type LaunchTarget = {
  readonly reviewId: string;
  readonly title: string;
  readonly projectPath: string;
  readonly iid: string;
  readonly webUrl?: string;
  readonly sourceSha: string;
  readonly tickets: readonly CompactTicket[];
};

export type LaunchMode = "prepare" | "pick" | "register" | "receipts";

export type Launch = (mode: LaunchMode, targets?: readonly LaunchTarget[]) => void;

/** The launch target of the review `reviewId` as it is now, as the launch form opens it. */
export async function launchTargetOf(reviewId: string): Promise<LaunchTarget> {
  const { data } = await readOverview(reviewId, new AbortController().signal);
  return { ...data.review, webUrl: data.webUrl };
}
