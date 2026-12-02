/** How one paged search is read past the pages a bounded server scan returns empty. */
type SkipEmptyPages<Page> = {
  /** The cursor of the first page; none for the start. */
  readonly first: string | undefined;
  readonly read: (cursor: string | undefined) => Promise<Page>;
  readonly hasHits: (page: Page) => boolean;
  readonly nextCursor: (page: Page) => string | null | undefined;
  /** How many empty pages are read past at most; no limit when absent. */
  readonly limit?: number;
  /** Runs before each further read. */
  readonly beforeRead?: () => void;
  /** Sees every page read, with the cursor it was read at. */
  readonly onPage?: (page: Page, cursor: string | undefined) => void;
};

/**
 * Reads the first page, then the next one while a page has no hits and names a next page.
 * Returns the last page read.
 */
export async function readUntilHits<Page>({
  first,
  read,
  hasHits,
  nextCursor,
  limit = Infinity,
  beforeRead,
  onPage,
}: SkipEmptyPages<Page>) {
  let cursor = first;
  let page = await read(cursor);
  onPage?.(page, cursor);
  for (let skipped = 0; skipped < limit && !hasHits(page); skipped++) {
    const next = nextCursor(page);
    if (!next) break;
    beforeRead?.();
    cursor = next;
    page = await read(cursor);
    onPage?.(page, cursor);
  }
  return page;
}
