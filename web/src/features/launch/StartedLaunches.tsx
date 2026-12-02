import type { Attempt, Edit, Open, Retriable } from "./launch-actions";
import { refusedActions } from "./launch-actions";
import { refusalState } from "./launch-row-state";
import type { LaunchTarget } from "./launch-target";
import { LaunchReceiptCard } from "./LaunchReceiptCard";
import { LaunchRefusalRow } from "./LaunchRefusalRow";
import { LaunchRows } from "./LaunchRows";
import { useLaunchRowStates } from "./useLaunchRowStates";

/** The launches the panel started, in the order of `targets`, under their count. */
export function StartedLaunches({
  attempts,
  targets,
  onOpen,
  onRetry,
  onEdit,
  onGone,
}: {
  readonly attempts: readonly Attempt[];
  readonly targets: readonly LaunchTarget[];
  readonly onOpen: Open;
  readonly onRetry: (item: Retriable) => void;
  readonly onEdit: Edit;
  readonly onGone: (submissionId: string) => void;
}) {
  const [statuses, report] = useLaunchRowStates();
  // Starts answer in any order; their rows keep the order of the targets.
  const place = (attempt: Attempt) =>
    targets.findIndex((target) => target.reviewId === attempt.item.reviewId);
  return (
    <LaunchRows
      statuses={attempts.flatMap(({ item, state }) =>
        state.kind === "refused"
          ? [refusalState(state.error)]
          : (statuses.get(item.submissionId) ?? []),
      )}
    >
      {[...attempts]
        .sort((first, second) => place(first) - place(second))
        .map(({ item, state }) =>
          state.kind === "refused" ? (
            <LaunchRefusalRow
              key={item.submissionId}
              item={item}
              error={state.error}
              actions={refusedActions(item, onRetry, onEdit)}
            />
          ) : (
            <LaunchReceiptCard
              key={item.submissionId}
              item={item}
              onOpen={onOpen}
              initialReceipt={state.kind === "answered" ? state.receipt : undefined}
              onStatus={report}
              onGone={() => onGone(item.submissionId)}
              onRetry={onRetry}
              onEdit={onEdit}
            />
          ),
        )}
    </LaunchRows>
  );
}
