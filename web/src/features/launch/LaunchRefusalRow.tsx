import type { RowAction } from "./launch-actions";
import { launchReason, refusalState } from "./launch-row-state";
import { LaunchRow } from "./LaunchRow";
import type { PendingLaunch } from "./pending-launches";

/** The row of a start the service refused, which saved nothing. */
export function LaunchRefusalRow({
  item,
  error,
  actions,
}: {
  readonly item: PendingLaunch;
  readonly error: unknown;
  readonly actions?: readonly RowAction[];
}) {
  return (
    <LaunchRow
      item={item}
      status={refusalState(error)}
      why={launchReason(error)}
      {...(actions ? { actions } : {})}
    />
  );
}
