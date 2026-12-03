import type { TicketCommentsResponse, TicketDetailResponse } from "./generated/tickets";
import { ApiResponseError, queryString, read } from "./client";

export type TicketCommentOrder = "newest" | "oldest";

/** The error a ticket reply for another key or scope raises. */
export function ticketChanged() {
  return new ApiResponseError("conflict", "The returned ticket changed.", false);
}

export async function readTicket(key: string, order: TicketCommentOrder, signal: AbortSignal) {
  const result = await read<TicketDetailResponse>(
    `/tickets/${encodeURIComponent(key)}${queryString({ order })}`,
    signal,
  );
  if (result.data.key !== key) throw ticketChanged();
  signal.throwIfAborted();
  return result;
}

export async function readTicketComments(
  key: string,
  order: TicketCommentOrder,
  cursor: string | undefined,
  scope: string,
  signal: AbortSignal,
) {
  const result = await read<TicketCommentsResponse>(
    `/tickets/${encodeURIComponent(key)}${queryString({ view: "comments", scope, order, cursor })}`,
    signal,
  );
  if (result.data.key !== key || result.data.commentScope !== scope) throw ticketChanged();
  signal.throwIfAborted();
  return result;
}
