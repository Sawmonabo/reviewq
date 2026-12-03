import { byteLength, decodeUtf8, readBoundedBytes } from "./bounded-bytes";
import { queryString, read, request, write } from "./client";
import { drawingFontHeaders } from "./drawing-font";
import { validateTablePage } from "./table-page";
import type { MarkdownScanResponse } from "./generated/markdown";
import type {
  DeliveryReceipt,
  DeliveryReceiptResponse,
  Form,
  MessageHistoryPageResponse,
  QuestionAnswerRequest,
  QuestionAnswerResponse,
  QuestionFormsResponse,
  SendMessageRequest,
} from "./generated/sessions";
import type {
  TranscriptContent,
  TranscriptContentResponse,
  TranscriptDocumentResponse,
  TranscriptNavigation,
  TranscriptNavigationResponse,
  TranscriptPage,
  TranscriptPageResponse,
  TranscriptPartPageResponse,
  TranscriptResultResponse,
  TranscriptSearchDestinationResponse,
  TranscriptSearchResponse,
} from "./generated/transcripts";
import { sessionPath } from "./review";

export type SessionAddress = { readonly runId: string; readonly sessionKey: string };
export type QuestionAddress = Pick<Form, "requestId" | "turnId" | "itemId">;

export async function transcriptPage(
  target: SessionAddress,
  params: { cursor?: string; aroundId?: string; locator?: string; limit?: number },
  signal: AbortSignal,
) {
  const result = await read<TranscriptPageResponse>(
    `${path(target)}/history/page${queryString(params)}`,
    signal,
    65_536,
    drawingFontHeaders(),
  );
  verify(target, result.data);
  return result;
}

export async function transcriptContent(
  target: SessionAddress,
  entryId: string,
  generation: string,
  reference: string,
  cursor: string | undefined,
  signal: AbortSignal,
) {
  const { data } = await read<TranscriptContentResponse>(
    `${path(target)}/history/content${queryString({ ref: reference, cursor })}`,
    signal,
    384 * 1024,
    drawingFontHeaders(),
  );
  verify(target, data);
  if (data.entryId !== entryId || data.generation !== generation || data.reset)
    throw new Error("The output source changed. Reopen the entry.");
  return data;
}

const MAX_DOCUMENT_WINDOW_BYTES = 65_536;

export async function transcriptDocument(
  target: SessionAddress,
  entryId: string,
  generation: string,
  ref: string,
  position: { byteOffset: number; sha256?: string },
  signal: AbortSignal,
) {
  const result = await read<TranscriptDocumentResponse>(
    `${path(target)}/history/content/window${queryString({ ref, ...position })}`,
    signal,
    640 * 1024,
    drawingFontHeaders(),
  );
  const { data } = result;
  verify(target, data);
  const { byteStart, byteEnd, nextByte, previousByte } = data;
  const totalBytes = data.byteLength;
  if (
    data.entryId !== entryId ||
    data.generation !== generation ||
    (position.sha256 !== undefined && position.sha256 !== data.sha256)
  )
    throw new Error("The output source changed. Reopen the entry.");
  if (
    data.indexFormat !== 3 ||
    byteEnd > totalBytes ||
    byteEnd < byteStart ||
    byteEnd - byteStart > MAX_DOCUMENT_WINDOW_BYTES ||
    (data.tableStart != null && data.tableStart >= totalBytes) ||
    !(byteStart <= position.byteOffset && position.byteOffset <= byteEnd) ||
    (nextByte !== null && (nextByte !== byteEnd || nextByte >= totalBytes)) ||
    (previousByte !== null && previousByte >= byteStart) ||
    (previousByte === null && byteStart !== 0) ||
    (nextByte === null && byteEnd !== totalBytes)
  )
    throw new Error("The document range is invalid.");
  if (data.result.state === "ready") {
    let byte = byteStart;
    for (const block of data.result.blocks) {
      if (
        block.byteStart !== byte ||
        block.byteEnd <= byte ||
        byteLength(block.markdown) !== block.byteEnd - byte
      )
        throw new Error("The document block is invalid.");
      byte = block.byteEnd;
    }
    if (byte !== byteEnd) throw new Error("The document range is incomplete.");
  } else if (data.result.state === "table") {
    validateTablePage(data.result.page, byteEnd - byteStart);
  } else if (byteLength(data.result.markdown) !== byteEnd - byteStart) {
    throw new Error("The source range is incomplete.");
  }
  return result;
}

/** Windows of a long reply around `near`, from the scan the service keeps for its text. */
export async function transcriptScan(
  target: SessionAddress,
  ref: string,
  query: { readonly sha256: string; readonly near: number; readonly definitions: number },
  signal: AbortSignal,
) {
  const { data } = await read<MarkdownScanResponse>(
    `${path(target)}/history/content/scan${queryString({ ref, ...query })}`,
    signal,
    640 * 1024,
  );
  if (data.sha256 !== query.sha256) throw new Error("The output source changed. Reopen the entry.");
  return data;
}

export async function canonicalTranscriptMarkdown(
  target: SessionAddress,
  ref: string,
  expected: { readonly sha256: string; readonly byteLength: number },
  signal: AbortSignal,
) {
  if (expected.byteLength < 1 || expected.byteLength > 1024 * 1024)
    throw new Error("The output exceeds the formatting limit.");
  const response = await request(
    `${path(target)}/history/content/markdown${queryString({ ref, sha256: expected.sha256 })}`,
    { signal },
  );
  if (
    response.headers.get("etag") !== `"${expected.sha256}"` ||
    response.headers.get("content-type")?.split(";", 1)[0] !== "text/markdown"
  )
    throw new Error("The output source changed. Reopen the entry.");
  const bytes = await readBoundedBytes(response, expected.byteLength);
  if (bytes.length !== expected.byteLength) throw new Error("The requested output was incomplete.");
  return decodeUtf8(bytes);
}

