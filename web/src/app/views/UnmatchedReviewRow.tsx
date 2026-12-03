import type { UnmatchedTicket } from "../../api/generated/queue";
import { providers } from "../../api/providers";
import { Icon } from "../../components/Icon";
import { ReviewPerson } from "./ReviewPerson";

export function UnmatchedReviewRow({
  row,
  selected = false,
  disabled = false,
  onOpen,
}: {
  readonly row: UnmatchedTicket;
  readonly selected?: boolean;
  readonly disabled?: boolean;
  readonly onOpen: () => void;
}) {
  return (
    <button
      type="button"
      className="review-row"
      aria-current={selected || undefined}
      disabled={disabled}
      onClick={onOpen}
    >
      <div className="review-main">
        <div className="row-top">
          <span className="ticket-key">{row.key}</span>
          <span>{`${providers().issueTracker.shortName} ticket`}</span>
          <span className="row-tag">{row.status}</span>
        </div>
        <strong className="row-title">{row.title}</strong>
        <div className="row-foot">
          <span className="row-tag" data-review-kind="thread_reply">
            <Icon name="warning" size={12} /> No matching MR
          </span>
        </div>
      </div>
      <ReviewPerson name={row.assignee ?? undefined} role="Assignee" arrow />
    </button>
  );
}
