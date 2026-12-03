import type { TranscriptItem, TranscriptPage } from "../../../api/generated/transcripts";
import { savedValue, saveValue } from "../../../lib/view-preferences";
import { questionKey } from "./questions/question-key";

export type ReadingAnchor = {
  readonly id: string;
  readonly rowId?: string;
  readonly offset: number;
  readonly toolEntry?: boolean;
  readonly callId?: string;
};

export type TimelineBookmark = {
  readonly entryId: string;
  readonly rowId?: string;
  readonly offset: number;
  readonly following: boolean;
  readonly generation: string;
  readonly toolEntry?: boolean;
  readonly callId?: string;
};

export const PAGE_LIMIT = 6;

export function deliveryRowKey(deliveryId: string) {
  return `delivery:${deliveryId}`;
}

export function historyKey(entry: TranscriptItem) {
  const question = entry.parts.find((part) => part.kind === "user_question");
  return question && entry.turnId
    ? `question:${questionKey({ requestId: question.requestId, turnId: entry.turnId, itemId: entry.entryId })}`
    : entry.entryId;
}

export function entriesIn(pages: readonly TranscriptPage[]) {
  const seen = new Set<string>();
  const entries: TranscriptItem[] = [];
  for (const page of pages) {
    for (const entry of page.items) {
      const key = historyKey(entry);
      if (seen.has(key)) continue;
      seen.add(key);
      entries.push(entry);
    }
  }
  return entries;
}

export function readBookmark(key: string): TimelineBookmark | undefined {
  const value = savedValue(key);
  if (
    value &&
    typeof value === "object" &&
    "entryId" in value &&
    "offset" in value &&
    "following" in value &&
    "generation" in value &&
    typeof value.entryId === "string" &&
    typeof value.offset === "number" &&
    Number.isFinite(value.offset) &&
    typeof value.following === "boolean" &&
    typeof value.generation === "string"
  ) {
    return {
      entryId: value.entryId,
      ...("rowId" in value && typeof value.rowId === "string" && value.rowId.length <= 2048
        ? { rowId: value.rowId }
        : {}),
      offset: value.offset,
      following: value.following,
      generation: value.generation,
      ...("toolEntry" in value && typeof value.toolEntry === "boolean"
        ? { toolEntry: value.toolEntry }
        : {}),
      ...("callId" in value && typeof value.callId === "string" && value.callId.length <= 256
        ? { callId: value.callId }
        : {}),
    };
  }
}

export function rememberBookmark(key: string, value: TimelineBookmark) {
  saveValue(key, value);
}

export function historyBookmark(
  host: HTMLDivElement | null,
  generation: string | undefined,
  following: boolean,
): TimelineBookmark | undefined {
  const current = visibleAnchor(host);
  if (!current || !generation) return;
  return {
    entryId: current.id,
    ...(current.rowId ? { rowId: current.rowId } : {}),
    offset: current.offset,
    following,
    generation,
    toolEntry: current.toolEntry ?? false,
    ...(current.callId ? { callId: current.callId } : {}),
  };
}

export function sameBookmark(left: TimelineBookmark, right: TimelineBookmark | undefined) {
  return (
    right &&
    left.entryId === right.entryId &&
    left.rowId === right.rowId &&
    left.offset === right.offset &&
    left.following === right.following &&
    left.generation === right.generation &&
    left.toolEntry === right.toolEntry &&
    left.callId === right.callId
  );
}

export function visibleAnchor(host: HTMLDivElement | null): ReadingAnchor | undefined {
  if (!host) return;
  const frame = host.getBoundingClientRect();
  const active = document.activeElement?.closest<HTMLElement>("[data-tool-call]");
  const focused = active?.closest<HTMLElement>("[data-transcript-item]");
  if (focused && host.contains(focused) && focused.dataset.transcriptItem) {
    const bounds = focused.getBoundingClientRect();
    if (bounds.bottom > frame.top && bounds.top < frame.bottom)
      return {
        id: focused.dataset.transcriptItem,
        ...(focused.dataset.questionRow ? { rowId: focused.dataset.questionRow } : {}),
        offset: bounds.top - frame.top,
        toolEntry: true,
        ...(active?.dataset.toolCall ? { callId: active.dataset.toolCall } : {}),
      };
  }
  for (const node of host.querySelectorAll<HTMLElement>("[data-transcript-item]")) {
    const item = node.getBoundingClientRect();
    if (item.bottom > frame.top && item.top < frame.bottom && node.dataset.transcriptItem) {
      const tool = node.querySelector<HTMLElement>("details[open] > [data-tool-call]");
      return {
        id: node.dataset.transcriptItem,
        ...(node.dataset.questionRow ? { rowId: node.dataset.questionRow } : {}),
        offset: item.top - frame.top,
        toolEntry:
          node.classList.contains("tool-entry") && node.dataset.row === node.dataset.transcriptItem,
        ...(tool?.dataset.toolCall ? { callId: tool.dataset.toolCall } : {}),
      };
    }
  }
}
