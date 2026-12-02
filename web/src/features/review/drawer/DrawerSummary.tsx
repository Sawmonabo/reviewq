import type { MergeRequestRow, RunDetail, SessionSummary } from "../../../api/generated";
import { readable, reviewReasonLabel } from "../../../lib/presentation";
import { sessionStatus } from "../session-status";

/** The state badge and the facts line under the drawer's title. */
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
  const known: Readonly<Record<string, readonly [string, string]>> = {
    agent_input: ["Awaiting input", "rose"],
    permission_required: ["Permission required", "rose"],
    report_ready: ["Response ready", "blue"],
    report_failed: [reviewReasonLabel("report_failed"), "red"],
    lead_working: ["Working", "green"],
    session_working: ["Working", "green"],
    waiting_author: ["Waiting on author", "amber"],
    discussion_update: ["Follow-up ready", "blue"],
    decision_required: ["Review ready", "blue"],
  };
  const metadata = session?.metadata;
  const archived = reason === "closed_mr";
  const state = archived
    ? review.focusedReportReviewedSha
      ? known.report_ready
      : undefined
    : reason
      ? (known[reason] ?? [readable(reason), ""])
      : undefined;
  const reportedStatus = !state && metadata?.status;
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
      {state && <span className={`drawer-state badge ${state[1]}`}>{state[0]}</span>}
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
