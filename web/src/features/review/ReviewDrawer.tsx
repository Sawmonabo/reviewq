import { Suspense, useEffect, useMemo, useRef, useState } from "react";
import type { ReactNode } from "react";
import { followupEnrollment, readOverview, readRecovery } from "../../api/review";
import type { ResultSummary } from "../../api/generated/followups";
import type { Tab } from "../../api/generated/notifications";
import type { MergeRequestRow, ReviewOverview } from "../../api/generated/queue";
import type { RunDetail, SessionSummary } from "../../api/generated/sessions";
import { agentShortLabel, providers } from "../../api/providers";
import { ActionMenu } from "../../components/ActionMenu";
import { DiagramCache, DiagramCacheContext } from "../../components/markdown/diagram-cache";
import { Icon } from "../../components/Icon";
import { PanelBoundary } from "../../components/PanelBoundary";
import { Empty } from "../../components/Empty";
import { Loading } from "../../components/Loading";
import { Notice } from "../../components/Notice";
import { useCursorTrail } from "../../hooks/useCursorTrail";
import { useResource } from "../../hooks/useResource";
import { DRAWER_BODY } from "../../lib/drawer-scroller";
import type { DraftStore } from "../../lib/drafts";
import { formatActivityTime, readable, reasonLabel, safeUrl } from "../../lib/presentation";
import AgentPanel from "./AgentPanel";
import { captureAttention } from "./drawer/attention";
import type { AttentionSnapshot } from "./drawer/attention";
import { DrawerSummary } from "./drawer/DrawerSummary";
import { RunPicker } from "./drawer/RunPicker";
import { useReviewActions } from "./drawer/useReviewActions";
import { ReviewOverviewPane } from "./ReviewOverviewPane";
import { ReviewAttention } from "./ReviewAttention";
import type { SessionSelection } from "./session-selection";
import Changes from "./changes/Changes";
import { ChangesMonitor } from "./changes/ChangesMonitor";
import Findings from "./report/Findings";
import SessionResult from "./transcript/SessionResult";
import { useSessionResult } from "./transcript/useSessionResult";
import { useDrawerScroll } from "./useDrawerScroll";
import "./review.css";

type Props = {
  readonly overview: ReviewOverview;
  readonly run: RunDetail | undefined;
  readonly session: SessionSummary | undefined;
  readonly requestedRun: string | undefined;
  readonly requestedSession: string | undefined;
  readonly onDefaultRun: () => void;
  readonly selection: SessionSelection;
  readonly tab: Tab;
  readonly drafts: DraftStore;
  readonly ticket: ReactNode;
  readonly onTab: (tab: Tab) => void;
  readonly onSession: (session: string | undefined, tab?: Tab) => void;
  readonly onRun: (run: string) => void;
  readonly onClose: () => void;
  readonly headerActions?: ReactNode;
  readonly onReload: () => void;
  readonly onLaunch: (mode: "prepare" | "register", targets: readonly MergeRequestRow[]) => void;
  readonly onMonitor: (targets: readonly MergeRequestRow[], pause: boolean) => void;
};

const tabs = [
  ["overview", "Overview"],
  ["agent", "Agent"],
  ["findings", "Findings"],
  ["changes", "Changes"],
] as const;

