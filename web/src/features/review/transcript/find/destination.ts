import type { Root } from "hast";
import type {
  TranscriptContent,
  TranscriptDocument,
  TranscriptPageResponse,
  TranscriptPart,
  TranscriptSearchDestination,
  TranscriptSearchHit,
} from "../../../../api/generated/transcripts";
import {
  canonicalTranscriptMarkdown,
  transcriptContent,
  transcriptDocument,
  transcriptPage,
  transcriptParts,
  transcriptSearchDestination,
} from "../../../../api/transcripts";
import type { SessionAddress } from "../../../../api/transcripts";
import { parseMarkdown } from "../../../../components/markdown/parse-markdown";
import { placeIn } from "../../../../components/markdown/document/placing";
import type { MarkdownHit } from "../../../../components/markdown/document/placing";
import {
  markdownText,
  domRange,
  positions,
  revealAcross,
  revealDetails,
} from "../../../../components/markdown/reading-range";
import { setHighlight } from "../../highlight";
import { completeDocument, documentSource, documentTree } from "../output/document";
import { historyKey } from "../timeline-window";

export type FindDocument = {
  readonly window: TranscriptDocument;
  readonly source: string;
  readonly tree: Root | undefined;
  readonly whole: boolean;
  // A hit in a text past the reader's limits, placed by the reader in its windows.
  readonly hit?: MarkdownHit | undefined;
};

export type FoundOutput = {
  readonly destination: TranscriptSearchDestination;
} & (
  | { readonly content: TranscriptContent; readonly tree?: Root; readonly document?: never }
  | { readonly document: FindDocument; readonly content?: never; readonly tree?: never }
);

export type PreparedDestination = {
  readonly page: TranscriptPageResponse;
  readonly rowId: string;
  readonly output: FoundOutput;
  readonly extra?: { readonly items: readonly TranscriptPart[]; readonly next: string | null };
};

const changed = "This occurrence is no longer available in the conversation.";
const highlightName = "reviewq-transcript-match";

export async function prepareDestination(
  target: SessionAddress,
  hit: TranscriptSearchHit,
  signal: AbortSignal,
): Promise<PreparedDestination> {
  const destination = await transcriptSearchDestination(target, hit.hit, signal);
  if (destination.entryId !== hit.entryId || destination.matched !== hit.matched)
    throw new Error(changed);
  const { entryId, generation, locator, contentRef, contentCursor, index, partsCursor } =
    destination;
  async function readBody(): Promise<FoundOutput> {
    if (destination.document) {
      const { byteStart, sha256, mode } = destination.document;
      const { data: window } = await transcriptDocument(
        target,
        entryId,
        generation,
        contentRef,
        { byteOffset: byteStart, sha256 },
        signal,
      );
      if (window.sha256 !== sha256) throw new Error(changed);
      const source = documentSource(window);
      if (mode === "scanned") {
        const hit = scannedHit(destination);
        return { destination, document: { window, source, tree: undefined, whole: false, hit } };
      }
      if (window.byteStart !== byteStart) throw new Error(changed);
      const whole = mode === "canonical";
      let tree;
      if (whole) {
        if (window.result.state !== "source" || !window.result.canonical) throw new Error(changed);
        tree = parseMarkdown(await canonicalTranscriptMarkdown(target, contentRef, window, signal));
      } else if (mode !== "source") {
        tree = documentTree(window, source);
      }
      if (mode !== "source" && !tree) throw new Error(changed);
      if (mode === "table_body" && window.result.state !== "table") throw new Error(changed);
      const text = tree ? markdownText(tree, mode === "table_body") : source;
      if (!positions(text, destination)) throw new Error(changed);
      return { destination, document: { window, source, tree, whole } };
    }
    const settled =
      destination.markdown && destination.offset === 0 && (destination.outputBytes ?? 0) >= 8 * 1024
        ? await completeDocument(target, entryId, generation, contentRef, signal)
        : undefined;
    const prepared = settled === "paged" ? undefined : settled;
    const content =
      prepared?.content ??
      (await transcriptContent(
        target,
        entryId,
        generation,
        contentRef,
        contentCursor ?? undefined,
        signal,
      ));
    if (content.offset !== destination.offset) throw new Error(changed);
    const tree = destination.markdown
      ? prepared?.window
        ? documentTree(prepared.window, content.text)
        : parseMarkdown(content.text)
      : undefined;
    if (destination.markdown && (!tree || !content.complete)) throw new Error(changed);
    if (!positions(tree ? markdownText(tree) : content.text, destination)) throw new Error(changed);
    return { destination, content, ...(tree ? { tree } : {}) };
  }
  const [expectedPage, output] = await Promise.all([
    transcriptPage(target, { aroundId: entryId, locator }, signal),
    readBody(),
  ]);
  const occurrences = expectedPage.data.items.filter((row) => row.entryId === entryId);
  const page =
    occurrences.length > 1
      ? await transcriptPage(target, { aroundId: entryId, locator, limit: 1 }, signal)
      : expectedPage;
  const matching = page.data.items.filter((row) => row.entryId === entryId);
  const entry = matching[0];
  if (!entry || matching.length !== 1 || page.data.generation !== generation || page.data.reset)
    throw new Error(changed);
  let extra;
  if (index !== null && !entry.parts.some((part) => part.index === index)) {
    if (!partsCursor) throw new Error(changed);
    const result = await transcriptParts(target, entryId, partsCursor, signal);
    if (!result.parts.some((part) => part.index === index)) throw new Error(changed);
    extra = { items: result.parts, next: result.nextCursor };
  }
  signal.throwIfAborted();
  // The read can race an in-place replacement even when the agent's transcript keeps its generation.
  await transcriptSearchDestination(target, hit.hit, signal);
  return {
    page,
    rowId: historyKey(entry),
    output,
    ...(extra ? { extra } : {}),
  };
}

