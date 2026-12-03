import { providers } from "../../api/providers";
import { Loading } from "../../components/Loading";
import { Notice } from "../../components/Notice";
import { Policy } from "./Policy";
import { Switch } from "./Switch";
import type { useAgentPreferences } from "./useAgentPreferences";

export function AgentPreferences({
  preferences,
  disabled,
}: {
  readonly preferences: ReturnType<typeof useAgentPreferences>;
  readonly disabled: boolean;
}) {
  const { recovery, followups, resume, automatic, autoReviewConcurrency, update } = preferences;
  return (
    <section className="settings-section agent-preferences" aria-labelledby="settings-agents">
      <h3 id="settings-agents">Review automation</h3>
      {recovery.error && <Notice retry={recovery.retry}>{recovery.error}</Notice>}
      {followups.error && <Notice retry={followups.retry}>{followups.error}</Notice>}
      {(recovery.pending || followups.pending) && <Loading label="Reading agent preferences…" />}
      <fieldset className="settings-agent-policies" disabled={disabled}>
        {resume !== undefined &&
          providers()
            .agents.filter((agent) => agent.capabilities.recoversLostSession)
            .map((agent) => (
              <Policy
                key={agent.id}
                title={`Resume interrupted ${agent.name} reviews`}
                description="Continue registered reviews after a temporary usage or capacity limit."
              >
                <Switch
                  label={`Resume interrupted ${agent.name} reviews`}
                  checked={resume}
                  onChange={(value) => update({ recovery: value })}
                />
              </Policy>
            ))}
        {automatic !== undefined && (
          <Policy
            title="Review replies to my comments"
            description="Check published threads for replies until you approve the merge request."
          >
            <Switch
              label="Automatically review replies"
              checked={automatic}
              onChange={(value) => update({ automatic: value })}
            />
          </Policy>
        )}
        {autoReviewConcurrency !== undefined && (
          <Policy
            title="Simultaneous follow-ups"
            description="Active reviews finish when you lower this limit."
          >
            <select
              aria-label="Maximum simultaneous follow-ups"
              value={autoReviewConcurrency}
              onChange={(event) =>
                update({ autoReviewConcurrency: Number(event.currentTarget.value) })
              }
            >
              {Array.from({ length: 8 }, (_, index) => (
                <option key={index + 1} value={index + 1}>
                  {index + 1}
                </option>
              ))}
            </select>
          </Policy>
        )}
      </fieldset>
    </section>
  );
}
