import type { HostProviderDto } from "./generated/sessions";

/**
 * The report column name of each Git hosting service, lowercased as the report reader compares
 * table headings: a thread status column, and the place a thread is resolved in.
 */
export const gitHostingColumns: readonly string[] = ["gitlab"];

/** The name of the agent that leads a review. */
export function providerLabel(provider: HostProviderDto): string {
  return provider === "claude" ? "Claude Code" : "Codex";
}
