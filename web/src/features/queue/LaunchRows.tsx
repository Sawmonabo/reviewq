import { useCallback, useRef, useState } from "react";
import type { MouseEvent, ReactNode } from "react";
import { ApiResponseError } from "../../api/client";
import type { Waiting } from "../../api/generated/contracts/launch";
import { ActionMenu } from "../../components/ActionMenu";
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

/**
 * The short reason a row gives for a final refusal, by its code; nothing else has one. On the
 * launch routes `precondition_failed` means the agent's launcher, model list or skill list, or
 * the MR project's checkout, is not set up; `stale_revision` that the MR, the settings, the
 * chosen model or skill, or the review's place in the queue changed; `conflict` that the MR is
 * no longer open, its checkout moved, the skill name matches two skills, or the submission was
 * sent with another request or cancelled; a start's `not_found` that the review is not in the
 * queue; and a final `unavailable` that the GitLab address, the agent or Git answers the same
 * way each time.
 */
const REASONS: Readonly<Partial<Record<string, string>>> = {
  stale_revision: "MR or setup changed since preview",
  precondition_failed: "Agent or project checkout not set up",
  not_connected: "GitLab not connected",
  expired: "Not started within a day",
  invalid_request: "Options or setup not valid",
  conflict: "Conflicts with MR, checkout, skills or earlier start",
  unauthorized: "Session expired, reload the page",
  forbidden: "Not allowed by ReviewQ or GitLab",
  not_found: "Review no longer in the queue",
  unavailable: "GitLab, agent or Git not usable",
  internal: "ReviewQ hit an error",
};

/** What a queued row says it waits out, when a passing failure holds it. */
const WAITING: Readonly<Record<Waiting, string>> = {
  codex: "Waiting for Codex",
  claude: "Waiting for Claude Code",
  gitlab: "Waiting for GitLab",
  reviewq: "ReviewQ busy",
};

/** What a queued row says it waits out, if anything holds it. */
export function waitingReason(waiting: Waiting | undefined) {
  return waiting && WAITING[waiting];
}

/** What a launch's row says about the final refusal `error`, if anything. */
export function launchReason(error: unknown): string | undefined {
  return error instanceof ApiResponseError ? REASONS[error.code] : undefined;
}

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

/**
 * Rows of launches under a slim count of each state they are known to be in; a row not read
 * yet counts in none. With `statuses` the count is also one polite live region.
 */
