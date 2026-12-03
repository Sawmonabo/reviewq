import { ApiResponseError } from "../../api/client";
import type { Receipt, Waiting } from "../../api/generated/launch";
import type { LaunchTarget } from "./launch-target";

/** Where one launch stands, as its row shows it. */
export type LaunchRowState =
  "running" | "starting" | "checking" | "queued" | "changed" | "rejected" | "unconfirmed";

/** One part of the count above the rows. */
type SummaryGroup = { readonly label: string; readonly tone: string };

const NEED_YOU: SummaryGroup = { label: "need you", tone: "bad" };

/**
 * Each state's badge, and the part of the count above the rows it counts in; a row not read yet
 * counts in none. The parts are drawn in this order.
 */
export const ROW_STATES: Record<
  LaunchRowState,
  { readonly label: string; readonly tone: string; readonly group?: SummaryGroup }
> = {
  running: { label: "Running", tone: "green", group: { label: "running", tone: "ok" } },
  starting: { label: "Starting", tone: "blue", group: { label: "starting", tone: "go" } },
  checking: { label: "Checking", tone: "" },
  queued: { label: "Queued", tone: "", group: { label: "queued", tone: "wait" } },
  changed: { label: "Changed", tone: "amber", group: NEED_YOU },
  rejected: { label: "Rejected", tone: "red", group: NEED_YOU },
  unconfirmed: { label: "Unconfirmed", tone: "amber", group: NEED_YOU },
};

/**
 * The short reason a row gives for a final refusal, by its code; nothing else has one. On the
 * launch routes `precondition_failed` means the agent's launcher, model list or skill list, or
 * the MR project's checkout, is not set up; `stale_revision` that the MR, the settings, the
 * chosen model or skill, or the review's place in the queue changed; `conflict` that the MR is
 * no longer open, its checkout moved, the skill name matches two skills, or the submission was
 * sent with another request or cancelled; a start's `not_found` that the review is not in the
 * queue; and a final `unavailable` that the Git hosting address, the agent or Git answers the
 * same way each time.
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

/**
 * Where a launch stands from what its row knows: the receipt it read, the final refusal it
 * heard, and whether this tab still sends its start.
 */
export function launchRowState(
  result: Receipt | undefined,
  refusal: { readonly error: unknown } | undefined,
  undelivered: boolean,
): LaunchRowState {
  if (result?.state === "confirmed" && result.runId) return "running";
  if (refusal) return refusalState(refusal.error);
  if (result?.state === "rejected") return "rejected";
  if (result === undefined) return undelivered ? "queued" : "checking";
  if (result.state === "pending") return "starting";
  return result.state === "queued" ? "queued" : "unconfirmed";
}

/** The state of a launch the service refused: changed when the MR moved since the preview. */
export function refusalState(error: unknown): LaunchRowState {
  return error instanceof ApiResponseError && error.code === "stale_revision"
    ? "changed"
    : "rejected";
}

/** What a queued row says it waits out, if anything holds it. */
export function waitingReason(waiting: Waiting | undefined) {
  return waiting && WAITING[waiting];
}

/** What a launch's row says about the final refusal `error`, if anything. */
export function launchReason(error: unknown): string | undefined {
  return error instanceof ApiResponseError ? REASONS[error.code] : undefined;
}

/** What a row names its merge request by: its first ticket's key, or else `!iid`. */
export function targetLabel(target: LaunchTarget) {
  return target.tickets[0]?.key ?? `!${target.iid}`;
}
