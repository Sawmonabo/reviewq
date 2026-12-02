import type { ReactNode } from "react";
import { ActionMenu } from "../components/ActionMenu";
import { Icon } from "../components/Icon";
import { BrowserAlertsButton } from "../features/notifications/BrowserAlertsButton";
import type { LaunchMode } from "../features/launch/launch-target";
import { WorkspaceWarning } from "./connection/WorkspaceWarning";
import type { WorkspaceConnection } from "./connection/useWorkspaceConnection";
import type { Route } from "./selection";

/**
 * The view's title, with the connection warning when it is given, and its actions: the
 * `selection` actions while selecting, else the "New review" menu.
 */
export function WorkspaceTitle({
  view,
  title,
  warning,
  selection,
  onLaunch,
  onSelect,
  onDrafts,
}: {
  readonly view: Route["view"];
  readonly title: string;
  readonly warning: WorkspaceConnection | undefined;
  readonly selection?: ReactNode;
  readonly onLaunch: (mode: LaunchMode) => void;
  readonly onSelect: () => void;
  readonly onDrafts: () => void;
}) {
  return (
    <header className="workspace-title" data-view={view}>
      <div className="workspace-title-context">
        {view !== "notifications" && <p>Your workspace</p>}
        {warning && <WorkspaceWarning connection={warning} />}
      </div>
      <h1 id="view-title" tabIndex={-1}>
        {title}
      </h1>
      <div className={selection ? "actions workspace-selection" : "actions"}>
        {view === "notifications" && <BrowserAlertsButton />}
        {view !== "notifications" &&
          (selection ?? (
            <ActionMenu
              label="New review"
              contentClassName="workspace-action-menu"
              trigger={
                <span className="button-label">
                  New review <Icon name="chevron" size={12} />
                </span>
              }
              items={[
                { label: "Review MR", run: () => onLaunch("pick") },
                { label: "Select MRs", run: onSelect },
                { label: "Register run", run: () => onLaunch("register") },
                { label: "Pending launches", run: () => onLaunch("receipts") },
              ]}
            />
          ))}
        {!selection && view === "queue" && (
          <button type="button" className="workspace-drafts" onClick={onDrafts}>
            <Icon name="inbox" size={14} /> Unsent drafts
          </button>
        )}
      </div>
    </header>
  );
}