export async function transcriptResult(target: SessionAddress, signal: AbortSignal) {
  const result = await read<TranscriptResultResponse>(
    `${path(target)}/history/result`,
    signal,
    65_536,
    drawingFontHeaders(),
  );
  verify(target, result.data);
  if (result.data.entry && !result.data.generation)
    throw new Error("The final response source changed.");
  return result;
}

export async function transcriptParts(
  target: SessionAddress,
  entryId: string,
  cursor: string,
  signal: AbortSignal,
) {
  const { data } = await read<TranscriptPartPageResponse>(
    `${path(target)}/history/parts${queryString({ cursor })}`,
    signal,
    128 * 1024,
    drawingFontHeaders(),
  );
  if (data.entryId !== entryId) throw new Error("The output entry changed.");
  return data;
}

export async function transcriptPrompts(
  target: SessionAddress,
  params: { cursor?: string; overviewCursor?: string; limit?: number; maxGroups?: number },
  signal: AbortSignal,
) {
  const result = await read<TranscriptNavigationResponse>(
    `${path(target)}/history/navigation${queryString(params)}`,
    signal,
    64 * 1024,
  );
  verify(target, result.data);
  return result;
}

export async function transcriptSearch(
  target: SessionAddress,
  params: { q: string; cursor?: string; reverse?: boolean },
  signal: AbortSignal,
) {
  const { data } = await read<TranscriptSearchResponse>(
    `${path(target)}/history/search${queryString(params)}`,
    signal,
    256 * 1024,
  );
  verify(target, data);
  return data;
}

export async function transcriptSearchDestination(
  target: SessionAddress,
  hit: string,
  signal: AbortSignal,
) {
  const { data } = await read<TranscriptSearchDestinationResponse>(
    `${path(target)}/history/search/locate${queryString({ hit })}`,
    signal,
    16 * 1024,
  );
  verify(target, data);
  return data;
}

export function transcriptStreamUrl(target: SessionAddress) {
  return `/api/v1${path(target)}/history/stream`;
}

export function messageHistory(
  target: SessionAddress,
  cursor: string | undefined,
  signal: AbortSignal,
) {
  return read<MessageHistoryPageResponse>(
    `${path(target)}/messages${queryString({ cursor, limit: 12 })}`,
    signal,
    1024 * 1024,
  );
}

export async function sendMessage(target: SessionAddress, body: SendMessageRequest) {
  const { data } = await write<DeliveryReceiptResponse>(`${path(target)}/messages`, "POST", body);
  return verifyReceipt(target, body.submissionId, data);
}

export async function readReceipt(
  target: SessionAddress,
  submissionId: string,
  signal: AbortSignal,
) {
  const result = await read<DeliveryReceiptResponse>(
    `${path(target)}/messages/${encodeURIComponent(submissionId)}`,
    signal,
  );
  return { ...result, data: verifyReceipt(target, submissionId, result.data) };
}

export function verifyReceipt(
  target: SessionAddress,
  submissionId: string,
  result: DeliveryReceipt,
) {
  verify(target, result);
  if (result.submissionId !== submissionId) throw new Error("The delivery receipt changed.");
  return result;
}

export async function readQuestions(
  target: SessionAddress,
  signal: AbortSignal,
  requestId?: string,
) {
  const result = await read<QuestionFormsResponse>(
    `${path(target)}/questions${queryString({ requestId })}`,
    signal,
  );
  verify(target, result.data);
  for (const form of result.data.items) verify(target, form);
  return result;
}

export async function readQuestion(
  target: SessionAddress,
  address: QuestionAddress,
  signal: AbortSignal,
) {
  const result = await readQuestions(target, signal, address.requestId);
  const form = result.data.items[0];
  if (result.data.items.length > 1 || (form && !sameQuestion(form, address)))
    throw new Error("The question changed.");
  return { data: form ?? null, cursor: result.cursor };
}

export async function answerQuestion(
  target: SessionAddress,
  address: QuestionAddress,
  body: Pick<QuestionAnswerRequest, "submissionId" | "answers">,
) {
  const { requestId, turnId, itemId } = address;
  const { data } = await write<QuestionAnswerResponse>(
    `${path(target)}/questions/${encodeURIComponent(requestId)}/answer`,
    "POST",
    { ...body, turnId, itemId },
    AbortSignal.timeout(15_000),
  );
  verify(target, data);
  if (!sameQuestion(data, address)) throw new Error("The question changed.");
  return data;
}

function sameQuestion(left: QuestionAddress, right: QuestionAddress) {
  return (
    left.requestId === right.requestId &&
    left.turnId === right.turnId &&
    left.itemId === right.itemId
  );
}

function path(target: SessionAddress) {
  return sessionPath(target.runId, target.sessionKey);
}

function verify(
  target: SessionAddress,
  value: TranscriptPage | TranscriptNavigation | TranscriptContent | SessionAddress,
) {
  if (value.runId !== target.runId || value.sessionKey !== target.sessionKey)
    throw new Error("The selected conversation changed.");
}
