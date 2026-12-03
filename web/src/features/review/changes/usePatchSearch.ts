import { useState } from "react";
import type { PatchSearch } from "../../../api/generated/changes";
import { readPatchSearch } from "../../../api/patch-search";
import { useCursorTrail } from "../../../hooks/useCursorTrail";
import { useResource } from "../../../hooks/useResource";
import { readUntilHits } from "../skip-empty-pages";

export function usePatchSearch(
  reviewId: string,
  revision: string,
  query: string,
  visibleFileId: string | undefined,
) {
  const key = JSON.stringify([reviewId, revision, query, visibleFileId]);
  const { trail, cursor, forward, back, reset } = useCursorTrail(key);
  const [lastResults, setLastResults] = useState<{
    readonly key: string;
    readonly data: PatchSearch;
  }>();
  const resource = useResource(JSON.stringify(["patch-search", key, cursor]), async (signal) => {
    if (!query || new TextEncoder().encode(query).length > 256) return { cursor: "", data: null };
    function read(next: string | undefined) {
      return readPatchSearch(reviewId, revision, query, signal, {
        ...(next && { cursor: next }),
        ...(visibleFileId && { visibleFileId }),
      });
    }
    // A bounded server scan may report progress without any results in this page.
    const page = await readUntilHits({
      first: cursor,
      read,
      hasHits: (next) => next.data.items.length > 0,
      nextCursor: (next) => next.data.nextCursor,
      limit: 4,
      beforeRead: () => signal.throwIfAborted(),
    });
    signal.throwIfAborted();
    if (page.data.items.length) setLastResults({ key, data: page.data });
    return page;
  });
  const known = lastResults?.key === key ? lastResults.data : undefined;
  const data = resource.data;
  return {
    ...resource,
    items: data?.items.length ? data.items : (known?.items ?? []),
    exhausted: Boolean(known && data && !data.nextCursor && !data.items.length),
    hasPrevious: trail.length > 0,
    previous: back,
    reset: () => {
      reset();
      setLastResults(undefined);
    },
    more: () => {
      if (data?.nextCursor) forward(data.nextCursor);
    },
  };
}
