import { useState } from "react";
import type { HostProviderDto } from "../../api/generated/sessions";
import { submits } from "../../lib/submit-key";

export function RegistrationGuide({
  provider,
  target,
  selected,
  advanced,
  agentSessionId,
  onAdvanced,
  onAgentSessionId,
  onRegister,
  disabled,
}: {
  readonly provider: HostProviderDto;
  readonly target: string | undefined;
  readonly selected: boolean;
  readonly advanced: boolean;
  readonly agentSessionId: string;
  readonly onAdvanced: (open: boolean) => void;
  readonly onAgentSessionId: (next: string) => void;
  readonly onRegister: () => void;
  readonly disabled: boolean;
}) {
  const [copy, setCopy] = useState<"copied" | "manual">();
  const agent = provider === "claude" ? "Claude Code" : "Codex";
  const command = target ? `${provider === "claude" ? "/reviewq" : "$reviewq"} ${target}` : "";

  async function copyCommand() {
    try {
      await navigator.clipboard.writeText(command);
      setCopy("copied");
    } catch {
      setCopy("manual");
    }
  }
  return (
    <div className="registration-guide stack">
      <label className="field">
        Run inside {agent}
        <textarea
          aria-label="Registration command"
          readOnly
          rows={2}
          value={command}
          placeholder={selected ? "Waiting for the merge request URL" : "Choose a merge request"}
        />
      </label>
      <button
        type="button"
        className="registration-copy"
        aria-live="polite"
        disabled={!command || disabled}
        onClick={() => void copyCommand()}
      >
        {copy === "copied" ? "Command copied" : "Copy command"}
      </button>
      <p className="meta">
        {copy === "manual"
          ? "Select and copy the command above."
          : "Your agent supplies its session identity automatically. The registered session will appear here."}
      </p>
      <details
        className="launch-disclosure"
        open={advanced}
        onToggle={(event) => onAdvanced(event.currentTarget.open)}
      >
        <summary>Attach by session ID</summary>
        <label className="field">
          Exact conversation or thread ID
          <input
            aria-label="Session ID"
            value={agentSessionId}
            onKeyDown={(event) => {
              if (!event.defaultPrevented && submits(event.nativeEvent)) {
                event.preventDefault();
                onRegister();
              }
            }}
            maxLength={200}
            onChange={(event) => onAgentSessionId(event.currentTarget.value)}
            placeholder="Paste the session ID"
            disabled={disabled || !selected}
          />
        </label>
      </details>
      <p className="meta">Linking a session keeps the current review state.</p>
    </div>
  );
}