export function LaunchRows({
  statuses,
  children,
}: {
  readonly statuses?: readonly LaunchStatus[];
  readonly children: ReactNode;
}) {
  const count = (...values: LaunchStatus[]) =>
    (statuses ?? []).filter((status) => values.includes(status)).length;
  const groups = [
    { label: "running", tone: "ok", value: count("running") },
    { label: "starting", tone: "go", value: count("starting") },
    { label: "queued", tone: "wait", value: count("queued") },
    { label: "need you", tone: "bad", value: count("changed", "rejected", "unconfirmed") },
  ].filter((group) => group.value > 0);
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

function LaunchBadge({ status }: { readonly status: LaunchStatus }) {
  const badge = BADGES[status];
  return (
    <span className={badge.tone ? `badge ${badge.tone}` : "badge"}>
      {(status === "starting" || status === "checking") && (
        <i className="launch-spin" aria-hidden="true" />
      )}
      {badge.label}
    </span>
  );
}

/** One thing a row's pop-up does, named for the row it acts on. */
export type RowAction = {
  readonly label: string;
  readonly run: () => void;
  readonly disabled?: boolean;
};

/** The space between a row's pop-up and the tags, in pixels. */
const MENU_GAP = 8;

/** The modal dialog `node` is in, which a pop-up opens inside to show above it. */
function modalOf(node: Element | null) {
  const dialog = node?.closest("dialog");
  return dialog?.matches(":modal") ? dialog : undefined;
}

/**
 * One launch's row. With `onOpen` the whole row is the control that opens its run; with
 * `actions` it opens a pop-up of them under the row, left of every row's tag, and a right-click
 * opens the same pop-up at the pointer. Either way it is named by its key, title and state. Its
 * hover title holds the full title, then the submission ID.
 */
export function LaunchRow({
  item,
  status,
  why,
  onOpen,
  actions = [],
}: {
  readonly item: PendingLaunch;
  readonly status: LaunchStatus;
  readonly why?: string | undefined;
  readonly onOpen?: (() => void) | undefined;
  readonly actions?: readonly RowAction[];
}) {
  const className = why ? "launch-row with-why" : "launch-row";
  const row = useRef<HTMLLIElement>(null);
  const button = useRef<HTMLButtonElement>(null);
  const [place, setPlace] = useState<{
    readonly container: HTMLElement | undefined;
    readonly boundary: Element | null;
    readonly offset: number;
  }>();
  const [pointer, setPointer] = useState<{ readonly x: number; readonly y: number }>();
  const key = item.label ?? item.title;
  const name = `${[item.label, item.title].filter(Boolean).join(" ")}, ${BADGES[status].label}`;
  const items = actions.map((action) => ({ ...action, name: `${action.label} ${key}` }));
  /** Where the pop-up goes: inside the row's dialog, and right-aligned left of the widest tag. */
  function measure() {
    const list = row.current?.closest("ul");
    const right = button.current?.getBoundingClientRect().right ?? 0;
    const tags = [...(list?.querySelectorAll(".launch-row-end") ?? [])].map(
      (tag) => tag.getBoundingClientRect().left,
    );
    setPlace({
      container: modalOf(row.current),
      boundary: row.current?.closest("dialog, .work-pane") ?? null,
      offset: tags.length ? right - Math.min(...tags) + MENU_GAP : 0,
    });
  }
  function openAtPointer(event: MouseEvent<HTMLLIElement>) {
    if (!items.length) return;
    event.preventDefault();
    measure();
    setPointer({ x: event.clientX, y: event.clientY });
  }
  const content = (
    <>
      <span className="launch-row-key">{item.label}</span>
      <span className="launch-row-title truncate">{item.title}</span>
      <span className="launch-row-end">
        <LaunchBadge status={status} />
      </span>
      {why && <span className="launch-row-why">{why}</span>}
    </>
  );
  const menu = {
    contentClassName: "workspace-action-menu launch-row-menu",
    items,
    container: place?.container,
  };
  return (
    <li
      ref={row}
      title={`${item.title}\nSubmission ${item.submissionId}`}
      onContextMenu={openAtPointer}
    >
      {pointer && (
        <ActionMenu
          {...menu}
          label={`Actions for ${name}`}
          trigger={null}
          triggerClassName="launch-row-pointer"
          triggerStyle={{ left: pointer.x, top: pointer.y }}
          open
          onOpenChange={(open) => {
            if (!open) setPointer(undefined);
          }}
          placement={{
            align: "start",
            sideOffset: 2,
            collisionBoundary: place?.boundary,
            // Closed, it hands focus back to the row rather than to the pointer's anchor.
            onCloseAutoFocus: (event) => {
              event.preventDefault();
              button.current?.focus();
            },
          }}
        />
      )}
      {items.length > 0 ? (
        <ActionMenu
          {...menu}
          label={name}
          trigger={content}
          triggerClassName={className}
          triggerRef={button}
          onOpenChange={(open) => {
            if (open) measure();
          }}
          placement={{
            align: "end",
            alignOffset: place?.offset ?? 0,
            sideOffset: 2,
            collisionBoundary: place?.boundary,
          }}
        />
      ) : onOpen ? (
        <button type="button" className={className} aria-label={`Open ${name}`} onClick={onOpen}>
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
  actions,
}: {
  readonly item: PendingLaunch;
  readonly error: unknown;
  readonly actions?: readonly RowAction[];
}) {
  return (
    <LaunchRow
      item={item}
      status={refusalStatus(error)}
      why={launchReason(error)}
      {...(actions ? { actions } : {})}
    />
  );
}

/** What a row names its merge request by: its first ticket's key, or else `!iid`. */
export function targetLabel(target: LaunchTarget) {
  return target.tickets[0]?.key ?? `!${target.iid}`;
}
