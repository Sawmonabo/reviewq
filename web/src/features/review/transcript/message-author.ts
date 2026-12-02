import type { VisibleRow } from "./timeline-rows";

export type MessageRow = Extract<VisibleRow, { kind: "native" | "live" | "delivery" }>;
export type Author = { readonly label: string; readonly symbol: "RQ" | "Y" };

export function messageAuthor(row: MessageRow, child: boolean): Author | undefined {
  const user = row.entry
    ? row.entry.parts.some((part) => part.kind === "user_prompt")
    : Boolean(row.delivery);
  if (!user) return;
  if (row.delivery?.purpose === "thread_followup")
    return { label: "ReviewQ follow-up", symbol: "RQ" };
  if (row.delivery?.purpose === "codex_recovery") return { label: "ReviewQ", symbol: "RQ" };
  return { label: child ? "Incoming message" : "You", symbol: "Y" };
}
