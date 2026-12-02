import type { ReactNode } from "react";
import type {
  FocusedActivity,
  MergeRequestRow,
  QueueStatus,
  StageReason,
} from "../../api/generated";
import { providerLabel } from "../../api/providers";
import { Icon } from "../../components/Icon";
import { reviewReasonLabel } from "../../lib/presentation";
import { ReviewBadges } from "./ReviewBadges";
import { ReviewPerson } from "./ReviewPerson";

/** The tag kind each agent activity is drawn with, so a renamed reason fails the build. */
const ACTIVITY_KIND: Readonly<Record<FocusedActivity, StageReason | "idle" | "working">> = {
  idle: "idle",
  working: "working",
  blocked: "agent_input",
  failed: "agent_failed",
};

export function ReviewRow({
  row,
  selected,
  onOpen,
  selection,
  detail,
  disabled = false,
}: {
  readonly row: MergeRequestRow;
  readonly selected: boolean;
  readonly onOpen: () => void;
  readonly selection?: { readonly checked: boolean; readonly onToggle: () => void };
  readonly detail?: ReactNode;
  readonly disabled?: boolean;
}) {
  const status = row.reasonKind ?? row.queueState;
  const tracked = row.registeredLeadCount > 0;
  const currentReport = row.fullMrReviewedSha === row.sourceSha;
  const changed = row.mrState === "open" && row.fullMrReviewedSha && !currentReport;
  const showReason =
    (tracked || status !== "needs_review") &&
    !(row.mrState === "open" && activityStatusShown(status, row.focusedActivity)) &&
    row.currentDisposition !== status &&
    !(currentReport && status === "report_ready") &&
    !(changed && status === "followup");
  return (
    <button
      type="button"
      className="review-row"
      aria-current={(!selection && selected) || undefined}
      role={selection ? "checkbox" : undefined}
      aria-checked={selection?.checked}
      aria-label={
        selection
          ? `Select ${row.tickets.map((ticket) => ticket.key).join(" · ") || row.projectPath} · !${row.iid}`
          : undefined
      }
      disabled={disabled}
      onClick={selection?.onToggle ?? onOpen}
    >
      {selection && (
        <span className="row-checkbox" aria-hidden="true">
          {selection.checked && <Icon name="check" size={13} />}
        </span>
      )}
      <div className="review-main">
        <div className="row-top">
          {row.tickets.length > 0 && (
            <span className="ticket-key">
              {row.tickets.map((ticket) => ticket.key).join(" · ")}
            </span>
          )}
          <span className="mr-id" title={row.projectPath}>
            {row.projectPath.split("/").at(-1)} !{row.iid}
          </span>
          {row.own && <span className="row-tag">Yours</span>}
          {row.draft && <span className="row-tag">Draft</span>}
          <ReviewBadges review={row} />
        </div>
        <strong className="row-title">{row.tickets[0]?.title || row.title}</strong>
        <div className="row-foot">
          {row.focusedProvider && (
            <span className="provider-pill">{providerLabel(row.focusedProvider)}</span>
          )}
          {!tracked && <span>No review run started</span>}
          <ReviewActivityBadge review={row} />
          {showReason && (
            <span className="row-tag" data-review-kind={status}>
              {reviewReasonLabel(status)}
            </span>
          )}
          {currentReport && (
            <span className="row-tag" data-review-kind="report_ready">
              Agent report ready
            </span>
          )}
          {row.currentDisposition && row.currentDisposition !== "needs_review" && (
            <span className="local-review-decision" data-review-kind={row.currentDisposition}>
              {row.currentDisposition === "reviewed" ? "✓ Reviewed" : "Waiting on author"}
            </span>
          )}
          {changed && (
            <span className="row-tag" data-review-kind="code_changed">
              New commits need review
            </span>
          )}
          {row.unreadNonReplyCount > 0 && (
            <span className="row-tag unread-updates" data-review-kind="updates">
              {row.unreadNonReplyCount} {row.unreadReplies > 0 ? "other updates" : "unread"}
            </span>
          )}
          {detail}
        </div>
      </div>
      <ReviewPerson
        name={row.author?.label}
        role="Author"
        updatedAt={row.updatedAt}
        arrow={!selection}
      />
    </button>
  );
}

function ReviewActivityBadge({ review }: { readonly review: MergeRequestRow }) {
  const phase = review.focusedActivity;
  if (review.mrState !== "open" || !phase) return null;
  return (
    <span className="activity-status" data-review-kind={ACTIVITY_KIND[phase]}>
      {
        {
          idle: "Idle",
          working: "Working",
          blocked: review.reasonKind === "agent_input" ? "Awaiting input" : "Blocked",
          failed: "Agent failed",
        }[phase]
      }
    </span>
  );
}

/** Whether the activity badge already says what the reason tag would. */
function activityStatusShown(status: StageReason | QueueStatus, activity: FocusedActivity | null) {
  return (
    activity !== null &&
    activity !== "idle" &&
    (ACTIVITY_KIND[activity] === status ||
      (activity === "working" && (status === "lead_working" || status === "session_working")))
  );
}
