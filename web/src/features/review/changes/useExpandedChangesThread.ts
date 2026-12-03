import { createContext, useContext } from "react";
import type { DiscussionDestination } from "../../../api/generated/changes";

type Expansion = {
  readonly state: ReadonlyMap<string, boolean>;
  readonly update: (id: string, open: boolean) => void;
  readonly target: DiscussionDestination | undefined;
};

/** Which threads of the Changes tab are open, and the note the tab is opening. */
export const threadExpansion = createContext<Expansion | undefined>(undefined);

/** Whether the reader opened thread `id`. */
export function useExpandedChangesThread(id: string) {
  return useContext(threadExpansion)?.state.get(id) === true;
}
