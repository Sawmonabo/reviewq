import type { NotificationPage } from "../api/generated/notifications";
import { Icon } from "../components/Icon";
import { Wordmark } from "../components/Wordmark";
import { views } from "./selection";
import type { Route } from "./selection";

export function Rail({
  small,
  view: current,
  unread,
  draftsFull,
  onMove,
  onToggle,
  onSettings,
  onDrafts,
}: {
  readonly small: boolean;
  readonly view: Route["view"];
  readonly unread: { readonly data?: Pick<NotificationPage, "unreadMrCount"> | undefined };
  readonly draftsFull: boolean;
  readonly onMove: (route: Route) => void;
  readonly onToggle: () => void;
  readonly onSettings: () => void;
  readonly onDrafts: () => void;
}) {
  return (
    <aside className="rail" aria-label="Workspace navigation">
      <div className="rail-heading">
        <div className="rail-brand" aria-label="ReviewQ">
          {small ? (
            <img className="brand-monogram" src="/icon.svg" width={32} height={32} alt="" />
          ) : (
            <>
              <Wordmark />
              <small>Agentic Code reviews</small>
            </>
          )}
        </div>
      </div>
      <button
        type="button"
        className="rail-collapse"
        aria-label={small ? "Expand sidebar" : "Collapse sidebar"}
        aria-expanded={!small}
        onClick={onToggle}
      >
        <span aria-hidden="true">
          <svg viewBox="0 0 24 24">
            <path d="m14 7-5 5 5 5" />
          </svg>
        </span>
      </button>
      <nav aria-label="Workspace">
        {views.map(({ view, label }) => (
          <button
            type="button"
            key={view}
            className={`rail-item ${view === "notifications" ? "rail-notifications" : ""}`}
            title={small ? label : undefined}
            aria-label={label}
            aria-current={view === current ? "page" : undefined}
            onClick={() => onMove({ view, tab: "overview" })}
          >
            <NavIcon view={view} />
            <span className="rail-label">{label}</span>
            {view === "notifications" && (
              <span
                className="rail-count"
                aria-label={
                  unread.data === undefined
                    ? "Unread review count unavailable"
                    : `${unread.data.unreadMrCount} unread reviews`
                }
              >
                {unread.data?.unreadMrCount ?? "—"}
              </span>
            )}
          </button>
        ))}
        <button
          type="button"
          className="rail-item rail-settings"
          title={small ? "Settings" : undefined}
          aria-label="Settings"
          onClick={onSettings}
        >
          <NavIcon view="settings" />
          <span className="rail-label">Settings</span>
        </button>
        {draftsFull && (
          <button type="button" className="rail-item" onClick={onDrafts} title="Draft storage full">
            <Icon name="inbox" />
            <span className="rail-label">Draft storage full</span>
          </button>
        )}
      </nav>
    </aside>
  );
}

function NavIcon({ view }: { readonly view: Route["view"] | "settings" }) {
  return (
    <svg
      className="rail-symbol"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      aria-hidden="true"
    >
      {view === "queue" ? (
        <>
          <rect x="4" y="4" width="6" height="6" rx="1" />
          <rect x="14" y="4" width="6" height="6" rx="1" />
          <rect x="4" y="14" width="6" height="6" rx="1" />
          <rect x="14" y="14" width="6" height="6" rx="1" />
        </>
      ) : view === "runs" ? (
        <>
          <rect x="3" y="4" width="18" height="16" rx="3" />
          <path d="m10 8 6 4-6 4Z" />
        </>
      ) : view === "notifications" ? (
        <>
          <path d="M6 9a6 6 0 0 1 12 0v5l2 3H4l2-3Z" />
          <path d="M10 21h4" />
        </>
      ) : (
        <>
          <circle cx="12" cy="12" r="3" />
          <path d="m9 3-1 3-3 1-2 3 2 2-1 3 3 2 3-1 2 2 3-2 1-3 3-1-1-4-3-1-1-3Z" />
        </>
      )}
    </svg>
  );
}
