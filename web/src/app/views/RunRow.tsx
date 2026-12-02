import type { ReactNode } from "react";
import type { RunCard } from "../../api/generated";
import { providerLabel } from "../../api/providers";
import { Icon } from "../../components/Icon";
import { formatActivityTime, reviewReasonLabel } from "../../lib/presentation";
import { ReviewBadges } from "./ReviewBadges";

export function RunRow({
  row,
  selected,
  disabled = false,
  onOpen,
  onReason,
  selection,
  archiveDetails,
}: {
  readonly row: RunCard;
  readonly selected: boolean;
  readonly disabled?: boolean;
  readonly onOpen: () => void;
  readonly onReason?: (() => void) | undefined;
  readonly selection?: { readonly checked: boolean; readonly onToggle: () => void };
  readonly archiveDetails?: ReactNode;
}) {
  const kind = row.mrState === "open" ? row.reasonKind : "archived";
  const label = runRowLabel(row);
  const launch = row.focusedLaunch;
  const metadata = [
    row.focusedProvider && providerLabel(row.focusedProvider),
    launch?.observedModel ||
      (launch?.requestedModel && `Requested model: ${launch.requestedModel}`) ||
      (row.focusedProvider && "Model not reported"),
    launch?.observedEffort ||
      (launch?.requestedEffort && `Requested effort: ${launch.requestedEffort}`),
    row.focusedReportReviewedSha && `Report reviewed ${row.focusedReportReviewedSha.slice(0, 8)}`,
  ].filter(Boolean);
  return (
    <article className="run-card">
      <button
        type="button"
        className="run-card-open"
        disabled={disabled}
        aria-current={(!selection && selected) || undefined}
        role={selection ? "checkbox" : undefined}
        aria-checked={selection?.checked}
        aria-label={
          selection
            ? `Select ${row.tickets.map((ticket) => ticket.key).join(" · ") || row.projectPath} · !${row.iid}`
            : undefined
        }
        onClick={selection?.onToggle ?? onOpen}
      >
        <div className="run-card-head">
          {selection && (
            <span className="row-checkbox" aria-hidden="true">
              {selection.checked && <Icon name="check" size={13} />}
            </span>
          )}
          {row.tickets.length > 0 && (
            <span className="ticket-key">
              {row.tickets.map((ticket) => ticket.key).join(" · ")}
            </span>
          )}
          <span>!{row.iid}</span>
          <span>
            {row.runIds.length} {row.runIds.length === 1 ? "run" : "runs"}
          </span>
          <ReviewBadges review={row} />
          {row.runStage === "working" && row.hasAgentQuestions && (
            <span className="row-tag" data-review-kind="agent_input">
              Question pending
            </span>
          )}
          {label && (!onReason || Boolean(selection)) && (
            <span className="row-tag run-reason" data-review-kind={kind}>
              {label}
            </span>
          )}
        </div>
        <h3>{row.tickets[0]?.title || row.title}</h3>
        <p className="run-card-project">
          {row.focusedLeadName ?? `${row.projectPath} !${row.iid}`}
        </p>
        {row.registeredProviders.length > 1 && (
          <div className="actions" aria-label="Registered lead providers">
            <span className="provider-pill">
              {row.registeredProviders.map(providerLabel).join(" · ")}
            </span>
          </div>
        )}
        <div className="run-card-footer">
          <span>{metadata.join(" · ")}</span>
          <span>
            {archiveDetails ??
              (row.lastActivityAt && (
                <time dateTime={row.lastActivityAt}>{formatActivityTime(row.lastActivityAt)}</time>
              ))}
          </span>
        </div>
      </button>
      {label && onReason && !selection && (
        <button
          type="button"
          className="row-tag run-reason run-reason-filter"
          data-review-kind={kind}
          aria-label={`Filter by ${label}`}
          onClick={onReason}
        >
          {label}
        </button>
      )}
    </article>
  );
}

/** The run's tag: merged and closed reviews say so, and a review awaiting merge says only that. */
function runRowLabel(row: RunCard) {
  if (row.mrState === "merged") return "Merged";
  if (row.mrState === "closed") return "Closed";
  if (!row.reasonKind) return undefined;
  return row.reasonKind === "awaiting_merge" ? "Awaiting merge" : reviewReasonLabel(row.reasonKind);
}
