/** What a failed request says when it carries no message of its own. */
export const UNAVAILABLE_TEXT = "ReviewQ could not complete the request.";

const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const activityTimeFormat = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
});
const clockTimeFormat = new Intl.DateTimeFormat(undefined, { hour: "numeric", minute: "2-digit" });
const reviewReasons: Readonly<Record<string, string>> = {
  waiting_author: "Waiting on author",
  reviewed: "✓ Reviewed",
  followup: "Needs re-review",
  archive: "Archived",
  closed_mr: "MR closed",
  agent_input: "Awaiting input",
  permission_required: "Permission required",
  lead_working: "Working",
  agent_failed: "Agent failed",
  session_working: "Working",
  action_verifying: "Posting to MR",
  report_failed: "Report not published",
  followup_ready: "New follow-up",
  recovery_pending: "Recovery pending",
  recovery_required: "Recovery required",
  recovery_uncertain: "Recovery uncertain",
  delivery_uncertain: "Delivery uncertain",
  action_retry: "Retrying MR post",
  action_needs_input: "Repost needed",
  approval_withdrawn: "Approval withdrawn",
  followup_pending: "Follow-up pending",
  followup_working: "Follow-up in progress",
  discussion_update: "Thread updates",
  awaiting_merge: "Awaiting merge",
  report_ready: "New report",
  decision_required: "Needs decision",
};
/**
 * Stored reason and delivery codes whose words `readable` would get wrong. The codes keep the
 * bytes the service stores; only the words change.
 */
const reasons: Readonly<Record<string, string>> = {
  awaiting_input: "Awaiting input",
  turn_start_unproved: "Start not confirmed",
  session_not_loaded: "Session not loaded",
  input_required: "Input required",
  followup_input_required: "Follow-up input required",
  followup_delivery_rejected: "Followup native delivery rejected",
  new_input: "New input",
  new_declaration: "New native declaration",
  work_active: "Work active",
  publication_work_active: "Publication work active",
  agent_unavailable: "Agent unavailable",
  presence_unavailable: "Agent not connected",
  idle_only_delivery_unavailable: "Idle-only delivery unavailable",
  settings_unproved: "Settings not confirmed",
  recovery_capacity_unproved: "Recovery capacity not confirmed",
  recovery_turn_changed: "Recovery turn changed",
  followup_source_unavailable: "Follow-up source unavailable",
  followup_merge_request_unavailable: "Follow-up merge request unavailable",
  followup_selected_discussion_unavailable: "Follow-up selected discussion unavailable",
  followup_prompt_too_large: "Follow-up prompt too large",
};

export function formatTime(value: string | number): string {
  return format(dateFormat, value);
}

export function formatActivityTime(value: string): string {
  return format(activityTimeFormat, value);
}

export function formatClockTime(value: string): string {
  return format(clockTimeFormat, value);
}

export function readable(value: string): string {
  const words = value.replaceAll("_", " ");
  return words.charAt(0).toUpperCase() + words.slice(1);
}

/** The words for a stored reason or delivery code. */
export function reasonLabel(code: string): string {
  return reasons[code] ?? readable(code);
}

export function reviewReasonLabel(reason: string): string {
  return reviewReasons[reason] ?? readable(reason);
}

export function safeUrl(value: string | null | undefined, base?: string): string | undefined {
  if (!value) return;
  try {
    const url = new URL(value, base);
    return ["https:", "http:", "mailto:"].includes(url.protocol) ? url.href : undefined;
  } catch {
    return undefined;
  }
}

export function describeError(error: unknown, fallback = UNAVAILABLE_TEXT): string {
  return error instanceof Error ? error.message : fallback;
}

function format(formatter: Intl.DateTimeFormat, value: string | number): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? "Unknown time" : formatter.format(date);
}