export function holdOccurrence(
  view: HTMLElement,
  rowId: string,
  match: TranscriptSearchDestination,
  signal: AbortSignal,
  onReveal: () => void,
  onUnavailable: () => void,
) {
  let frame = 0;
  let inset: number | undefined;
  // A hit in a text past the reader's limits waits for the scan to reach its window.
  const deadline = performance.now() + (match.document?.mode === "scanned" ? 15_000 : 1200);
  const observer = new ResizeObserver(() => {
    if (inset === undefined) return schedule();
    // Layout settled after the selected range was already visible. Correct its inset
    // within this delivery, before the browser paints the shifted content.
    cancelAnimationFrame(frame);
    paint();
  });
  observer.observe(view);
  const spacer = view.querySelector(".timeline-spacer");
  if (spacer) observer.observe(spacer);
  view.addEventListener("scroll", schedule, { passive: true });
  signal.addEventListener("abort", close, { once: true });
  schedule();

  function schedule() {
    if (!frame && !signal.aborted) frame = requestAnimationFrame(paint);
  }

  function paint() {
    frame = 0;
    if (signal.aborted) return;
    const projected = revealOccurrence(view, rowId, match, inset);
    if (projected !== undefined && inset === undefined) {
      inset = projected;
      onReveal();
    }
    if (inset !== undefined) return;
    if (performance.now() < deadline) schedule();
    else {
      close();
      onUnavailable();
    }
  }

  function close() {
    cancelAnimationFrame(frame);
    observer.disconnect();
    view.removeEventListener("scroll", schedule);
    signal.removeEventListener("abort", close);
  }
}

export function clearOccurrence() {
  setHighlight(highlightName, []);
}

function revealOccurrence(
  view: HTMLElement,
  rowId: string,
  match: TranscriptSearchDestination,
  inset?: number,
) {
  const row = view.querySelector(`[data-row="${CSS.escape(rowId)}"]`);
  const body = row?.querySelector<HTMLElement>("[data-find-body]");
  const scope = match.document?.mode === "table_body" ? body?.querySelector("tbody") : body;
  const hit = match.document?.mode === "scanned" ? scannedHit(match) : undefined;
  const placed = scope && (hit ? placeIn(scope, hit) : domRange(scope, match));
  // Drawn but not found in the drawn text: the reader opened its source mode at the hit.
  if (placed === "unplaced") return 0;
  const range = placed === "pending" ? undefined : placed;
  if (!body || !range) return;
  revealDetails(range.startContainer, body);
  revealDetails(range.endContainer, body);
  if (!revealAcross(range, body)) return;
  const rect = range.getBoundingClientRect();
  if (!rect.height) return;
  const bounds = view.getBoundingClientRect();
  if (inset !== undefined || rect.top < bounds.top + 32 || rect.bottom > bounds.bottom - 12) {
    const movement = rect.top - bounds.top - (inset ?? bounds.height * 0.32);
    if (Math.abs(movement) > 1) view.scrollTop += movement;
  }
  const visible = range.getBoundingClientRect();
  if (
    visible.top < bounds.top - 1 ||
    visible.top >= bounds.bottom ||
    (visible.height <= bounds.height && visible.bottom > bounds.bottom + 1)
  )
    return;
  setHighlight(highlightName, [range]);
  return visible.top - bounds.top;
}

function scannedHit(match: TranscriptSearchDestination): MarkdownHit | undefined {
  const document = match.document;
  if (!document) return;
  return {
    windowStart: document.byteStart,
    displayedStart: match.startUtf16,
    nextWindowStart: document.nextWindowStart ?? undefined,
    displayedEnd: match.endUtf16,
    matched: match.matched,
    sourceStart: document.sourceStart ?? undefined,
    sourceEnd: document.sourceEnd ?? undefined,
  };
}
