import { invoke } from "./bridge.js";
import { actionTool } from "./tool-schema.js";
import { isUnparsed, refusal, registerTool, toolId, toolResult, unparsedRefusal } from "./tools.js";

const sha = { type: "string", pattern: "^(?:[a-f0-9]{40}|[a-f0-9]{64})$" };
const digest = { type: "string", pattern: "^[a-f0-9]{64}$" };
const id = { type: "string", minLength: 1, maxLength: 512 };

const declaration = {
  type: "object",
  properties: {
    intent: { enum: ["comments", "approval", "both", "cancel"] },
    reviewedSha: sha,
    comments: { type: "array", maxItems: 50, items: {
      type: "object",
      properties: { bodySha256: digest, discussionId: id },
      required: ["bodySha256"],
      additionalProperties: false,
    } },
  },
  required: ["intent", "reviewedSha"],
  additionalProperties: false,
};

export const actionInput = { type: "object", properties: {
  operation: { enum: ["declare", "reconcile"] }, declaration,
}, required: ["operation"], additionalProperties: false };

export const actionToolId = toolId(actionTool.name);

export async function registerWorkflowTools($) {
  await registerTool($, { ...actionTool, inputSchema: actionInput });
}

export async function stageAction($, state, event) {
  // Without parsed arguments the call names no operation, and would be taken as a reconcile.
  if (isUnparsed(event)) return unparsedRefusal();
  const context = { callId: event.tool_use_id };
  const declare = event.operation === "declare";
  // A declaration answers the latest prompt in the conversation. A prompt Claude Code took after
  // it, such as one the user typed during this turn, has not entered the conversation as a
  // prompt yet, so the declaration is refused, and so is one when no prompt was seen entering.
  if (declare && (state.promptSubmitted === undefined || state.submitted !== state.promptSubmitted)) {
    return refusal("The user has a newer instruction waiting. Nothing was recorded. Read it before you declare an action.");
  }
  if (declare) {
    context.turnId = state.turn.activeTurn;
    context.declaration = event.declaration;
  }
  const result = await invoke($, declare ? "action" : "action-status", state, context, actionTool.waitMs);
  return toolResult(result);
}

export async function reportTurn($, state, event) {
  await invoke($, "hook", state, {
    generation: state.generation, turnId: event.turnId, normal: event.reason === "answer",
  });
}
