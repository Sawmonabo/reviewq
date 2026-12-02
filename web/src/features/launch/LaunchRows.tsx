import type { ReactNode } from "react";
import type { LaunchRowState } from "./launch-row-state";
import { ROW_STATES } from "./launch-row-state";

/**
 * Rows of launches under a slim count of each state they are known to be in; a row not read
 * yet counts in none. With `statuses` the count is also one polite live region.
 */
export function LaunchRows({
  statuses,
  children,
}: {
  readonly statuses?: readonly LaunchRowState[];
  readonly children: ReactNode;
}) {
  const groups = [...new Set(Object.values(ROW_STATES).map((state) => state.group))].flatMap(
    (group) => {
      if (!group) return [];
      const value = (statuses ?? []).filter((status) => ROW_STATES[status].group === group).length;
      return value > 0 ? [{ ...group, value }] : [];
    },
  );
  return (
    <div className="launch-progress">
      {statuses && (
        <span className="sr-only" role="status">
          {groups.map((group) => `${group.value} ${group.label}`).join(", ")}
        </span>
      )}
      {groups.length > 0 && (
        <div className="launch-summary" aria-hidden="true">
          <div className="launch-bar">
            {groups.map((group) => (
              <i key={group.tone} className={group.tone} style={{ flex: group.value }} />
            ))}
          </div>
          <div className="launch-counts">
            {groups.map((group) => (
              <span key={group.tone} className={group.tone}>
                <b>{group.value}</b> {group.label}
              </span>
            ))}
          </div>
        </div>
      )}
      <ul className="launch-rows">{children}</ul>
    </div>
  );
}
