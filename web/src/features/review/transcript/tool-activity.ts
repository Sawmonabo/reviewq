import type {
  ToolKind,
  TranscriptItem,
  TranscriptPart,
  TranscriptToolState,
} from "../../../api/generated/transcripts";
import { historyKey } from "./timeline-window";

type CallPart = Extract<TranscriptPart, { kind: "tool_call" }>;
type ResultPart = Extract<TranscriptPart, { kind: "tool_result" }>;
type ToolPart = Extract<TranscriptPart, { kind: "tool_call" | "tool_result" }>;

export type ToolCall = {
  readonly label: string;
  readonly kind: ToolKind;
  readonly toolName?: string;
  readonly detail?: string;
  /** Set when the description came from a result whose call is outside the window. */
  readonly fromResult?: true;
};

export type ToolCatalog = ReadonlyMap<string, ToolCall>;

export type ToolSummary = {
  readonly families: readonly {
    readonly label: string;
    readonly kind: ToolKind;
    readonly count: number;
  }[];
  readonly count: number;
  readonly failed: number;
  readonly running: number;
  readonly partial: boolean;
};

export type ToolRun = {
  readonly kind: "tool-run";
  readonly id: string;
  readonly anchorId: string;
  readonly members: readonly string[];
  readonly summary: ToolSummary;
  readonly open: boolean;
};

export type ReadTarget = { readonly entryId: string; readonly callId: string };
export type ReadPack = {
  readonly kind: "read-pack";
  readonly id: string;
  readonly anchorId: string;
  readonly first: ReadTarget;
  readonly files: readonly (ReadTarget & { readonly label: string })[];
  readonly summary: ToolSummary;
};

type ItemRow = {
  readonly kind: "item";
  readonly id: string;
  readonly entry: TranscriptItem;
  readonly grouped: boolean;
};

export type ActivityRow = ItemRow | ToolRun | ReadPack;

type PartGroup =
  | { readonly kind: "prose"; readonly part: TranscriptPart }
  | {
      readonly kind: "tool";
      readonly callId: string;
      readonly call: ToolCall;
      readonly state: TranscriptToolState;
      readonly parts: readonly ToolPart[];
    };

export function toolCatalog(entries: readonly TranscriptItem[]) {
  const known = new Map<string, ToolCall>();
  for (const entry of entries) {
    for (const part of entry.parts) {
      if (part.kind === "tool_call") known.set(callKey(entry, part.callId), describeCall(part));
    }
  }
  // A result whose call is outside the window carries the call's description itself.
  for (const entry of entries) {
    for (const part of entry.parts) {
      if (part.kind !== "tool_result") continue;
      const key = callKey(entry, part.callId);
      const call = resultCall(part);
      if (call && !known.has(key)) known.set(key, call);
    }
  }
  return known;
}

export function activityRows(
  entries: readonly TranscriptItem[],
  known: ToolCatalog,
  expandedRuns: ReadonlyMap<string, boolean>,
  expandedReads: ReadonlySet<string>,
  expandedCalls: ReadonlySet<string>,
  clippedStart: boolean,
  clippedEnd: boolean,
  groupKeys: ReadonlySet<string>,
): ActivityRow[] {
  const rows: ActivityRow[] = [];
  for (let index = 0; index < entries.length;) {
    const first = entries[index];
    if (!first) break;
    if (!canGroup(first, known)) {
      rows.push(item(first));
      index += 1;
      continue;
    }

    let end = index + 1;
    while (end < entries.length) {
      const next = entries[end];
      if (!next || next.turnId !== first.turnId || !canGroup(next, known)) break;
      end += 1;
    }
    const run = entries.slice(index, end);
    const anchorId =
      run.find((item) => groupKeys.has(`tools:${item.entryId}`))?.entryId ?? first.entryId;
    const id = `tools:${anchorId}`;
    const clipped = (index === 0 && clippedStart) || (end === entries.length && clippedEnd);
    const summary = summarize(run, known, clipped);
    if (summary.count > 1) {
      const members = run.map((entry) => entry.entryId);
      const override = members.find((entryId) => expandedRuns.has(entryId));
      const open =
        override !== undefined
          ? expandedRuns.get(override) === true
          : summary.running > 0 ||
            run.some((entry) =>
              entry.parts.some(
                (part) => isTool(part) && expandedCalls.has(openKey(entry.entryId, part.callId)),
              ),
            );
      rows.push({ kind: "tool-run", id, anchorId, members, summary, open });
      if (open) rows.push(...expandedRows(run, known, expandedReads, clipped, groupKeys));
    } else {
      rows.push(...run.map((entry) => item(entry)));
    }
    index = end;
  }
  return rows;
}

export function toolOnly(entry: TranscriptItem) {
  return entry.parts.length > 0 && entry.parts.every(isTool);
}

