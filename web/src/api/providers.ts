import type { HostProviderDto } from "./generated";

/** The name of the agent that leads a review. */
export function providerLabel(provider: HostProviderDto): string {
  return provider === "claude" ? "Claude Code" : "Codex";
}
