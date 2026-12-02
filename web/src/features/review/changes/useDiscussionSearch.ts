import { useEffect, useState } from "react";
import { readDiscussionSearch } from "../../../api/discussion-search";
import { observeSnapshot } from "../../../api/events";
import type { DiscussionSearch } from "../../../api/generated";
import { useCursorTrail } from "../../../hooks/useCursorTrail";
import { describeError } from "../../../lib/presentation";

type Result = { readonly key: string; readonly data?: DiscussionSearch; readonly error?: string };

export function useDiscussionSearch(
  reviewId: string,
  revision: string,
  query: string,
  generation: number,
) {
  const scope = JSON.stringify([reviewId, revision, query, generation]);
  const { trail, cursor, forward, back, reset } = useCursorTrail(scope, 32);
  const [retry, setRetry] = useState(0);
  const [result, setResult] = useState<Result>();
  const key = JSON.stringify([scope, cursor, retry]);
  if (result && result.key !== key) setResult(undefined);

  useEffect(() => {
    if (!query) return;
    const controller = new AbortController();
    const { signal } = controller;
    async function search() {
      let response = await readDiscussionSearch(reviewId, revision, query, cursor, signal);
      for (
        let pages = 0;
        pages < 5 && !response.data.items.length && response.data.nextCursor;
        pages++
      ) {
        response = await readDiscussionSearch(
          reviewId,
          revision,
          query,
          response.data.nextCursor,
          signal,
        );
      }
      signal.throwIfAborted();
      setResult({ key, data: response.data });
      observeSnapshot(response.cursor);
    }
    void search().catch((error: unknown) => {
      if (!signal.aborted) setResult({ key, error: describeError(error) });
    });
    return () => controller.abort();
  }, [cursor, key, query, reviewId, revision]);

  const current = result?.key === key ? result : undefined;
  return {
    data: current?.data,
    error: current?.error,
    pending: Boolean(query && !current),
    retry: () => {
      reset();
      setRetry((value) => value + 1);
    },
    hasPrevious: trail.length > 0,
    previous: back,
    more: () => {
      if (current?.data?.nextCursor) forward(current.data.nextCursor);
    },
  };
}
