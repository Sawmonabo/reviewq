import { useCallback, useRef, useState } from "react";
import type { Dispatch, ReactNode, SetStateAction } from "react";
import type { RunStage } from "../../api/generated/queue";
import { readQueueSync, readRuns } from "../../api/workspace";
import { Icon } from "../../components/Icon";
import { Loading } from "../../components/Loading";
import { Notice } from "../../components/Notice";
import { Pagination } from "../../components/Pagination";
import type { Launch, LaunchTarget } from "../../features/launch/launch-target";
import { useCursorTrail } from "../../hooks/useCursorTrail";
import { useWorkspaceResource } from "../../hooks/useWorkspaceResource";
import { formatActivityTime, reviewReasonLabel } from "../../lib/presentation";
import { savedValue, saveValue } from "../../lib/view-preferences";
import { toggleSelection } from "../selection";
import type { OpenReview } from "../selection";
import { SelectionActions } from "../SelectionActions";
import { ArchiveView } from "./archive/ArchiveView";
import { RunRow } from "./RunRow";
import { SelectAllShown } from "./SelectAllShown";
import "./runs.css";

const stages = [
  ["needs_input", "Awaiting input", "needsInput"],
  ["working", "Working", "working"],
  ["waiting", "Waiting", "waiting"],
  ["archived", "Archived", "archived"],
] as const;

