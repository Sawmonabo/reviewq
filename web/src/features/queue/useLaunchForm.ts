import { useState } from "react";
import type { RunStartRequest } from "../../api/generated/contracts";

/**
 * The launch form's instructions, filled in from `draft`, a start to change, when there is one.
 * A skill is chosen by the name and path the catalogue lists it under.
 */
export function useLaunchForm(draft?: RunStartRequest) {
  const drafted = draft?.invocation;
  const [skill, setSkill] = useState<string | undefined>(
    drafted?.kind === "skill" ? skillId(drafted.name, drafted.path) : undefined,
  );
  const [preferredInvocation, setInvocation] = useState<"skill" | "custom" | undefined>(
    drafted?.kind,
  );
  const [editedArgs, setArgs] = useState<string | undefined>(
    drafted?.kind === "skill" ? (drafted.args ?? "") : undefined,
  );
  const [prompt, setPrompt] = useState(drafted?.kind === "custom" ? drafted.prompt : "");
  const [context, setContext] = useState(draft?.context ?? "");
  const [model, setModel] = useState(draft?.model ?? "");
  const [effort, setEffort] = useState(draft?.effort ?? "");
  return {
    skill,
    setSkill,
    preferredInvocation,
    setInvocation,
    editedArgs,
    setArgs,
    prompt,
    setPrompt,
    context,
    setContext,
    model,
    setModel,
    effort,
    setEffort,
    /** Fills the form in with the options of `request`. */
    fill(request: RunStartRequest) {
      const { invocation } = request;
      setInvocation(invocation.kind);
      setSkill(invocation.kind === "skill" ? skillId(invocation.name, invocation.path) : undefined);
      setArgs(invocation.kind === "skill" ? (invocation.args ?? "") : undefined);
      if (invocation.kind === "custom") setPrompt(invocation.prompt);
      setContext(request.context ?? "");
      setModel(request.model ?? "");
      setEffort(request.effort ?? "");
    },
  };
}

/** The ID the skill choices give the skill `name` at `path`. */
function skillId(name: string, path: string | null | undefined) {
  return JSON.stringify([name, path]);
}
