import { invoke } from "./bridge.js";
import { manageTools, reviewingTools, toolPrefix } from "./tool-schema.js";

// The host's own fields on a tool-call event. An input key that collides with one of them is
// moved under `$shadowed`.
const SHADOWED = "$shadowed";
const HOST_FIELDS = new Set(["tool", "tool_use_id", "agentId", "requestMeta", "consent", SHADOWED]);
// Claude Code still runs a call whose arguments were not valid JSON, with this one field, the
// model's text and its length, in place of the arguments.
const UNPARSED = "__unparsedToolInput";

// Claude Code names a tool the plugin registers after the plugin.
export const toolId = name => `${toolPrefix}${name}`;

export const reviewingToolIds = reviewingTools.map(tool => toolId(tool.name));
export const manageToolIds = manageTools.map(tool => toolId(tool.name));

export async function registerServedTools($) {
  for (const tool of [...reviewingTools, ...manageTools]) await registerTool($, tool);
}

// Every tool the plugin serves is registered here with its draft 2020-12 schema, the one schema
// the model reads, the MCP server lists and the service checks each call against. Claude Code
// 2.1.332 accepts any schema here and checks no plugin tool's input before the call. The draft 7
// retry, written beside each tool when the release is built, is for a host that refuses the newer
// schema form; Claude Code 2.1.332 accepts both. If the retry fails too, the caller gets the first
// refusal. Claude Code's check of a plugin's code follows `$` only into plain function calls, so
// this is a function rather than an object's method.
export async function registerTool($, { name, description, inputSchema, inputSchemaDraft07 }) {
  try {
    return await $.tool.register({ name, description, inputSchema });
  } catch (error) {
    let registered;
    try {
      registered = await $.tool.register({ name, description, inputSchema: inputSchemaDraft07 });
    } catch {
      throw error;
    }
    const reason = error?.message || error;
    $.ui.log(`reviewq: the host refused ${name} with its draft 2020-12 schema (${reason}); it is registered with its draft 7 schema`, { to: "debug" });
    return registered;
  }
}

// The review's ledger. ReviewQ itself answers every call it can be reached for, including one
// from a conversation that is not linked and a closing call from a subagent.
export function callReviewing($, state, event) {
  const context = {};
  if (state?.turn?.activeTurn) context.turnId = state.turn.activeTurn;
  if (event.agentId) context.agentId = event.agentId;
  return callTool($, "ledger", reviewingTools, state, event, context);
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
  if (isUnparsed(event)) return unparsedRefusal();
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

// A call whose arguments Claude Code could not parse reaches no service: the service would
// refuse its stand-in field as unknown, which tells the model nothing about what went wrong.
export function isUnparsed(event) {
  return Object.hasOwn(event, UNPARSED);
}

export function unparsedRefusal() {
  return refusal("The arguments were not valid JSON, so nothing was done; send the call again with one JSON object.");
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