export default function ReviewDrawer({
  overview,
  run,
  tab,
  session,
  requestedRun,
  requestedSession,
  onDefaultRun,
  selection,
  drafts,
  ticket,
  onTab,
  onSession,
  onRun,
  onClose,
  headerActions,
  onReload,
  onLaunch,
  onMonitor,
}: Props) {
  const { review } = overview;
  const [linkedCheck, setLinkedCheck] = useState<ResultSummary>();
  const runTrail = useCursorTrail();
  const [deliveryScope, setDeliveryScope] = useState<string>();
  const buttonRefs = useRef<Array<HTMLButtonElement | null>>([]);
  const [acknowledgement, setAcknowledgement] = useState<AttentionSnapshot>();
  const child = session && session.sessionKey !== run?.leadSessionKey ? session : undefined;
  const title = child
    ? (child.metadata.name ?? "Subagent")
    : (review.tickets[0]?.title ?? review.title);
  const unavailableSession = Boolean(
    run && !session && !selection.pending && !selection.error && !selection.unavailable,
  );
  const selected =
    !selection.pending && !selection.error && !selection.unavailable && !unavailableSession;
  const canMutate = selected && review.mrState === "open";
  const snapshot = captureAttention(overview);
  const changedSinceCapture =
    !canMutate ||
    !snapshot ||
    !acknowledgement ||
    snapshot.checkpointId !== acknowledgement.checkpointId ||
    snapshot.expectedRevision !== acknowledgement.expectedRevision ||
    snapshot.expectedSettingsRevision !== acknowledgement.expectedSettingsRevision ||
    snapshot.sourceSha !== acknowledgement.sourceSha;
  const source = safeUrl(overview.webUrl);
  const scope = [review.reviewId, run?.runId, session?.sessionKey].join("/");
  const diagrams = useMemo(() => new DiagramCache(scope), [scope]);
  useEffect(() => () => diagrams.clear(), [diagrams]);
  const recovery = useResource(
    `recovery:${scope}`,
    (signal) =>
      run && session && providers().agentFor(session.provider)?.capabilities.recoversLostSession
        ? readRecovery(run.runId, session.sessionKey, signal)
        : Promise.resolve({ data: null, cursor: "" }),
    run
      ? [
          { kind: "session", id: session?.sessionKey ?? run.leadSessionKey },
          { kind: "run", id: run.runId },
        ]
      : [],
  );
  const follows = useResource(
    `monitor:${review.reviewId}`,
    (signal) => followupEnrollment(review.reviewId, signal),
    [{ kind: "followup", id: review.reviewId }],
  );
  const otherRuns = useResource(
    `review-runs:${review.reviewId}:${runTrail.cursor ?? ""}`,
    async (signal) => {
      const cursor = runTrail.cursor;
      if (!cursor) return { data: null, cursor: "" };
      const result = await readOverview(review.reviewId, signal, cursor);
      return { data: result.data.runs, cursor: result.cursor };
    },
  );
  const runs = runTrail.trail.length ? otherRuns.data : overview.runs;
  const monitor = follows.data?.monitor;
  const monitorEnabled = monitor?.state === "enabled";
  const recoveryActive = recovery.data && ["waiting", "queued"].includes(recovery.data.state);
  const disposition =
    overview.decision?.reviewedSha === review.sourceSha ? overview.decision.disposition : null;
  const monitorLead = overview.runs.items.find((item) => item.runId === monitor?.runId);
  const startedAt = overview.runs.items.find((item) => item.runId === run?.runId)?.startedAt;
  const visibleTabs = child
    ? ([
        ["agent", "Conversation"],
        ["findings", "Result"],
      ] as const)
    : tabs;
  const activeTab = child && tab !== "findings" ? "agent" : tab;
  const childTarget = run && child ? { runId: run.runId, sessionKey: child.sessionKey } : undefined;
  const childResult = useSessionResult(
    child &&
      (activeTab === "findings" ||
        child.metadata.status === "failed" ||
        child.metadata.status === "system_error")
      ? childTarget
      : undefined,
  );
  const scrollKey =
    activeTab === "overview" || (activeTab === "findings" && child)
      ? `${scope}/${activeTab}`
      : undefined;
  const { scroller: scrollerRef, content: setReadingContent } = useDrawerScroll(scrollKey);

  const {
    busy,
    outcome,
    commandFor,
    decide,
    confirmAttention,
    stopRecovery,
    checkMonitoredChanges,
  } = useReviewActions({
    overview,
    run,
    session,
    scope,
    selected,
    canMutate,
    snapshot,
    acknowledgement,
    setAcknowledgement,
    changedSinceCapture,
    episode: recovery.data,
    monitor,
    onRecoveryChanged: recovery.retry,
    onMonitorChanged: follows.retry,
    onReload,
  });
  const outcomeMessage = outcome?.key === scope ? outcome.message : undefined;
  const command = outcome?.key === scope ? outcome.terminal : undefined;

  function activate(next: Tab) {
    if (next !== "findings") setLinkedCheck(undefined);
    onTab(next);
  }

  const drawer = (
    <aside className="drawer-surface" data-tab={activeTab} aria-labelledby="review-title">
      <header className="drawer-header">
        <div className="drawer-header-row">
          <div className="drawer-breadcrumb">
            <button
              type="button"
              className="quiet-button ticket-key"
              onClick={() => {
                if (child) onSession(undefined, "overview");
                else onTab("overview");
              }}
            >
              {review.tickets.map((item) => item.key).join(" · ") || `!${review.iid}`}
            </button>
            {review.tickets.length > 0 && (
              <>
                <span aria-hidden="true">/</span>
                {source ? (
                  <a href={source} target="_blank" rel="noreferrer">
                    !{review.iid}
                  </a>
                ) : (
                  <span>!{review.iid}</span>
                )}
              </>
            )}
            {child && (
              <>
                <span aria-hidden="true">›</span>
                <button type="button" className="quiet-button" onClick={() => onSession(undefined)}>
                  Lead review
                </button>
                <span aria-hidden="true">›</span>
                <span>Subagent</span>
              </>
            )}
          </div>
          <div className="actions drawer-actions">
            <ActionMenu
              label="Review actions"
              trigger={<Icon name="more" />}
              contentClassName="review-action-menu"
              items={[
                ...(recoveryActive
                  ? [
                      {
                        label: "Cancel auto-resume",
                        run: () => void stopRecovery(),
                        disabled: !selected || busy,
                      },
                    ]
                  : []),
                {
                  label: "Open in terminal",
                  run: () => void commandFor("open"),
                  disabled: !selected || !session || busy,
                },
                {
                  label: "Copy terminal command",
                  run: () => void commandFor("copy"),
                  disabled: !selected || !session || busy,
                },
                {
                  label: `Open MR in ${providers().gitHosting.name}`,
                  ...(source ? { href: source, target: "_blank", rel: "noreferrer" } : {}),
                  disabled: !source,
                  trailing: <Icon name="external" size={12} />,
                },
                ...(activeTab === "agent" && selected && run && session && !child
                  ? [
                      {
                        label:
                          deliveryScope === scope ? "Hide delivery history" : "Delivery history",
                        run: () => setDeliveryScope(deliveryScope === scope ? undefined : scope),
                      },
                    ]
                  : []),
                ...(review.mrState === "open"
                  ? [
                      {
                        label: monitorEnabled
                          ? "Disable automatic follow-ups for this MR"
                          : "Enable automatic follow-ups for this MR",
                        run: () => onMonitor([review], monitorEnabled),
                        disabled: !canMutate || !follows.data || busy,
                        separatorBefore: true,
                      },
                      ...(monitorEnabled
                        ? [
                            {
                              label: "Manage monitored threads",
                              run: () => onMonitor([review], false),
                              disabled: !canMutate || busy,
                            },
                          ]
                        : []),
                      ...(snapshot
                        ? [
                            {
                              label: "Follow-up handled",
                              run: () => setAcknowledgement(snapshot),
                              disabled: !canMutate || busy,
                              separatorBefore: true,
                            },
                          ]
                        : []),
                      {
                        label: disposition === "reviewed" ? "✓ Review complete" : "Review complete",
                        run: () => void decide("reviewed"),
                        disabled: !canMutate || busy || (disposition === "reviewed" && !snapshot),
                        separatorBefore: !snapshot,
                      },
                      {
                        label:
                          disposition === "waiting_author"
                            ? "✓ Waiting on author"
                            : "Waiting on author",
                        run: () => void decide("waiting_author"),
                        disabled:
                          !canMutate || busy || (disposition === "waiting_author" && !snapshot),
                      },
                      ...(overview.decision?.reviewedSha
                        ? [
                            {
                              label: "Clear local review record",
                              run: () => void decide("needs_review"),
                              disabled: !canMutate || busy,
                            },
                          ]
                        : []),
                    ]
                  : []),
              ]}
            />
            {headerActions}
            <button
              type="button"
              className="icon-button"
              aria-label="Close details"
              title="Close details"
              onClick={onClose}
            >
              <Icon name="close" />
            </button>
          </div>
        </div>
        <div className="drawer-heading">
          <h2 id="review-title" title={title}>
            {title}
          </h2>
          <DrawerSummary
            review={review}
            run={run}
            session={session}
            child={Boolean(child)}
            earlierFailure={Boolean(childResult.data?.failure?.followedByLeadReport)}
          />
        </div>
        {(Boolean(runs?.nextCursor) || runTrail.trail.length > 0) && (
          <div className="actions run-pages">
            {runTrail.trail.length > 0 && (
              <button type="button" onClick={runTrail.back}>
                Previous runs
              </button>
            )}
            {runs?.nextCursor && (
              <button
                type="button"
                onClick={() => {
                  if (runs.nextCursor) runTrail.forward(runs.nextCursor);
                }}
              >
                More runs
              </button>
            )}
          </div>
        )}
        {otherRuns.error && <Notice retry={otherRuns.retry}>{otherRuns.error}</Notice>}
        <div className="drawer-tab-bar">
          <div
            role="tablist"
            aria-label={child ? "Child session" : "Review details"}
            className="drawer-tabs"
            onKeyDown={(event) => {
              const current = visibleTabs.findIndex(([id]) => id === activeTab);
              const last = visibleTabs.length - 1;
              const next =
                event.key === "Home"
                  ? 0
                  : event.key === "End"
                    ? last
                    : event.key === "ArrowLeft"
                      ? (current + last) % visibleTabs.length
                      : event.key === "ArrowRight"
                        ? (current + 1) % visibleTabs.length
                        : -1;
              const item = visibleTabs[next];
              if (!item) return;
              event.preventDefault();
              activate(item[0]);
              buttonRefs.current[next]?.focus();
            }}
          >
            {visibleTabs.map(([id, label], index) => (
              <button
                type="button"
                role="tab"
                id={`review-tab-${id}`}
                key={id}
                ref={(element) => {
                  buttonRefs.current[index] = element;
                }}
                aria-controls="review-tabpanel"
                aria-selected={id === activeTab}
                tabIndex={id === activeTab ? 0 : -1}
                onClick={() => activate(id)}
              >
                {label}
              </button>
            ))}
          </div>
          {!child && (
            <RunPicker
              runs={runs}
              run={run}
              selected={selected}
              trailLength={runTrail.trail.length}
              onChange={(id) => {
                setLinkedCheck(undefined);
                onRun(id);
              }}
            />
          )}
        </div>
      </header>
      <div
        id="review-tabpanel"
        key={
          activeTab === "overview"
            ? `${review.reviewId}/${requestedRun ?? ""}/overview`
            : (scrollKey ?? activeTab)
        }
        ref={scrollerRef}
        role="tabpanel"
        aria-labelledby={`review-tab-${activeTab}`}
        className={activeTab === "agent" ? `${DRAWER_BODY} agent-body` : DRAWER_BODY}
      >
        {outcomeMessage && <Notice>{outcomeMessage}</Notice>}
        {command && (
          <label className="field copy-session-command">
            Exact session command
            <textarea
              value={command}
              readOnly
              rows={2}
              onFocus={(event) => event.currentTarget.select()}
            />
          </label>
        )}
        {activeTab === "agent" && recoveryActive && recovery.data && (
          <Notice>
            Auto-resume {readable(recovery.data.state).toLowerCase()}
            {recovery.data.reason && ` · ${reasonLabel(recovery.data.reason)}`}
            {recovery.data.nextAttemptAt && (
              <>
                <br />
                Next automatic retry{" "}
                <time dateTime={recovery.data.nextAttemptAt}>
                  {formatActivityTime(recovery.data.nextAttemptAt)}
                </time>
              </>
            )}
          </Notice>
        )}
        {selection.error && (
          <Notice retry={onReload}>
            The requested selection is unavailable. {selection.error}{" "}
            <button type="button" onClick={onDefaultRun}>
              Open default run
            </button>
          </Notice>
        )}
        {unavailableSession && (
          <Notice>
            {requestedSession ? "Child session unavailable." : "Lead session unavailable."}{" "}
            {requestedSession && (
              <button type="button" onClick={() => onSession(undefined)}>
                Return to lead
              </button>
            )}
          </Notice>
        )}
        <PanelBoundary key={activeTab}>
          <Suspense fallback={<Loading label={`Opening ${activeTab}…`} />}>
            {activeTab === "overview" && (
              <div ref={setReadingContent} className="drawer-reading-content">
                <ReviewOverviewPane
                  overview={overview}
                  run={run}
                  ticket={ticket}
                  onLaunch={onLaunch}
                  pending={selection.pending}
                  selected={selected}
                />
              </div>
            )}
            {activeTab === "changes" && (
              <Changes key={review.reviewId} reviewId={review.reviewId} webUrl={overview.webUrl}>
                <ChangesMonitor
                  enrollment={follows.data}
                  approved={review.personalApproval}
                  lead={monitorLead ? agentShortLabel(monitorLead.provider) : undefined}
                  canChange={canMutate && !busy}
                  onEdit={() => onMonitor([review], false)}
                  onCheck={() => void checkMonitoredChanges()}
                />
              </Changes>
            )}
            {activeTab === "agent" &&
              (selected && run && session ? (
                <AgentPanel
                  key={scope}
                  run={run}
                  session={session}
                  reviewTitle={review.title}
                  {...(startedAt ? { startedAt } : {})}
                  state={review.focusSessionKey === run.leadSessionKey ? review.runStage : null}
                  drafts={drafts}
                  onSession={onSession}
                  deliveriesOpen={deliveryScope === scope}
                  leadHasReport={
                    review.focusedRunId === run.runId && Boolean(review.focusedReportReviewedSha)
                  }
                  onTerminal={() => void commandFor("open")}
                />
              ) : selection.pending ? (
                <Loading label="Resolving selected run…" />
              ) : selection.unavailable ? (
                <Empty title="Review run details are unavailable" />
              ) : (
                <Empty title="No review run registered">
                  <p>Start or register a review to see its agents.</p>
                </Empty>
              ))}
            {activeTab === "findings" &&
              (selected && child && run ? (
                <div ref={setReadingContent} className="drawer-reading-content">
                  <SessionResult
                    target={{ runId: run.runId, sessionKey: child.sessionKey }}
                    resource={childResult}
                  />
                </div>
              ) : selected && run && session ? (
                <Findings
                  key={run.runId}
                  run={run}
                  drafts={drafts}
                  reviewTitle={review.title}
                  webUrl={overview.webUrl}
                  followup={follows.data?.latestCompletedResult}
                  linkedCheck={linkedCheck?.runId === run.runId ? linkedCheck : undefined}
                  onLinkHandled={() => setLinkedCheck(undefined)}
                  onOpenCheckRun={(check) => {
                    setLinkedCheck(check);
                    onRun(check.runId);
                  }}
                />
              ) : selection.pending ? (
                <Loading label="Resolving selected run…" />
              ) : (
                <Empty
                  title={
                    selected ? "No registered review report" : "Review run selection unavailable"
                  }
                />
              ))}
          </Suspense>
        </PanelBoundary>
      </div>
      {acknowledgement && (
        <ReviewAttention
          attention={acknowledgement.attention}
          confirmLabel={
            acknowledgement.disposition === "reviewed"
              ? "Review complete"
              : acknowledgement.disposition === "waiting_author"
                ? "Waiting on author"
                : "Mark displayed follow-up handled"
          }
          stale={changedSinceCapture}
          busy={busy}
          source={source}
          onClose={() => setAcknowledgement(undefined)}
          onConfirm={() => void confirmAttention()}
          onRefresh={() =>
            setAcknowledgement(
              snapshot && acknowledgement.disposition
                ? { ...snapshot, disposition: acknowledgement.disposition }
                : snapshot,
            )
          }
        />
      )}
    </aside>
  );
  return <DiagramCacheContext value={diagrams}>{drawer}</DiagramCacheContext>;
}
