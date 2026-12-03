import { read, write } from "./client";
import type {
  LaunchCancelResponse,
  LaunchReceiptResponse,
  LaunchState,
  RunCatalogRequest,
  RunCatalogResponse,
  RunPrepareRequest,
  RunPreviewResponse,
  RunStartRequest,
} from "./generated/launch";
import type { RegisterSessionRequest, RegisteredSessionResponse } from "./generated/sessions";

export async function runCatalog(body: RunCatalogRequest, signal: AbortSignal) {
  const result = await write<RunCatalogResponse>("/runs/catalog", "POST", body, signal);
  if (result.data.reviewId !== body.reviewId || result.data.provider !== body.provider)
    throw new Error("The launch catalog changed.");
  return result;
}

export async function prepareRun(body: RunPrepareRequest, signal: AbortSignal) {
  const result = await write<RunPreviewResponse>("/runs/prepare", "POST", body, signal);
  if (result.data.reviewId !== body.reviewId || result.data.provider !== body.provider)
    throw new Error("The review preview changed.");
  return result.data;
}

export async function startRun(body: RunStartRequest) {
  return verifyLaunch(
    await write<LaunchReceiptResponse>("/runs/start", "POST", body),
    body.reviewId,
    body.submissionId,
  );
}

export async function launchReceipt(reviewId: string, submissionId: string, signal: AbortSignal) {
  const result = await read<LaunchReceiptResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/launches/${encodeURIComponent(submissionId)}`,
    signal,
  );
  return verifyLaunch(result, reviewId, submissionId);
}

/** Cancels a launch still waiting in ReviewQ's line, before it starts. */
export async function cancelRun(reviewId: string, submissionId: string) {
  const { data } = await write<LaunchCancelResponse>(
    `/reviews/${encodeURIComponent(reviewId)}/launches/${encodeURIComponent(submissionId)}/cancel`,
    "POST",
    undefined,
  );
  if (data.reviewId !== reviewId || data.submissionId !== submissionId)
    throw new Error("ReviewQ could not confirm this cancel.");
}

export async function registerRun(body: RegisterSessionRequest) {
  const { data } = await write<RegisteredSessionResponse>("/sessions/register", "POST", body);
  if (
    data.provider !== body.provider ||
    data.reviewId !== body.reviewId ||
    data.agentSessionId !== body.agentSessionId
  )
    throw new Error("The registered session identity changed.");
  return data;
}

/** The receipt states the browser knows, so a state the service adds fails the type check. */
const LAUNCH_STATES = {
  queued: true,
  pending: true,
  uncertain: true,
  confirmed: true,
  rejected: true,
} satisfies Record<LaunchState, true>;

function verifyLaunch(result: LaunchReceiptResponse, reviewId: string, submissionId: string) {
  if (
    result.data.reviewId !== reviewId ||
    result.data.submissionId !== submissionId ||
    !Object.hasOwn(LAUNCH_STATES, result.data.state)
  )
    throw new Error("ReviewQ could not confirm this launch receipt.");
  return result.data;
}
