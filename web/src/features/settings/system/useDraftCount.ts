import { createContext, useContext, useSyncExternalStore } from "react";
import type { DraftStore } from "../../../lib/drafts";

// The shell's draft store, for screens that only need to know how many unsent drafts it holds.
export const DraftsContext = createContext<DraftStore | undefined>(undefined);

export function useDraftCount() {
  const store = useContext(DraftsContext);
  if (!store) throw new Error("The draft store is not provided.");
  return useSyncExternalStore(store.subscribe, store.count);
}
