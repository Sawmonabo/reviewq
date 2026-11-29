import { invoke } from "./bridge.js";
import { ledgerTools, manageTools } from "./tool-schema.js";

// The host's own fields on a tool-call event. An input key that collides with one of them is
// moved under `$shadowed`.
const SHADOWED = "$shadowed";
const HOST_FIELDS = new Set(["tool", "tool_use_id", "agentId", "requestMeta", "consent", SHADOWED]);

// Claude Code names a tool the plugin registers after the plugin.
export const toolId = name => `mcp__reviewq__${name}`;

export const ledgerToolIds = ledgerTools.map(tool => toolId(tool.name));
export const manageToolIds = manageTools.map(tool => toolId(tool.name));

// Claude Code's check of a plugin's code follows `$` only into plain function calls, so the
// tools are registered from a function rather than through an object's method.
export async function registerServedTools($) {
  for (const { name, description, inputSchema } of [...ledgerTools, ...manageTools]) {
    await $.tool.register({ name, description, inputSchema });
  }
}

// The review's ledger. ReviewQ itself answers every call it can be reached for, including one
// from a conversation that is not linked and a closing call from a subagent.
export function callLedger($, state, event) {
  const context = {};
  if (state?.turn?.activeTurn) context.turnId = state.turn.activeTurn;
  if (event.agentId) context.agentId = event.agentId;
  return callTool($, "ledger", ledgerTools, state, event, context);
}

// A management call needs no linked review and proves no companion, so it names only the
// session.
export function callManage($, event) {
  return callTool($, "manage", manageTools, undefined, event, {});
}

// One bridge spawn per call. The bridge makes the signed status request that proves the
// service, then posts the call; no heartbeat or transcript work. `state` is the session's state,
// absent before it is known; `context` adds the fields only this action reads.
async function callTool($, action, tools, state, event, context) {
  const tool = tools.find(item => toolId(item.name) === event.tool);
  if (!tool) return refusal("ReviewQ does not serve this tool.");
  const call = { tool: tool.name, callId: event.tool_use_id, input: toolInput(event), ...context };
  return toolResult(await invoke($, action, state ?? { id: await $.session.id() }, call, tool.waitMs));
}

// The event spreads the tool's arguments beside the host's fields. Drop only the host's and put
// back the arguments it shadowed, so the service's validator refuses a misspelled field by the
// model's own name instead of the plugin losing it silently.
function toolInput(event) {
  const input = Object.fromEntries(Object.entries(event).filter(([key]) => !HOST_FIELDS.has(key)));
  const shadowed = event[SHADOWED];
  return shadowed && typeof shadowed === "object" ? { ...input, ...shadowed } : input;
}

// A reply's `data` becomes the tool result. Its `error`, a sentence from `invoke` or the
// bridge's text for a refused call, becomes a refusal.
export function toolResult(result) {
  if (!result.error && Object.hasOwn(result, "data")) return { result: JSON.stringify(result.data) };
  return refusal(result.error || "ReviewQ returned no result for this call.");
}

// Every refusal of a call to one of the plugin's own tools. The host gives `deny` to the model
// as the call's error result; an `isError` beside a hook's own `result` is ignored.
export function refusal(text) {
  return { deny: text };
}
