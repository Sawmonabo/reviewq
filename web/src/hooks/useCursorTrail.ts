import { useState } from "react";

type Trail = { readonly scope: string | undefined; readonly cursors: readonly string[] };

/**
 * The cursors followed to reach the page shown, newest last. A new `scope` starts again at the
 * first page; `limit` caps how many cursors the trail keeps.
 */
export function useCursorTrail(scope?: string, limit = Infinity) {
  const [position, setPosition] = useState<Trail>();
  const trail = position && position.scope === scope ? position.cursors : [];
  return {
    trail,
    cursor: trail.at(-1),
    set: (cursors: readonly string[]) => setPosition({ scope, cursors }),
    forward: (next: string) =>
      setPosition({ scope, cursors: [...trail.slice(-(limit - 1)), next] }),
    back: () => setPosition({ scope, cursors: trail.slice(0, -1) }),
    reset: () => setPosition(undefined),
  };
}
