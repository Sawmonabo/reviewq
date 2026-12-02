import { queryString, read, write } from "./client";
import type {
  CancelRecoveryRequest,
  CancelRecoveryResponse,
  FollowupAssessmentsResponse,
  FollowupConfigureRequest,
  FollowupEnrollmentResponse,
  FollowupMonitorRequest,
  FollowupMonitorResponse,
  FollowupResultsResponse,
  InterruptRequest,
  InterruptResponse,
  InterruptTargetResponse,
  RecoveryStateResponse,
  ReviewCheckpointRequest,
  ReviewDecisionRequest,
  ReviewDecisionResponse,
  TerminalResponse,
  TranscriptPlanResponse,
} from "./generated";

export function sessionPath(runId: string, sessionKey: string) {
  return `/runs/${encodeURIComponent(runId)}/sessions/${encodeURIComponent(sessionKey)}`;
}

export async function terminal(runId: string, sessionKey: string, open: boolean) {
  const path = `${sessionPath(runId, sessionKey)}/terminal`;
  const result = open
    ? await write<TerminalResponse>(`${path}/open`, "POST", undefined)
    : await read<TerminalResponse>(path, AbortSignal.timeout(10_000));
  if (result.data.runId !== runId || result.data.sessionKey !== sessionKey)
    throw new Error("The requested terminal session changed.");
  return result.data;
}

export async function saveDecision(
  reviewId: string,
  body: ReviewDecisionRequest | ReviewCheckpointRequest,
) {
  const result = await write<ReviewDecisionResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/${"disposition" in body ? "decisions" : "checkpoint"}`,
    "POST",
    body,
  );
  if (result.data.reviewId !== reviewId) throw new Error("The decision review identity changed.");
  return result.data;
}

export function followupEnrollment(reviewId: string, signal: AbortSignal) {
  return read<FollowupEnrollmentResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/followups`,
    signal,
  );
}

export function readFollowupResults(
  reviewId: string,
  cursor: string | undefined,
  signal: AbortSignal,
) {
  return read<FollowupResultsResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/followups/results${queryString({ cursor })}`,
    signal,
    256 * 1024,
  );
}

export async function readFollowupBatchAssessments(
  reviewId: string,
  batchId: string,
  cursor: string | undefined,
  signal: AbortSignal,
) {
  const result = await read<FollowupAssessmentsResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/followups/assessments${queryString({ batchId, cursor })}`,
    signal,
    512 * 1024,
  );
  if (
    result.data.throughBatchId !== batchId ||
    result.data.items.some((item) => item.batchId !== batchId)
  )
    throw new Error("The selected follow-up assessment batch changed.");
  return result;
}

export async function changeFollowup(
  reviewId: string,
  action: "configure" | "pause" | "resume" | "review-now",
  body: FollowupConfigureRequest | FollowupMonitorRequest,
) {
  const result = await write<FollowupMonitorResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/followups/${action}`,
    "POST",
    body,
  );
  if (result.data.reviewId !== reviewId || result.data.submissionId !== body.submissionId)
    throw new Error("The monitor acknowledgement changed.");
  return result.data;
}

export function readRecovery(runId: string, sessionKey: string, signal: AbortSignal) {
  return read<RecoveryStateResponse>(`${sessionPath(runId, sessionKey)}/recovery`, signal);
}

export async function cancelRecovery(
  runId: string,
  sessionKey: string,
  body: CancelRecoveryRequest,
) {
  const result = await write<CancelRecoveryResponse>(
    `${sessionPath(runId, sessionKey)}/recovery/cancel`,
    "POST",
    body,
  );
  if (result.data.episodeId !== body.episodeId) throw new Error("The recovery episode changed.");
  return result.data;
}

export async function readInterruptTarget(runId: string, sessionKey: string, signal: AbortSignal) {
  const result = await read<InterruptTargetResponse>(
    `${sessionPath(runId, sessionKey)}/interrupt`,
    signal,
  );
  if (result.data.runId !== runId || result.data.sessionKey !== sessionKey)
    throw new Error("The selected interrupt target changed.");
  return result;
}

export async function interrupt(runId: string, sessionKey: string, body: InterruptRequest) {
  const result = await write<InterruptResponse>(
    `${sessionPath(runId, sessionKey)}/interrupt`,
    "POST",
    body,
  );
  if (result.data.turnId !== body.expectedTurnId) throw new Error("The active turn changed.");
  return result.data;
}

export async function readPlan(
  runId: string,
  sessionKey: string,
  signal: AbortSignal,
  cursor?: string,
) {
  const result = await read<TranscriptPlanResponse>(
    `${sessionPath(runId, sessionKey)}/history/plan${queryString({ cursor })}`,
    signal,
  );
  if (result.data.runId !== runId || result.data.sessionKey !== sessionKey)
    throw new Error("The plan belongs to a different conversation.");
  return result;
}
