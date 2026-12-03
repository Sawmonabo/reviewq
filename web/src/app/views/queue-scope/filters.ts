import type { SprintPair } from "../../../api/generated/queue";

export type SprintMode = "active" | "any" | "none" | "selected";
/** null: all; []: none; a list: some. */
export type Selection = null | readonly string[];

export const ownerships = {
  others: "Others’ MRs",
  mine: "My MRs",
  all: "All MRs",
} as const;
export const states = {
  needs_review: "Needs review",
  all_open: "All open",
  followup: "Needs re-review",
  waiting_author: "Waiting on author",
  reviewed: "Reviewed · awaiting merge",
  archive: "Archive",
} as const;
export const sorts = {
  recent: "Recently updated",
  oldest: "Oldest updated",
  author: "Author A–Z",
  ticket: "Ticket number",
} as const;
export const sprintModes: Readonly<Record<Exclude<SprintMode, "selected">, string>> = {
  active: "Active sprints",
  any: "Any sprint",
  none: "No sprint",
};
const SPRINT_PAIR = /^[1-9]\d{0,18}:[1-9]\d{0,18}$/;

export type QueueFilters = {
  readonly boardIds: Selection;
  readonly projectIds: Selection;
  readonly sprint: SprintMode;
  readonly sprintPairs: readonly string[];
  readonly ownership: keyof typeof ownerships;
  readonly authorId: string;
  readonly state: keyof typeof states;
  readonly sort: keyof typeof sorts;
  readonly q: string;
  readonly hideReviewed: boolean;
  readonly hideInProgress: boolean;
};

const defaultFilters: QueueFilters = {
  boardIds: null,
  projectIds: null,
  sprint: "active",
  sprintPairs: [],
  ownership: "others",
  authorId: "",
  state: "needs_review",
  sort: "recent",
  q: "",
  hideReviewed: false,
  hideInProgress: false,
};
export const clearedFilters: QueueFilters = {
  ...defaultFilters,
  ownership: "all",
  state: "all_open",
};

export function readFilters(raw: unknown): QueueFilters {
  if (!raw || typeof raw !== "object") return defaultFilters;
  const input = raw as Record<string, unknown>;
  const { state, ownership, sort, sprint, hideInProgress, hideReviewed } = input;
  const sprintPairs = selection(input.sprintPairs, SPRINT_PAIR, 32) ?? [];
  return {
    boardIds: selection(input.boardIds, /^[1-9]\d{0,18}$/, 128),
    projectIds: selection(input.projectIds, /^[1-9]\d{0,18}$/, 256),
    authorId: numeric(input.authorId),
    sprint:
      (typeof sprint === "string" && Object.hasOwn(sprintModes, sprint)) ||
      (sprint === "selected" && sprintPairs.length > 0)
        ? (sprint as SprintMode)
        : "active",
    sprintPairs,
    q: typeof input.q === "string" ? input.q.slice(0, 200) : "",
    state:
      typeof state === "string" && Object.hasOwn(states, state)
        ? (state as keyof typeof states)
        : defaultFilters.state,
    ownership:
      typeof ownership === "string" && Object.hasOwn(ownerships, ownership)
        ? (ownership as keyof typeof ownerships)
        : defaultFilters.ownership,
    sort:
      typeof sort === "string" && Object.hasOwn(sorts, sort)
        ? (sort as keyof typeof sorts)
        : defaultFilters.sort,
    hideInProgress: hideInProgress === true,
    hideReviewed: hideReviewed === true,
  };
}

export function queueParams(filters: QueueFilters, cursor: string | undefined) {
  const { sprint, boardIds, projectIds, sprintPairs, authorId, ...rest } = filters;
  return {
    ...rest,
    cursor,
    boardId: boardIds,
    projectId: projectIds,
    scope: boardIds?.length === 0 || projectIds?.length === 0 ? "none" : undefined,
    authorId: authorId || undefined,
    sprint,
    sprintPair: sprint === "selected" ? sprintPairs : undefined,
  };
}

/** The `boardId:sprintId` key a sprint pair is saved and chosen under. */
export function sprintPairKey(boardId: string, sprintId: string) {
  return `${boardId}:${sprintId}`;
}

/** The pair a key names, when both IDs are positive numbers of up to 19 digits. */
export function parseSprint(key: string): SprintPair | undefined {
  if (!SPRINT_PAIR.test(key)) return;
  const [boardId = "", sprintId = ""] = key.split(":");
  return { boardId, sprintId };
}

export function filtersActive(filters: QueueFilters) {
  return (
    filters.boardIds !== null ||
    filters.projectIds !== null ||
    filters.sprint !== "active" ||
    filters.ownership !== clearedFilters.ownership ||
    filters.authorId !== "" ||
    filters.state !== clearedFilters.state ||
    filters.sort !== clearedFilters.sort ||
    filters.q !== "" ||
    filters.hideInProgress ||
    filters.hideReviewed
  );
}

function selection(value: unknown, pattern: RegExp, limit: number): Selection {
  if (!Array.isArray(value)) return null;
  return [
    ...new Set(value.filter((id): id is string => typeof id === "string" && pattern.test(id))),
  ].slice(0, limit);
}

function numeric(value: unknown): string {
  return typeof value === "string" && /^\d{1,19}$/.test(value) ? value : "";
}
