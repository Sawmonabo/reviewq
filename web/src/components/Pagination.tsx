import { PageNavigation } from "./PageNavigation";

export function Pagination({
  trail,
  next,
  onPage,
}: {
  readonly trail: readonly string[];
  readonly next: string | null | undefined;
  readonly onPage: (trail: readonly string[]) => void;
}) {
  return (
    <PageNavigation
      page={trail.length + 1}
      first={trail.length ? () => onPage([]) : undefined}
      previous={trail.length ? () => onPage(trail.slice(0, -1)) : undefined}
      next={next ? () => onPage([...trail, next]) : undefined}
    />
  );
}
