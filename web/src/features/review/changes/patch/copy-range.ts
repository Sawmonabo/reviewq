import { readPatch } from "../../../../api/changes";
import type { PatchFile } from "../../../../api/generated/changes";
import { indexAtByte } from "./rows";
import type { PatchReadQueue } from "./read-queue";

export async function copyPatchRange(
  file: PatchFile,
  first: number,
  last: number,
  signal: AbortSignal,
  read: PatchReadQueue,
) {
  const etag = file.patchETag;
  if (!etag || first < 0 || last <= first || last > (file.byteLength ?? 0))
    throw new Error("The selected patch range changed.");
  const parts: Blob[] = [];
  for (let offset = first; offset < last;) {
    const page = await read(signal, "foreground", () => readPatch(file, signal, { offset, etag }));
    if (page.first !== offset || page.next <= offset)
      throw new Error("ReviewQ could not read the selected patch range.");
    const text = pageText(page, offset, Math.min(page.next, last));
    if (text === undefined) throw new Error("The selected patch boundary changed.");
    parts.push(new Blob([text]));
    offset = page.next;
  }
  signal.throwIfAborted();
  return new Blob(parts, { type: "text/plain" });
}

/**
 * The text of a loaded page between two byte offsets inside it; undefined when either offset
 * falls inside a character. Both copy paths cut their pages here.
 */
export function pageText(
  page: { readonly first: number; readonly next: number; readonly text: string },
  from: number,
  to: number,
) {
  const start = from === page.first ? 0 : indexAtByte(page.text, from - page.first);
  const end = to === page.next ? page.text.length : indexAtByte(page.text, to - page.first);
  if (start === undefined || end === undefined) return;
  return page.text.slice(start, end);
}
