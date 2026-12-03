import { useMemo, useState } from "react";
import type { ReactNode } from "react";
import type { DiscussionDestination } from "../../../api/generated/changes";
import { threadExpansion } from "./useExpandedChangesThread";

export function ChangesThreadExpansion({
  children,
  target,
}: {
  readonly children: ReactNode;
  readonly target?: DiscussionDestination | undefined;
}) {
  const [state, setState] = useState<ReadonlyMap<string, boolean>>(() => new Map());
  const [opening, setOpening] = useState<DiscussionDestination>();
  if (opening !== target) {
    setOpening(target);
    if (target) setState(new Map(state).set(target.thread.discussionId, true));
  }
  const expansion = useMemo(
    () => ({
      state,
      target,
      update(id: string, open: boolean) {
        setState((previous) =>
          previous.get(id) === open ? previous : new Map(previous).set(id, open),
        );
      },
    }),
    [state, target],
  );
  return <threadExpansion.Provider value={expansion}>{children}</threadExpansion.Provider>;
}
