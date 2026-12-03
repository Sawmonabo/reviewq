import {
  isPatchScopeChanged,
  PatchRangeUnavailable,
  readPatch,
  readPatchSource,
} from "../../../../api/changes";
import type { PatchRange, PatchSourceTarget, PatchWindow } from "../../../../api/changes";
import { ApiResponseError } from "../../../../api/client";
import type { PatchFile } from "../../../../api/generated/changes";
import type { PatchLine } from "./position";
import { patchSourceRows } from "./rows";
import type { PatchRow } from "./rows";

export type SourcePage = PatchWindow & {
  readonly rows?: readonly PatchRow[];
  readonly nextRow?: number;
  readonly continuesLine?: boolean;
};

export type SourceTarget = PatchRange | { readonly row: number; readonly etag: string };

export async function readSourcePage(
  file: PatchFile,
  signal: AbortSignal,
  range: SourceTarget,
  line?: PatchLine,
  recoverEnd = false,
): Promise<SourcePage> {
  if (!file.patchETag) {
    if ("row" in range) throw new Error("The selected patch has no source validator.");
    try {
      return await readPatch(file, signal, range);
    } catch (error) {
      if (!recoverEnd || !(error instanceof PatchRangeUnavailable)) throw error;
      const length = error.reportedLength;
      if (length === undefined || (length > 0 && sourceTargetKind(range).kind === "last"))
        throw error;
      signal.throwIfAborted();
      // The failure advertises a length. Only the exact patch response proves its identity.
      const resized = { ...file, byteLength: length, patchETag: range.etag ?? null };
      return readPatch(resized, signal, length === 0 ? undefined : { last: true }).catch(
        (failure: unknown) => {
          signal.throwIfAborted();
          if (isPatchScopeChanged(failure)) throw failure;
          throw failure instanceof ApiResponseError
            ? new PatchRangeUnavailable(undefined, failure)
            : error;
        },
      );
    }
  }
  if (range.etag && range.etag !== file.patchETag)
    throw new Error("The selected patch validator changed.");
  const page = await readPatchSource(file, signal, target(range, line));
  const first = page.rows[0];
  const last = page.rows.at(-1);
  return {
    text: page.rows.map((row) => row.text).join(""),
    first: first?.sourceStart ?? page.totalBytes,
    next: last?.sourceEnd ?? page.totalBytes,
    total: page.totalBytes,
    etag: page.patchETag,
    rows: patchSourceRows(page.rows),
    ...(page.next && {
      nextRow: page.next.row,
      continuesLine: page.next.row === last?.row,
    }),
  };
}

/** Which way `target` points into the patch, with its row or byte. */
export function sourceTargetKind(target: SourceTarget) {
  if ("row" in target) return { kind: "row", at: target.row } as const;
  if ("offset" in target) return { kind: "offset", at: target.offset } as const;
  if ("before" in target) return { kind: "before", at: target.before } as const;
  return { kind: "last" } as const;
}

function target(range: SourceTarget, line?: PatchLine): PatchSourceTarget {
  if (line) return { side: line.side, line: line.number };
  const point = sourceTargetKind(range);
  switch (point.kind) {
    case "row":
      return { row: point.at };
    case "offset":
      return { byte: point.at };
    case "before":
      return { before: point.at };
    case "last":
      return { last: true };
  }
}
