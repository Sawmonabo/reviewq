import { providers } from "../../../api/providers";

/** The agent's declared mark; an agent the lists do not name draws nothing. */
export function AgentMark({ provider }: { readonly provider: string }) {
  const mark = providers().agentFor(provider)?.mark;
  if (!mark) return null;
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={mark.strokeWidth}
      strokeLinecap={mark.roundCaps ? "round" : undefined}
      strokeLinejoin={mark.roundCaps ? "round" : undefined}
      aria-hidden="true"
    >
      <path d={mark.path} />
    </svg>
  );
}
