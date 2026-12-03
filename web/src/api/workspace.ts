import { queryString, read, write } from "./client";
import type {
  NotificationPageResponse,
  NotificationStateRequest,
  NotificationStateResponse,
  ViewNotificationResponse,
} from "./generated/notifications";
import type {
  ArchivePageResponse,
  LoadSprintsRequest,
  LoadSprintsResponse,
  QueuePageResponse,
  QueueSyncResponse,
  RefreshResponse,
  RunCardsResponse,
  TrackReviewRequest,
  TrackReviewResponse,
} from "./generated/queue";

type Params = Parameters<typeof queryString>[0];

export function readQueue(params: Params, signal: AbortSignal) {
  return read<QueuePageResponse>(`/queue${queryString(params)}`, signal);
}

export function readQueueSync(signal: AbortSignal) {
  return read<QueueSyncResponse>("/queue/sync", signal);
}

export function refreshQueue() {
  return write<RefreshResponse>("/queue/refresh", "POST", undefined);
}

export function loadSprints(body: LoadSprintsRequest) {
  return write<LoadSprintsResponse>("/queue/sprints", "POST", body);
}

export function trackReview(body: TrackReviewRequest) {
  return write<TrackReviewResponse>("/tracking", "POST", body);
}

export function readRuns(params: Params, signal: AbortSignal) {
  return read<RunCardsResponse>(`/runs${queryString(params)}`, signal);
}

export function readArchive(params: Params, signal: AbortSignal) {
  return read<ArchivePageResponse>(`/archive${queryString(params)}`, signal);
}

export function readNotifications(params: Params, signal: AbortSignal) {
  return read<NotificationPageResponse>(`/notifications${queryString(params)}`, signal);
}

export async function readNotification(id: string, signal: AbortSignal) {
  const result = await read<ViewNotificationResponse>(
    `/notifications/${encodeURIComponent(id)}`,
    signal,
  );
  if (
    result.data.item.id !== id ||
    result.data.reviewContext.reviewId !== result.data.item.reviewId
  )
    throw new Error("The linked notification is unavailable.");
  return result;
}

export function assignNotifications(body: NotificationStateRequest) {
  return write<NotificationStateResponse>("/notifications/state", "POST", body);
}
