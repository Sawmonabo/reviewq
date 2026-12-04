import { byteLength } from "./bounded-bytes";
import { queryString, read, write } from "./client";
import { drawingFontHeaders } from "./drawing-font";
import { validateTablePage } from "./table-page";
import type {
  ReportContextResponse,
  ReportDispositionRequest,
  ReportDispositionResponse,
  ReportFeedbackRequest,
  ReportHistoryResponse,
  ReportQuoteResolveRequest,
  ReportQuoteResolveResponse,
  ReportSectionResponse,
  ReportSummary,
  ReportViewResponse,
  ReportViewedRequest,
  ReportViewedResponse,
  ReportWindowResponse,
} from "./generated/reports";
import type { ReportOutlineResponse, ReportScanTextResponse } from "./generated/reports/outline";
import type { ReportTableResponse } from "./generated/reports/table";
import type { DeliveryReceiptResponse } from "./generated/sessions";
import { verifyReceipt } from "./transcripts";
import type { SessionAddress } from "./transcripts";

/** How many characters of the report source one section read asks for. */
export const REPORT_SOURCE_STEP = 12_000;

export async function reportView(
  runId: string,
  signal: AbortSignal,
  receipt?: string,
  view: "summary" | "markdown" = "summary",
) {
  const result = await read<ReportViewResponse>(
    `${versionPath(runId, receipt)}${queryString({ view })}`,
    signal,
    view === "markdown" ? 7 * 1024 * 1024 : 64 * 1024,
    view === "markdown" ? drawingFontHeaders() : undefined,
  );
  if (receipt && result.data.report?.receiptId !== receipt)
    throw new Error("The displayed report version changed.");
  return result;
}

export async function reportWindow(
  runId: string,
  report: ReportSummary,
  signal: AbortSignal,
  range: {
    readonly byteOffset?: number;
    readonly byteEnd?: number;
    readonly tableByteEnd?: number;
    readonly layout?: boolean;
  },
) {
  const result = await read<ReportWindowResponse>(
    `${versionPath(runId, report.receiptId)}/window${queryString({ sha256: report.sha256, ...range })}`,
    signal,
    640 * 1024,
    drawingFontHeaders(),
  );
  const returned = result.data.report;
  if (
    result.data.indexFormat !== 3 ||
    returned.receiptId !== report.receiptId ||
    returned.sha256 !== report.sha256 ||
    returned.byteLength !== report.byteLength ||
    returned.totalCodePoints !== report.totalCodePoints
  )
    throw new Error("The displayed report window changed.");
  return result;
}

/** The outline rows of a report past the reader's limits, after row `after`. */
export async function reportOutline(
  runId: string,
  report: ReportSummary,
  after: number,
  signal: AbortSignal,
) {
  const result = await read<ReportOutlineResponse>(
    `${versionPath(runId, report.receiptId)}/scan${queryString({ sha256: report.sha256, after })}`,
    signal,
    640 * 1024,
  );
  if (result.data.sha256 !== report.sha256 || result.data.byteLength !== report.byteLength)
    throw new Error("The report outline changed.");
  return result;
}

/** A report's bytes from `from` to `to`, as Markdown. */
export async function reportScanText(
  runId: string,
  report: ReportSummary,
  from: number,
  to: number,
  signal: AbortSignal,
) {
  const result = await read<ReportScanTextResponse>(
    `${versionPath(runId, report.receiptId)}/scan${queryString({ sha256: report.sha256, from, to })}`,
    signal,
    1280 * 1024,
  );
  if (result.data.sha256 !== report.sha256 || byteLength(result.data.markdown) !== to - from)
    throw new Error("The report text changed.");
  return result;
}

