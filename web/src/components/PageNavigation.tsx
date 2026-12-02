export function PageNavigation({
  page,
  first,
  previous,
  next,
}: {
  readonly page: number;
  readonly first: (() => void) | undefined;
  readonly previous: (() => void) | undefined;
  readonly next: (() => void) | undefined;
}) {
  if (page === 1 && !next) return null;
  return (
    <nav className="pagination" aria-label="Result pages">
      {first && (
        <button type="button" onClick={first}>
          First page
        </button>
      )}
      <button type="button" disabled={!previous} onClick={previous}>
        Previous
      </button>
      <span className="meta">Page {page}</span>
      <button type="button" disabled={!next} onClick={next}>
        Next
      </button>
    </nav>
  );
}
