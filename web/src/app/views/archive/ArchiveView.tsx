import { useRef, useState } from "react";
import { readArchive, readQueue } from "../../../api/workspace";
import { Icon } from "../../../components/Icon";
import { Loading } from "../../../components/Loading";
import { Notice } from "../../../components/Notice";
import { Pagination } from "../../../components/Pagination";
import { useCursorTrail } from "../../../hooks/useCursorTrail";
import { useWorkspaceResource } from "../../../hooks/useWorkspaceResource";
import { formatActivityTime } from "../../../lib/presentation";
import { savedValue, saveValue } from "../../../lib/view-preferences";
import { parseSprint, sprintPairKey } from "../queue-scope/filters";
import { RunRow } from "../RunRow";
import type { OpenReview } from "../../selection";
import { ArchiveDateFilter } from "./ArchiveDateFilter";
import { ArchiveSprintFilter } from "./ArchiveSprintFilter";
import { archiveDayFormat, localDateRange, presets } from "./filters";
import type { DatePreset } from "./filters";

const archiveDateSources = {
  decision: "Recorded review",
  report: "Accepted review report",
  followup: "Accepted review recheck",
};

export function ArchiveView({
  selectedReview,
  onReview,
  query,
  onSearch,
}: {
  readonly selectedReview?: string | undefined;
  readonly onReview: OpenReview;
  readonly query: string;
  readonly onSearch: (value: string) => void;
}) {
  const search = useRef<HTMLInputElement>(null);
  const [preset, changePreset] = useState<DatePreset>(() => {
    const saved = savedValue("archive.date");
    return typeof saved === "string" && Object.hasOwn(presets, saved)
      ? (saved as DatePreset)
      : "all";
  });
  const [start, changeStart] = useState(() => storedText("archive.start"));
  const [end, changeEnd] = useState(() => storedText("archive.end"));
  const [sprintPair, setPairs] = useState<readonly string[]>(() => {
    const saved = savedValue("archive.pairs");
    return Array.isArray(saved)
      ? saved
          .filter(
            (value): value is string => typeof value === "string" && Boolean(parseSprint(value)),
          )
          .slice(0, 32)
      : [];
  });
  const pages = useCursorTrail();
  const dates = localDateRange(preset, start, end);
  const filters = {
    q: query,
    fromInclusive: dates.fromInclusive,
    untilExclusive: dates.untilExclusive,
    sprintPair,
    cursor: pages.cursor,
  };
  const archive = useWorkspaceResource(
    "Archived reviews",
    `archive:${dates.invalid ? "invalid" : JSON.stringify(filters)}`,
    (signal) =>
      dates.invalid ? Promise.resolve({ data: null, cursor: "" }) : readArchive(filters, signal),
    [{ kind: "run" }, { kind: "review" }, { kind: "settings" }],
  );
  const catalog = useWorkspaceResource(
    "Archive sprint filters",
    "archive-sprints",
    (signal) => readQueue({ sprint: "any", state: "archive", ownership: "all", limit: 1 }, signal),
    [{ kind: "queue" }, { kind: "settings" }],
  );
  const known = new Map(
    catalog.data?.facets.sprints.map((sprint) => [
      sprintPairKey(sprint.boardId, sprint.id),
      sprint.label,
    ]),
  );
  for (const row of archive.data?.items ?? []) {
    for (const sprint of row.sprintNames) {
      const id = sprintPairKey(sprint.boardId, sprint.sprintId);
      if (!known.has(id)) known.set(id, sprint.name);
    }
    for (const pair of row.sprintPairs) {
      const id = sprintPairKey(pair.boardId, pair.sprintId);
      if (!known.has(id)) known.set(id, `Sprint ${pair.sprintId}`);
    }
  }
  for (const id of sprintPair) if (!known.has(id)) known.set(id, `Sprint ${id.split(":")[1]}`);
  const boardLabels = new Map(
    [...(catalog.data?.facets.boards ?? []), ...(archive.data?.boards ?? [])].map((board) => [
      board.id,
      board.label,
    ]),
  );

  function setField<T extends string>(key: string, setter: (newValue: T) => void, value: T) {
    setter(value);
    saveValue(key, value);
    pages.reset();
  }
  const restricted = preset !== "all" || sprintPair.length > 0 || Boolean(query.trim());
  function clear() {
    onSearch("");
    setField("archive.date", changePreset, "all");
    setField("archive.start", changeStart, "");
    setField("archive.end", changeEnd, "");
    setPairs([]);
    saveValue("archive.pairs", []);
    search.current?.focus({ preventScroll: true });
  }

  return (
    <>
      <div className="archive-controls">
        <label className="run-search">
          <Icon name="search" size={14} />
          <input
            ref={search}
            type="search"
            aria-label="Search archive"
            placeholder="Search ticket or title"
            maxLength={200}
            value={query}
            onChange={(event) => {
              pages.reset();
              onSearch(event.currentTarget.value);
            }}
          />
        </label>
        <ArchiveDateFilter
          value={{ preset, start, end }}
          onChange={(value) => {
            setField("archive.date", changePreset, value.preset);
            setField("archive.start", changeStart, value.start);
            setField("archive.end", changeEnd, value.end);
          }}
        />
        <ArchiveSprintFilter
          options={[...known].map(([id, label]) => {
            const board = id.split(":")[0] ?? "";
            return { id, label, board: boardLabels.get(board) ?? `Board ${board}` };
          })}
          selected={sprintPair}
          pending={archive.pending || catalog.pending}
          onChange={(next) => {
            setPairs(next);
            pages.reset();
            saveValue("archive.pairs", next);
          }}
        />
        {restricted && (
          <button
            type="button"
            className="filter-control clear-filters"
            aria-label="Clear archive filters"
            title="Clear archive filters"
            onClick={clear}
          >
            <Icon name="clearFilters" size={17} />
          </button>
        )}
        {archive.pending && (
          <span className="archive-match-count" role="status">
            Loading…
          </span>
        )}
        {archive.data && (
          <span className="archive-match-count" role="status">
            {archive.data.totalMatching} {archive.data.totalMatching === 1 ? "review" : "reviews"}
          </span>
        )}
      </div>
      {dates.invalid && <Notice>Choose an end date on or after the start date.</Notice>}
      {archive.error && (
        <Notice retry={archive.retry}>
          {archive.error}
          {pages.trail.length > 0 && (
            <button type="button" onClick={() => pages.reset()}>
              Restart query
            </button>
          )}
        </Notice>
      )}
      {archive.pending && !dates.invalid && <Loading label="Loading archive…" />}
      <section id="review-runs-list" aria-label="Archived review runs">
        {archive.data && (
          <>
            {archive.data.boards.some((board) => !board.available) && (
              <Notice>
                Sprint membership unavailable for{" "}
                {archive.data.boards
                  .filter((board) => !board.available)
                  .map((board) => board.label)
                  .join(", ")}
                .
              </Notice>
            )}
            {!archive.data.items.length &&
              (restricted ? (
                <div className="archive-empty" role="status">
                  <Icon name="calendar" size={38} />
                  <h3>No reviews match these filters</h3>
                  <p>Try a different review date or sprint.</p>
                  <button type="button" onClick={clear}>
                    Clear filters
                  </button>
                </div>
              ) : (
                <div className="run-empty" role="status">
                  <h3>No archived reviews</h3>
                  <p>Merged and closed MRs appear here with their review history.</p>
                </div>
              ))}
            <ul className="run-items">
              {archive.data.items.map((row) => {
                const date = row.latestMatchingReviewAt;
                const sprintNames = row.sprintPairs
                  .filter(
                    ({ boardId, sprintId }) =>
                      !sprintPair.length || sprintPair.includes(sprintPairKey(boardId, sprintId)),
                  )
                  .map(
                    ({ boardId, sprintId }) =>
                      known.get(sprintPairKey(boardId, sprintId)) ?? `Sprint ${sprintId}`,
                  );
                return (
                  <li key={row.reviewId}>
                    <RunRow
                      row={row}
                      selected={row.reviewId === selectedReview}
                      onOpen={() => onReview(row.reviewId, row.focusedRunId ?? row.runIds[0])}
                      archiveDetails={
                        <span className="archive-reviewed">
                          {date ? (
                            <time
                              dateTime={date}
                              title={`${row.dateSource ? archiveDateSources[row.dateSource] : "Review date"} · ${formatActivityTime(date)}`}
                            >
                              Reviewed {archiveDayFormat.format(new Date(date))}
                            </time>
                          ) : (
                            "Review date unavailable"
                          )}
                          <span className="archive-sprint-name">
                            {sprintNames.length
                              ? sprintNames.join(", ")
                              : row.membership === "verified"
                                ? "No sprint"
                                : "Sprint unavailable"}
                            {row.membership === "partial" && " · Partial membership"}
                          </span>
                        </span>
                      }
                    />
                  </li>
                );
              })}
            </ul>
            <Pagination trail={pages.trail} next={archive.data.nextCursor} onPage={pages.set} />
          </>
        )}
      </section>
    </>
  );
}

function storedText(key: string) {
  const saved = savedValue(key);
  return typeof saved === "string" ? saved : "";
}
