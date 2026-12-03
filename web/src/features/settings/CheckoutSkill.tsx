import { useEffect, useRef, useState } from "react";
import type { AgentProviderInfo } from "../../api/generated/providers";
import type { CheckoutSkillsRequest, Skill } from "../../api/generated/settings";
import { checkoutSkills } from "../../api/settings";
import { Notice } from "../../components/Notice";
import { describeError } from "../../lib/presentation";

type SkillsRead =
  | { readonly kind: "loaded"; readonly skills: readonly Skill[] }
  | { readonly kind: "failed"; readonly error: string };

// The checkout's skill list. While a read runs, the last answer stays shown.
type CheckoutSkillState =
  | { readonly kind: "unread" }
  | { readonly kind: "reading"; readonly previous?: SkillsRead | undefined }
  | SkillsRead;

export function CheckoutSkill({
  body,
  agent,
  selected,
  onSelect,
}: {
  readonly body: CheckoutSkillsRequest;
  readonly agent: AgentProviderInfo;
  readonly selected: Skill | null;
  readonly onSelect: (skill: Skill | null) => void;
}) {
  const [state, setState] = useState<CheckoutSkillState>({ kind: "unread" });
  const request = useRef<AbortController | undefined>(undefined);
  const provider = agent.name;
  const canBrowse = Boolean(body.checkout.trim());
  const pending = state.kind === "reading";
  const shown =
    state.kind === "reading" ? state.previous : state.kind === "unread" ? undefined : state;
  const loaded = shown?.kind === "loaded" ? shown.skills : undefined;
  const skills = loaded ?? [];
  useEffect(() => () => request.current?.abort(), []);

  async function browse() {
    if (!canBrowse || pending) return;
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setState({ kind: "reading", previous: shown });
    try {
      const { data } = await checkoutSkills(body, controller.signal);
      if (!controller.signal.aborted) setState({ kind: "loaded", skills: data.skills });
    } catch (error) {
      if (!controller.signal.aborted) setState({ kind: "failed", error: describeError(error) });
    }
  }

  return (
    <div className="settings-provider-skill stack">
      <div className="settings-inline">
        <h4>{provider}</h4>
        <button
          type="button"
          className="quiet-button"
          aria-label={`Find ${provider} skills`}
          disabled={!canBrowse || pending}
          onClick={() => void browse()}
        >
          {pending ? "Reading checkout…" : "Find skills"}
        </button>
      </div>
      <label className="field">
        Default skill
        <select
          aria-label={`${provider} default skill`}
          disabled={!canBrowse || pending}
          value={selected?.path ?? ""}
          onChange={(event) =>
            onSelect(skills.find((skill) => skill.path === event.currentTarget.value) ?? null)
          }
        >
          <option value="">Choose at launch</option>
          {selected && !skills.some((skill) => skill.path === selected.path) && (
            <option value={selected.path}>
              {selected.name}
              {loaded && " · Unavailable"}
            </option>
          )}
          {skills.map((skill) => (
            <option value={skill.path} key={skill.path}>
              {skill.name} · {skill.path}
            </option>
          ))}
        </select>
      </label>
      {shown?.kind === "failed" && shown.error && <Notice>{shown.error}</Notice>}
    </div>
  );
}
