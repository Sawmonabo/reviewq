import { useRef, useState } from "react";
import type { MouseEvent } from "react";
import { ActionMenu } from "../../components/ActionMenu";
import type { RowAction } from "./launch-actions";
import type { LaunchRowState } from "./launch-row-state";
import { ROW_STATES } from "./launch-row-state";
import type { PendingLaunch } from "./pending-launches";

/** The space between a row's pop-up and the tags, in pixels. */
const MENU_GAP = 8;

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
  readonly status: LaunchRowState;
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
  const name = `${[item.label, item.title].filter(Boolean).join(" ")}, ${ROW_STATES[status].label}`;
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

function LaunchBadge({ status }: { readonly status: LaunchRowState }) {
  const badge = ROW_STATES[status];
  return (
    <span className={badge.tone ? `badge ${badge.tone}` : "badge"}>
      {(status === "starting" || status === "checking") && (
        <i className="launch-spin" aria-hidden="true" />
      )}
      {badge.label}
    </span>
  );
}

/** The modal dialog `node` is in, which a pop-up opens inside to show above it. */
function modalOf(node: Element | null) {
  const dialog = node?.closest("dialog");
  return dialog?.matches(":modal") ? dialog : undefined;
}
