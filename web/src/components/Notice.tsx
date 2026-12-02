import type { ReactNode } from "react";

export function Notice({
  children,
  retry,
}: {
  readonly children: ReactNode;
  readonly retry?: () => void;
}) {
  return (
    <div className="notice" role="status">
      <span>{children}</span>
      {retry && (
        <button type="button" onClick={retry}>
          Retry
        </button>
      )}
    </div>
  );
}
