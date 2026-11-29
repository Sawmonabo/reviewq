import type { Catalog } from "../../api/generated/contracts/launch";
import type { KeyboardEvent } from "react";
import { Empty } from "../../components/PanelState";
import type { launchSkills } from "./launch-skills";
import type { LaunchTarget } from "./types";
import type { useLaunchForm } from "./useLaunchForm";

type Skill = ReturnType<typeof launchSkills>[number];
type Model = Catalog["models"][number];

/** The launch form's instructions: skill or prompt, context, and the lead model and effort. */
export function LaunchInstructions({
  busy,
  form,
  targets,
  skills,
  selectedSkill,
  invocation,
  args,
  models,
  efforts,
  onChange: clearPreview,
  onSubmitKey: submitFromField,
}: {
  readonly busy: boolean;
  readonly form: ReturnType<typeof useLaunchForm>;
  readonly targets: readonly LaunchTarget[];
  readonly skills: readonly Skill[];
  readonly selectedSkill: Skill | undefined;
  readonly invocation: "skill" | "custom";
  readonly args: string;
  readonly models: readonly Model[];
  readonly efforts: readonly string[];
  /** Any change, which makes the preview out of date. */
  readonly onChange: () => void;
  readonly onSubmitKey: (event: KeyboardEvent<HTMLInputElement | HTMLTextAreaElement>) => void;
}) {
  const { setInvocation, setSkill, setArgs, prompt, setPrompt, context, setContext } = form;
  const { model, setModel, effort, setEffort } = form;
  return (
    <fieldset className="launch-instructions stack" disabled={busy}>
      <legend className="sr-only">Review instructions</legend>
      <div className="launch-modes" role="group" aria-label="Launch type">
        <button
          type="button"
          aria-pressed={invocation === "skill"}
          onClick={() => {
            setInvocation("skill");
            clearPreview();
          }}
        >
          Existing skill
        </button>
        <button
          type="button"
          aria-pressed={invocation === "custom"}
          onClick={() => {
            setInvocation("custom");
            clearPreview();
          }}
        >
          Custom prompt
        </button>
      </div>
      {invocation === "skill" ? (
        <>
          {skills.length ? (
            <label className="field">
              Skill
              <select
                value={selectedSkill?.id ?? ""}
                onChange={(event) => {
                  setSkill(event.currentTarget.value);
                  clearPreview();
                }}
              >
                <option value="">Choose a skill</option>
                {skills.map((choice) => (
                  <option key={choice.id} value={choice.id}>
                    {choice.label}
                  </option>
                ))}
              </select>
            </label>
          ) : (
            <Empty
              title={
                targets.length === 1
                  ? "No skills in this checkout"
                  : "No shared skills in these checkouts"
              }
            >
              <button
                type="button"
                onClick={() => {
                  setInvocation("custom");
                  clearPreview();
                }}
              >
                Write a custom prompt
              </button>
            </Empty>
          )}
          {selectedSkill && (
            <details className="launch-disclosure launch-skill-source">
              <summary>Selected skill source</summary>
              <ul>
                {targets.map((target) => {
                  const source = selectedSkill.sources.get(target.reviewId);
                  return (
                    <li key={target.reviewId}>
                      {targets.length > 1 && (
                        <span>
                          {target.projectPath} !{target.iid}
                        </span>
                      )}
                      <code>{source?.path}</code>
                      {source?.description && <p>{source.description}</p>}
                    </li>
                  );
                })}
              </ul>
            </details>
          )}
          <label className="field">
            Skill arguments
            <input
              value={args}
              onKeyDown={submitFromField}
              onChange={(event) => {
                setArgs(event.currentTarget.value);
                clearPreview();
              }}
              placeholder="Use {ticket} for the current ticket key"
            />
          </label>
        </>
      ) : (
        <label className="field">
          Your prompt
          <textarea
            rows={6}
            placeholder="Describe the work you want this agent to do…"
            value={prompt}
            onKeyDown={submitFromField}
            onChange={(event) => {
              setPrompt(event.currentTarget.value);
              clearPreview();
            }}
          />
        </label>
      )}
      <label className="field">
        Additional context
        <textarea
          rows={5}
          placeholder="Add background, a specific concern, or instructions for this invocation…"
          value={context}
          onKeyDown={submitFromField}
          onChange={(event) => {
            setContext(event.currentTarget.value);
            clearPreview();
          }}
        />
      </label>
      <div className="launch-models fields">
        <label className="field">
          Lead model
          <select
            value={model}
            onChange={(event) => {
              setModel(event.currentTarget.value);
              setEffort("");
              clearPreview();
            }}
          >
            <option value="">Use CLI default</option>
            {models.map((item) => (
              <option key={item.id} value={item.id}>
                {item.label}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          Lead effort
          <select
            value={effort}
            disabled={!efforts.length}
            onChange={(event) => {
              setEffort(event.currentTarget.value);
              clearPreview();
            }}
          >
            <option value="">Use CLI default</option>
            {efforts.map((value) => (
              <option key={value}>{value}</option>
            ))}
          </select>
        </label>
      </div>{" "}
    </fieldset>
  );
}
