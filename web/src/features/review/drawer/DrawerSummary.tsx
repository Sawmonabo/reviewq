import type { MergeRequestRow } from "../../../api/generated/queue";
import type { RunDetail, SessionSummary } from "../../../api/generated/sessions";
import { reviewReasonLabel } from "../../../lib/presentation";
import { sessionStatus } from "../session-status";

/** The state badge, named and coloured as the review's list tag, and the facts line under the drawer's title. */
export function DrawerSummary({
  review,
  run,
  session,
  child,
  earlierFailure,
}: {
  readonly review: MergeRequestRow;
  readonly run: RunDetail | undefined;
  readonly session: SessionSummary | undefined;
  readonly child: boolean;
  readonly earlierFailure: boolean;
}) {
  const reason =
    !child &&
    run &&
    review.focusedRunId === run.runId &&
    review.focusSessionKey === session?.sessionKey
      ? review.reasonKind
      : null;
  const metadata = session?.metadata;
  const reportedStatus = !reason && metadata?.status;
  if (child) {
    return (
      <div className="drawer-meta">
        {(earlierFailure || reportedStatus) && (
          <span className="drawer-state badge" title="Last reported status">
            {earlierFailure ? "Failed earlier" : sessionStatus(reportedStatus || "")}
          </span>
        )}
        <span>Subagent conversation and result</span>
      </div>
    );
  }
  return (
    <div className="drawer-meta">
      {reason && (
        <span className="drawer-state badge" data-review-kind={reason}>
          {reviewReasonLabel(reason)}
        </span>
      )}
      {reportedStatus && (
        <span className="drawer-state badge" title="Last reported status">
          {sessionStatus(reportedStatus)}
        </span>
      )}
      <span>
        {[review.author?.label, review.projectPath.split("/").at(-1)].filter(Boolean).join(" · ")}
      </span>
      {review.personalApproval && <span className="drawer-fact approved">You approved</span>}
      {review.ourComments > 0 && (
        <span className="drawer-fact comments">Commented · {review.ourComments}</span>
      )}
      {review.unreadReplies > 0 && (
        <span className="drawer-fact replies">
          {review.unreadReplies === 1 ? "New reply" : "New replies"} · {review.unreadReplies}
        </span>
      )}
    </div>
  );
}
