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
  agent_input: "Agent needs input",
  permission_required: "Permission required",
  lead_working: "Lead working",
  agent_failed: "Agent error",
  session_working: "Session working",
  action_verifying: "Verifying review action",
  report_failed: "Report not published",
  followup_ready: "Follow-up ready",
  recovery_pending: "Recovery pending",
  recovery_required: "Recovery required",
  recovery_uncertain: "Recovery uncertain",
  delivery_uncertain: "Delivery uncertain",
  action_retry: "Waiting to retry action",
  action_needs_input: "Review action needs input",
  approval_withdrawn: "Approval withdrawn",
  followup_pending: "Follow-up pending",
  followup_working: "Follow-up in progress",
  discussion_update: "Discussion updated",
  awaiting_merge: "Reviewed · awaiting merge",
  report_ready: "Agent report ready",
  decision_required: "Review decision needed",
};
/**
 * Stored reason and delivery codes whose words `readable` would get wrong. The codes keep the
 * bytes the service stores; only the words change.
 */
const reasons: Readonly<Record<string, string>> = {
  awaiting_native_input: "Awaiting input",
  native_turn_start_unproved: "Start not confirmed",
  native_session_not_loaded: "Session not loaded",
  native_input_required: "Input required",
  followup_native_input_required: "Follow-up input required",
  new_native_input: "New input",
  native_work_active: "Work active",
  publication_native_work_active: "Publication work active",
  native_provider_unavailable: "Agent unavailable",
  native_companion_unavailable: "Agent not connected",
  native_idle_only_delivery_unavailable: "Idle-only delivery unavailable",
  native_settings_unproved: "Settings not confirmed",
  recovery_native_capacity_unproved: "Recovery capacity not confirmed",
  recovery_native_turn_changed: "Recovery turn changed",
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
