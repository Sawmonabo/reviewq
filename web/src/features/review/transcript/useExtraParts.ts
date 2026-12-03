import { useEffect, useRef, useState } from "react";
import type { TranscriptPart } from "../../../api/generated/transcripts";
import { transcriptParts } from "../../../api/transcripts";
import type { SessionAddress } from "../../../api/transcripts";
import { describeError } from "../../../lib/presentation";

/** Parts of one long item read beyond its page, for the generation they were read in. */
type ExtraParts = {
  readonly rowId: string;
  readonly generation: string;
  readonly pages: number;
  readonly items: readonly TranscriptPart[];
  readonly next: string | null;
};

/** Reads "more parts" of one long item at a time, keeping at most four further pages of it. */
export function useExtraParts(
  target: SessionAddress,
  generation: string | undefined,
  pinned: ReadonlySet<string>,
  onNotice: (notice: string | undefined) => void,
) {
  const [extraParts, setExtraParts] = useState<ExtraParts>();
  const partsRequest = useRef<AbortController | undefined>(undefined);
  useEffect(() => () => partsRequest.current?.abort(), [generation]);

  async function moreParts(entryId: string, rowId: string, cursor: string) {
    if (!generation || partsRequest.current) return;
    if (extraParts && extraParts.rowId !== rowId && pinned.has(extraParts.rowId)) {
      onNotice("Clear the active selection before opening another long entry.");
      return;
    }
    const prior =
      extraParts?.generation === generation && extraParts.rowId === rowId ? extraParts : undefined;
    if (prior && prior.pages >= 4) {
      onNotice(
        "This entry has more parts than fit in one window. Use its complete output or open the session in the terminal.",
      );
      return;
    }
    const controller = new AbortController();
    partsRequest.current = controller;
    onNotice(undefined);
    try {
      const result = await transcriptParts(target, entryId, cursor, controller.signal);
      if (!controller.signal.aborted)
        setExtraParts({
          rowId,
          generation,
          pages: (prior?.pages ?? 0) + 1,
          items: [...(prior?.items ?? []), ...result.parts],
          next: result.nextCursor,
        });
    } catch (error) {
      if (!controller.signal.aborted) onNotice(describeError(error));
    } finally {
      if (partsRequest.current === controller) partsRequest.current = undefined;
    }
  }

  function open(extra: Omit<ExtraParts, "pages">) {
    setExtraParts({ ...extra, pages: 1 });
  }

  return { extraParts, moreParts, open };
}
