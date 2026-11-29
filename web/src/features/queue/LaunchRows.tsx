import { useCallback, useState } from "react";
import type { ReactNode } from "react";
import { ApiResponseError } from "../../api/client";
import { describeError } from "../../lib/presentation";
import type { PendingLaunch } from "./pending-launches";
import type { LaunchTarget } from "./types";

/** Where one launch stands, as its row shows it. */
export type LaunchStatus =
  "running" | "starting" | "checking" | "queued" | "changed" | "rejected" | "unconfirmed";

const BADGES: Record<LaunchStatus, { readonly label: string; readonly tone: string }> = {
  running: { label: "Running", tone: "green" },
  starting: { label: "Starting", tone: "blue" },
  checking: { label: "Checking", tone: "" },
  queued: { label: "Queued", tone: "" },
  changed: { label: "Changed", tone: "amber" },
  rejected: { label: "Rejected", tone: "red" },
  unconfirmed: { label: "Unconfirmed", tone: "amber" },
};

/** The status of a launch the service refused: changed when the MR moved since the preview. */
export function refusalStatus(error: unknown): LaunchStatus {
  return error instanceof ApiResponseError && error.code === "stale_revision"
    ? "changed"
    : "rejected";
}

/** The latest status each row reported, by submission ID. */
export function useLaunchStatuses() {
  const [known, setKnown] = useState<ReadonlyMap<string, LaunchStatus>>(() => new Map());
  const report = useCallback((submissionId: string, status: LaunchStatus) => {
    setKnown((values) =>
      values.get(submissionId) === status ? values : new Map(values).set(submissionId, status),
    );
  }, []);
  return [known, report] as const;
}

/** Rows of launches under a slim count of each state, when `statuses` holds any. */
export function LaunchRows({
  statuses = [],
  children,
}: {
  readonly statuses?: readonly LaunchStatus[];
  readonly children: ReactNode;
}) {
  const count = (...values: LaunchStatus[]) =>
    statuses.filter((status) => values.includes(status)).length;
  const groups = [
    { label: "running", tone: "ok", value: count("running") },
    { label: "starting", tone: "go", value: count("starting", "checking") },
    { label: "queued", tone: "wait", value: count("queued") },
    { label: "need you", tone: "bad", value: count("changed", "rejected", "unconfirmed") },
  ].filter((group) => group.value > 0);
  return (
    <div className="launch-progress">
      {groups.length > 0 && (
        <div className="launch-summary">
          <div className="launch-bar" aria-hidden="true">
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

function LaunchBadge({ status }: { readonly status: LaunchStatus }) {
  const badge = BADGES[status];
  return (
    <span className={badge.tone ? `badge ${badge.tone}` : "badge"} role="status">
      {(status === "starting" || status === "checking") && (
        <i className="launch-spin" aria-hidden="true" />
      )}
      {badge.label}
    </span>
  );
}

/** One launch's row. With `onOpen` the whole row is the control that opens its run. */
export function LaunchRow({
  item,
  status,
  why,
  onOpen,
  children,
}: {
  readonly item: PendingLaunch;
  readonly status: LaunchStatus;
  readonly why?: string | undefined;
  readonly onOpen?: (() => void) | undefined;
  readonly children?: ReactNode;
}) {
  const className = why ? "launch-row with-why" : "launch-row";
  const content = (
    <>
      <span className="launch-row-key">{item.label}</span>
      <span className="launch-row-title truncate">{item.title}</span>
      <span className="launch-row-end">
        <LaunchBadge status={status} />
        {children}
      </span>
      {why && <span className="launch-row-why">{why}</span>}
    </>
  );
  return (
    <li title={`Submission ${item.submissionId}`}>
      {onOpen ? (
        <button
          type="button"
          className={className}
          aria-label={`Open ${item.title}`}
          onClick={onOpen}
        >
          {content}
        </button>
      ) : (
        <div className={className}>{content}</div>
      )}
    </li>
  );
}

/** The row of a start the service refused, which saved nothing. */
export function LaunchRefusalRow({
  item,
  error,
}: {
  readonly item: PendingLaunch;
  readonly error: unknown;
}) {
  return <LaunchRow item={item} status={refusalStatus(error)} why={describeError(error)} />;
}

/** What a row names its merge request by: its first ticket's key, or else `!iid`. */
export function targetLabel(target: LaunchTarget) {
  return target.tickets[0]?.key ?? `!${target.iid}`;
}
