import {
  isRichPatch,
  PATCH_SOURCE_WINDOW_BYTES,
  PATCH_WINDOW_BYTES,
} from "../../../../api/changes";
import type { PatchFile } from "../../../../api/generated/changes";

const MAX_ACTIVE_PATCHES = 8;
const MAX_ACTIVE_BYTES = 4 * 1024 * 1024;
const MAX_AHEAD_BYTES = 256 * 1024;

/** The height a file's slot is given before it is measured. */
export function estimateFile(file: PatchFile | undefined) {
  return 95 + (file && isRichPatch(file) ? Math.max(1, file.lineCount ?? 1) * 21 : 60);
}

/** The file ordinals whose patches may be drawn now, within the count and byte limits. */
export function admitPatches(
  files: ReadonlyMap<number, PatchFile>,
  first: number,
  last: number,
  backwards: boolean,
  pinned: readonly number[],
  jump: number | undefined,
  warmLarge: number | undefined,
) {
  const visible = Array.from(
    { length: Math.min(last - first + 1, MAX_ACTIVE_PATCHES) },
    (_, n) => first + n,
  );
  const ahead = backwards ? [first - 1, first - 2, last + 1] : [last + 1, last + 2, first - 1];
  const candidates = [
    ...pinned,
    first,
    ...(jump === undefined ? [] : [jump]),
    ...visible,
    ...ahead,
  ];
  const admitted = new Set<number>();
  let bytes = 0;
  for (const ordinal of candidates) {
    if (admitted.size >= MAX_ACTIVE_PATCHES) break;
    const file = files.get(ordinal);
    if (!file || admitted.has(ordinal) || file.availability !== "complete") continue;
    const rangeBytes = file.patchETag ? PATCH_SOURCE_WINDOW_BYTES * 8 : PATCH_WINDOW_BYTES * 4;
    const size = isRichPatch(file)
      ? (file.byteLength ?? MAX_ACTIVE_BYTES)
      : Math.min(file.byteLength ?? Infinity, rangeBytes);
    if (bytes + size > MAX_ACTIVE_BYTES) continue;
    if (
      !(ordinal >= first && ordinal <= last) &&
      ordinal !== jump &&
      ordinal !== warmLarge &&
      !pinned.includes(ordinal) &&
      size > MAX_AHEAD_BYTES
    )
      continue;
    admitted.add(ordinal);
    bytes += size;
  }
  return admitted;
}
