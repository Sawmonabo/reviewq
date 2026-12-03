import type { MergeRequestRow } from "../../api/generated/queue";
import { providers } from "../../api/providers";

export function ReviewBadges({
  review,
}: {
  readonly review: Pick<MergeRequestRow, "personalApproval" | "ourComments" | "unreadReplies">;
}) {
  return (
    <span className="review-evidence">
      {review.personalApproval && (
        <span className="row-tag" data-review-kind="awaiting_merge">
          You approved
        </span>
      )}
      {review.ourComments > 0 && (
        <span
          className="row-tag"
          data-review-kind="commented"
          title={`${review.ourComments} ${review.ourComments === 1 ? "comment" : "comments"} posted on ${providers().gitHosting.name} by your configured review accounts`}
        >
          Commented · {review.ourComments}
        </span>
      )}
      {review.unreadReplies > 0 && (
        <span
          className="row-tag"
          data-review-kind="thread_reply"
          title={`Unread replies in ${providers().gitHosting.name} discussions you commented on`}
        >
          New {review.unreadReplies === 1 ? "reply" : "replies"} · {review.unreadReplies}
        </span>
      )}
    </span>
  );
}