export function RunsView({
  renderHeader,
  selectedReview,
  selecting,
  checked,
  onChecked: setChecked,
  onSelect,
  onReview,
  onLaunch,
  onMonitor,
}: {
  readonly renderHeader: (selection?: ReactNode) => ReactNode;
  readonly selectedReview?: string | undefined;
  readonly selecting: boolean;
  /** The MRs ticked while selecting, which the workspace keeps. */
  readonly checked: readonly string[];
  readonly onChecked: Dispatch<SetStateAction<readonly string[]>>;
  readonly onSelect: (next: boolean) => void;
  readonly onReview: OpenReview;
  readonly onLaunch: Launch;
  readonly onMonitor: (targets: readonly LaunchTarget[], pause: boolean) => void;
}) {
  const [stage, setStage] = useState<RunStage>(
    () => stages.find(([id]) => id === savedValue("runs.stage"))?.[0] ?? "needs_input",
  );
  const [query, setQuery] = useState(() => {
    const saved = savedValue("runs.search");
    return (typeof saved === "string" ? saved : "").slice(0, 200);
  });
  const pages = useCursorTrail();
  const [questions, setQuestions] = useState(false);
  const [reason, setReason] = useState("");
  const searchInput = useRef<HTMLInputElement>(null);
  const questionFilterRef = useCallback((button: HTMLButtonElement | null) => {
    if (!button) return;
    return () => {
      if (document.activeElement === button) searchInput.current?.focus({ preventScroll: true });
    };
  }, []);
  const filters = {
    stage,
    q: query,
    cursor: pages.cursor,
    hasAgentQuestions: questions || undefined,
    reasonKind: reason || undefined,
  };
  const counts = useWorkspaceResource(
    "Review run counts",
    "runs-counts",
    (signal) => readRuns({ stage: "needs_input", limit: 1 }, signal),
    [{ kind: "run" }, { kind: "review" }, { kind: "queue" }],
  );
  const runs = useWorkspaceResource(
    "Review runs",
    `runs:${JSON.stringify(filters)}`,
    (signal) =>
      stage === "archived"
        ? Promise.resolve({ data: null, cursor: "" })
        : readRuns(filters, signal),
    [{ kind: "run" }, { kind: "review" }, { kind: "queue" }],
  );
  const sync = useWorkspaceResource("Queue sync status", "runs-queue-sync", readQueueSync, [
    { kind: "queue_sync" },
  ]).data;
  const stageCounts = runs.data?.stageCounts ?? counts.data?.stageCounts;
  const eligible = (runs.data?.items ?? []).filter((row) => row.mrState === "open");
  const captured = eligible.filter((row) => checked.includes(row.reviewId));
  function changeQuery(value: string) {
    setQuery(value);
    saveValue("runs.search", value);
    pages.reset();
    setChecked([]);
  }

  return (
    <>
      {renderHeader(
        selecting ? (
          <SelectionActions
            targets={captured}
            onLaunch={onLaunch}
            onMonitor={onMonitor}
            onCancel={() => {
              setChecked([]);
              onSelect(false);
            }}
          />
        ) : undefined,
      )}
      <div className="run-stage-tabs" role="group" aria-label="Filter review runs">
        {stages.map(([id, label, field]) => (
          <button
            type="button"
            key={id}
            aria-pressed={id === stage}
            aria-controls="review-runs-list"
            onClick={() => {
              if (id === stage) return;
              setStage(id);
              pages.reset();
              setChecked([]);
              setQuestions(false);
              setReason("");
              saveValue("runs.stage", id);
              if (id === "archived" && selecting) onSelect(false);
            }}
          >
            <span>{label}</span>
            <strong>{stageCounts?.[field] ?? "—"}</strong>
          </button>
        ))}
      </div>
      {counts.error && !runs.data && <Notice retry={counts.retry}>{counts.error}</Notice>}
      {stage === "archived" ? (
        <ArchiveView
          selectedReview={selectedReview}
          onReview={onReview}
          query={query}
          onSearch={changeQuery}
        />
      ) : (
        <>
          <div className="run-search-controls">
            <label className="run-search">
              <Icon name="search" size={14} />
              <input
                ref={searchInput}
                type="search"
                aria-label="Search review runs"
                placeholder="Search ticket or title"
                value={query}
                maxLength={200}
                onChange={(event) => changeQuery(event.currentTarget.value)}
              />
            </label>
            {stage === "working" && (questions || (stageCounts?.working ?? 0) > 0) && (
              <button
                ref={questionFilterRef}
                type="button"
                className="filter-control run-question-filter"
                aria-pressed={questions}
                aria-controls="review-runs-list"
                title="Filter working runs by open agent questions"
                onClick={() => {
                  setQuestions(!questions);
                  pages.reset();
                  setChecked([]);
                }}
              >
                <Icon name={questions ? "check" : "filters"} size={14} />
                Open questions
              </button>
            )}
            {reason && (
              <button
                type="button"
                className="filter-control"
                onClick={() => {
                  setReason("");
                  pages.reset();
                }}
              >
                Clear reason · {reviewReasonLabel(reason)}
              </button>
            )}
          </div>
          {selecting && (
            <SelectAllShown
              eligible={eligible.map((row) => row.reviewId)}
              checked={captured.length}
              onChecked={setChecked}
            />
          )}
          {runs.error && (
            <Notice retry={runs.retry}>
              {runs.error}
              {pages.trail.length > 0 && (
                <button type="button" onClick={() => pages.reset()}>
                  Restart query
                </button>
              )}
            </Notice>
          )}
          {runs.pending && <Loading label="Loading review runs…" />}
          <section
            id="review-runs-list"
            aria-label={`${stages.find(([id]) => id === stage)?.[1]} review runs`}
          >
            {runs.data && !runs.data.items.length && (
              <div className="run-empty" role="status">
                <h3>
                  {query.trim()
                    ? "No runs match your search"
                    : reason
                      ? "No runs match these filters"
                      : questions
                        ? "No working runs have open questions"
                        : {
                            needs_input: "Nothing awaiting your input",
                            working: "No runs working right now",
                            waiting: "No reviews waiting",
                          }[stage]}
                </h3>
                <p>
                  {query.trim()
                    ? "Try another ticket, title or MR number."
                    : questions
                      ? "Turn off Open questions to see other working runs."
                      : stage === "waiting"
                        ? "Reviews waiting on author changes or merge appear here."
                        : "Start a review or choose another view."}
                </p>
              </div>
            )}
            {runs.data && runs.data.items.length > 0 && (
              <ul className="run-items">
                {runs.data.items.map((row) => (
                  <li key={row.reviewId}>
                    <RunRow
                      row={row}
                      selected={row.reviewId === selectedReview}
                      disabled={selecting && !eligible.includes(row)}
                      onOpen={() => onReview(row.reviewId, row.focusedRunId ?? undefined)}
                      onReason={
                        row.reasonKind
                          ? () => {
                              setReason(row.reasonKind ?? "");
                              pages.reset();
                              setChecked([]);
                            }
                          : undefined
                      }
                      {...(selecting
                        ? {
                            selection: {
                              checked: checked.includes(row.reviewId),
                              onToggle: () =>
                                setChecked((old) => toggleSelection(old, row.reviewId)),
                            },
                          }
                        : {})}
                    />
                  </li>
                ))}
              </ul>
            )}
          </section>
          <Pagination
            trail={pages.trail}
            next={runs.data?.nextCursor}
            onPage={(next) => {
              setChecked([]);
              pages.set(next);
            }}
          />
        </>
      )}
      {sync?.lastSuccessAt && (
        <footer className="workspace-sync">
          <time dateTime={sync.lastSuccessAt}>
            {sync.stale ? "Last successful sync" : "Last updated"}:{" "}
            {formatActivityTime(sync.lastSuccessAt)}
          </time>
        </footer>
      )}
    </>
  );
}