export async function reportTable(
  runId: string,
  report: ReportSummary,
  byteOffset: number,
  signal: AbortSignal,
) {
  const result = await read<ReportTableResponse>(
    `${versionPath(runId, report.receiptId)}/table${queryString({ sha256: report.sha256, byteOffset })}`,
    signal,
    256 * 1024,
  );
  if (result.data.receiptId !== report.receiptId || result.data.sha256 !== report.sha256)
    throw new Error("The displayed report version changed.");
  const { range, tableStart, tableEnd } = result.data;
  if (range) {
    if (
      tableStart === null ||
      tableEnd === null ||
      tableStart >= tableEnd ||
      tableEnd > report.byteLength ||
      range.byteStart >= range.byteEnd ||
      range.byteEnd > report.byteLength ||
      range.scalarStart > report.totalCodePoints ||
      (range.previousByte !== null && range.previousByte >= range.byteStart) ||
      (range.nextByte !== null && range.nextByte !== range.byteEnd)
    )
      throw new Error("The table range does not match the report.");
    const bytes = range.byteEnd - range.byteStart;
    if (range.content.kind === "table") {
      if (range.byteStart < tableStart || range.byteEnd > tableEnd)
        throw new Error("The source range crosses the table boundary.");
      validateTablePage(range.content.page, bytes);
    } else if (
      bytes > 65_536 ||
      byteLength(range.content.markdown) !== bytes ||
      (range.byteStart !== tableEnd && range.byteEnd !== tableStart)
    ) {
      throw new Error("The Markdown range does not match the report.");
    }
  }
  return result;
}

export async function resolveReportQuote(
  runId: string,
  report: ReportSummary,
  text: string,
  signal: AbortSignal,
) {
  const body: ReportQuoteResolveRequest = { sha256: report.sha256, text };
  const { data } = await write<ReportQuoteResolveResponse>(
    `${versionPath(runId, report.receiptId)}/quote/resolve`,
    "POST",
    body,
    signal,
  );
  const result = data.result;
  if (
    data.receiptId !== report.receiptId ||
    data.sha256 !== report.sha256 ||
    (result.state === "unique" &&
      (result.length !== [...text].length ||
        result.offset + result.length > report.totalCodePoints))
  )
    throw new Error("The passage does not match this report version.");
  return result;
}

export function reportHistory(runId: string, cursor: string | undefined, signal: AbortSignal) {
  return read<ReportHistoryResponse>(
    `${path(runId)}/history${queryString({ cursor })}`,
    signal,
    256 * 1024,
  );
}

export function reportContext(
  runId: string,
  receiptId: string,
  collection: "findings" | "changes" | "sections" | "dispositions",
  cursor: string | undefined,
  signal: AbortSignal,
  limit?: number,
) {
  return read<ReportContextResponse>(
    `${path(runId)}/context${queryString({ receiptId, collection, cursor, limit })}`,
    signal,
    64 * 1024,
  );
}

export async function reportSection(
  runId: string,
  receiptId: string,
  hash: string,
  offset: number,
  signal: AbortSignal,
  characters = REPORT_SOURCE_STEP,
) {
  const result = await read<ReportSectionResponse>(
    `${path(runId)}/section${queryString({ receiptId, offset, characters })}`,
    signal,
    256 * 1024,
  );
  if (
    result.data.receiptId !== receiptId ||
    result.data.sha256 !== hash ||
    result.data.offset !== offset
  )
    throw new Error("The displayed report source changed.");
  return result;
}

export function reportDownload(runId: string, receiptId: string) {
  return `/api/v1${versionPath(runId, receiptId)}/source?download=1`;
}

export async function saveDisposition(runId: string, body: ReportDispositionRequest) {
  const { data } = await write<ReportDispositionResponse>(
    `${path(runId)}/dispositions`,
    "PUT",
    body,
  );
  if (
    data.receiptId !== body.receiptId ||
    data.finding.kind !== "disposition" ||
    data.finding.findingId !== body.findingId
  ) {
    throw new Error("The finding disposition could not be verified.");
  }
  return data;
}

export async function markReportViewed(runId: string, body: ReportViewedRequest) {
  const { data } = await write<ReportViewedResponse>(`${path(runId)}/viewed`, "POST", body);
  if (data.receiptId !== body.receiptId || data.renderedBatchId !== (body.renderedBatchId ?? null))
    throw new Error("The report viewed receipt changed.");
  return data;
}

export async function reportFeedback(target: SessionAddress, body: ReportFeedbackRequest) {
  const { data } = await write<DeliveryReceiptResponse>(
    `${path(target.runId)}/feedback`,
    "POST",
    body,
  );
  if (
    data.reportRef?.receiptId !== body.receiptId ||
    data.reportRef?.reportHash !== body.reportHash
  )
    throw new Error("The feedback report reference changed.");
  return verifyReceipt(target, body.submissionId, data);
}

function path(runId: string) {
  return `/runs/${encodeURIComponent(runId)}/report`;
}
function versionPath(runId: string, receipt?: string) {
  return receipt ? `${path(runId)}/versions/${encodeURIComponent(receipt)}` : path(runId);
}
