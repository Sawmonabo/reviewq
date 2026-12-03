import type { ReviewOverview } from "../../../api/generated/queue";

/** The follow-up evidence a reader acknowledges, as it stood when the dialog opened. */
export type AttentionSnapshot = {
  readonly checkpointId: string;
  readonly disposition?: "reviewed" | "waiting_author";
  readonly expectedRevision: string;
  readonly expectedSettingsRevision: string;
  readonly sourceSha: string;
  readonly attention: NonNullable<ReviewOverview["attention"]>;
};

/** The evidence to acknowledge now, or nothing when the review has none. */
export function captureAttention(overview: ReviewOverview): AttentionSnapshot | undefined {
  const { attention, checkpointId, decisionRevision, settingsRevision, review } = overview;
  if (
    !checkpointId ||
    !attention ||
    (!attention.source.length &&
      !attention.sessions.length &&
      !attention.reports.length &&
      !attention.followups.length)
  )
    return;
  return {
    checkpointId,
    expectedRevision: decisionRevision,
    expectedSettingsRevision: settingsRevision,
    sourceSha: review.sourceSha,
    attention,
  };
}
