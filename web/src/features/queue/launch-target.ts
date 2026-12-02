import { readOverview } from "../../api/review";
import type { LaunchTarget } from "./types";

/** The launch target of the review `reviewId` as it is now, as the launch form opens it. */
export async function launchTargetOf(reviewId: string): Promise<LaunchTarget> {
  const { data } = await readOverview(reviewId, new AbortController().signal);
  return { ...data.review, webUrl: data.webUrl };
}