export function groupParts(
  entry: TranscriptItem,
  parts: readonly TranscriptPart[],
  known: ToolCatalog,
) {
  const groups: PartGroup[] = [];
  const local = new Map(
    parts.flatMap((part) =>
      part.kind === "tool_call" ? [[part.callId, describeCall(part)] as const] : [],
    ),
  );
  for (const part of parts) {
    if (!isTool(part)) {
      groups.push({ kind: "prose", part });
      continue;
    }
    const previous = groups.at(-1);
    const sameCall = previous?.kind === "tool" && previous.callId === part.callId;
    const call = local.get(part.callId) ??
      known.get(callKey(entry, part.callId)) ?? { label: "ToolCall", kind: "other" };
    const state = part.state === "unknown" && sameCall ? previous.state : part.state;
    const group: PartGroup = {
      kind: "tool",
      callId: part.callId,
      call,
      state,
      parts: sameCall ? [...previous.parts, part] : [part],
    };
    if (sameCall) groups[groups.length - 1] = group;
    else groups.push(group);
  }
  return groups;
}

export function openKey(entryId: string, callId: string) {
  return JSON.stringify([entryId, callId]);
}

function expandedRows(
  run: readonly TranscriptItem[],
  known: ToolCatalog,
  expandedReads: ReadonlySet<string>,
  clipped: boolean,
  groupKeys: ReadonlySet<string>,
) {
  const rows: ActivityRow[] = [];
  for (let index = 0; index < run.length;) {
    const first = run[index];
    if (!first) break;
    if (!onlyReads(first, known)) {
      rows.push(item(first, true));
      index += 1;
      continue;
    }

    let end = index + 1;
    while (end < run.length) {
      const next = run[end];
      if (!next || !onlyReads(next, known)) break;
      end += 1;
    }
    const reads = run.slice(index, end);
    const anchorId =
      reads.find((item) => groupKeys.has(`reads:${item.entryId}`))?.entryId ?? first.entryId;
    const id = `reads:${anchorId}`;
    const summary = summarize(reads, known, clipped && (index === 0 || end === run.length));
    const part = first.parts.find(isTool);
    if (part && summary.count > 1 && !reads.some((entry) => expandedReads.has(entry.entryId))) {
      const files = new Map<string, ReadTarget & { readonly label: string }>();
      for (const entry of reads) {
        for (const item of entry.parts) {
          if (!isTool(item)) continue;
          const call = known.get(callKey(entry, item.callId));
          if (item.kind === "tool_result" && !call?.fromResult) continue;
          const label = call?.detail;
          if (label && !files.has(label))
            files.set(label, { entryId: entry.entryId, callId: item.callId, label });
        }
      }
      rows.push({
        kind: "read-pack",
        id,
        anchorId,
        first: { entryId: first.entryId, callId: part.callId },
        files: [...files.values()],
        summary,
      });
    } else rows.push(...reads.map((entry) => item(entry, true)));
    index = end;
  }
  return rows;
}

function item(entry: TranscriptItem, grouped = false): ItemRow {
  return { kind: "item", id: historyKey(entry), entry, grouped };
}

function isTool(part: TranscriptPart): part is ToolPart {
  return part.kind === "tool_call" || part.kind === "tool_result";
}

function canGroup(entry: TranscriptItem, known: ToolCatalog) {
  return (
    !entry.partsCursor &&
    toolOnly(entry) &&
    entry.parts.every(
      (part) => !isTool(part) || known.get(callKey(entry, part.callId))?.kind !== "question",
    )
  );
}

function onlyReads(entry: TranscriptItem, known: ToolCatalog) {
  return entry.parts.every(
    (part) => isTool(part) && known.get(callKey(entry, part.callId))?.kind === "read",
  );
}

function summarize(
  entries: readonly TranscriptItem[],
  known: ToolCatalog,
  partial: boolean,
): ToolSummary {
  const calls = new Map<string, { label: string; kind: ToolKind; state: TranscriptToolState }>();
  for (const entry of entries) {
    for (const part of entry.parts) {
      if (!isTool(part)) continue;
      const key = callKey(entry, part.callId);
      const call = known.get(key);
      if (!call) partial = true;
      const state = part.state === "unknown" ? (calls.get(key)?.state ?? part.state) : part.state;
      calls.set(key, { label: call?.label ?? "ToolCall", kind: call?.kind ?? "other", state });
    }
  }
  const families = new Map<string, { kind: ToolKind; count: number }>();
  let failed = 0;
  let running = 0;
  for (const { label, kind, state } of calls.values()) {
    const family = families.get(label);
    families.set(label, { kind: family?.kind ?? kind, count: (family?.count ?? 0) + 1 });
    if (state === "failed") failed += 1;
    if (state === "running") running += 1;
  }
  return {
    families: [...families].map(([label, { kind, count }]) => ({ label, kind, count })),
    count: calls.size,
    failed,
    running,
    partial,
  };
}

function callKey(entry: TranscriptItem, callId: string) {
  return JSON.stringify([entry.turnId, callId]);
}

/** The call a result describes when its call is not on its page. */
function resultCall(part: ResultPart): ToolCall | undefined {
  const { name, label, toolKind, detail } = part;
  if (name === undefined || label === undefined || toolKind === undefined) return undefined;
  return {
    ...describeCall({ name, label, toolKind, ...(detail === undefined ? {} : { detail }) }),
    fromResult: true,
  };
}

function describeCall(part: Pick<CallPart, "name" | "label" | "toolKind" | "detail">): ToolCall {
  const label = part.label || "ToolCall";
  const toolName = part.name === label ? undefined : part.name;
  return {
    label,
    kind: part.toolKind,
    ...(toolName ? { toolName } : {}),
    ...(part.detail ? { detail: part.detail } : {}),
  };
}
