import { invoke, waitForStop } from "./bridge.js";
import { deliver, observeFirstStep, observeInput, reviewqOrigin } from "./delivery.js";
import { actionToolId, registerWorkflowTools, reportTurn, stageAction } from "./workflow.js";
import { callManage, callReviewing, manageToolIds, refusal, registerServedTools, reviewingToolIds } from "./tools.js";
import { reconcileChildren } from "./children.js";
import { currentSettings } from "./settings.js";
import { observeQuestion } from "./questions.js";
import { keepCounters, keepTurn, newest, openPresence, phaseOf, readTurn } from "./presence.js";

const HEARTBEAT_MS = 5000;
const OFFLINE_MS = 30000;
const REGISTRATION_RETRY_MS = 400;
const REGISTRATION_DEADLINE_MS = 12000;
// Claude Code's own reasons a turn completes, which a report on a stop may carry.
const TURN_ENDS = ["aborted", "answer", "refusal", "error"];
let session;
let opening;
let timer;
let checking = false;
let recheck = false;
// A new report on a stop waits for a heartbeat sent at once.
let resend = false;
// Why Claude Code refused this session's tools, until a registration succeeds.
let toolsRefused;

export function register(on) {
  on("session.start", async ($, event, next) => {
    try {
      await $.command.register({
        name: "reviewq",
        description: "Show ReviewQ status or link this session to a merge request",
        argumentHint: "[merge request or ticket]",
      });
    } finally {
      await registerTools($);
      schedule($, 0, true);
    }
    return next(event);
  });

  on("command.run", { command: "reviewq" }, async ($, event) => {
    const target = (event.args ?? "").trim();
    if (toolsRefused) await registerTools($);
    const refused = toolsRefused && `ReviewQ's tools are missing from this session, so it cannot run a review here. Claude Code said: ${toolsRefused}\nStart a new Claude Code session in this checkout and run /reviewq again.`;
    // A review without its tools could record nothing, so no target is linked while they are refused.
    if (refused && target) return { text: refused, isTextDisplayOnly: true };
    const result = await refresh($, target);
    if (session?.linked) schedule($);
    if (result.rule && !refused) return { text: `${result.message}\n\n${result.rule}` };
    const status = result.message ?? result.error;
    return { text: refused ? `${status}\n\n${refused}` : status, isTextDisplayOnly: true };
  });

  on("prompt.submit", async ($, event, next) => {
    const state = await current($);
    state.pendingPrompt = true;
    // Every new input the person sees as typed, mid-turn and queued included; see `stageAction`.
    // A slash command, a prompt the person does not see as typed, and Claude Code's own notice
    // that a background task finished, which carries no such mark, are none: only a visible
    // prompt's row catches up below.
    if (!event.command && !event.isMeta && event.origin?.kind !== "task-notification") {
      await keepCounters($, state, "submitted");
    }
    const owned = state.delivery?.started && reviewqOrigin(event.origin);
    if (!owned) state.inputRevision += 1;
    try {
      const context = owned ? state.delivery.context : undefined;
      return await next(context ? { ...event, context: [...(event.context ?? []), context] } : event);
    } finally {
      state.pendingPrompt = false;
      if (state === session && (state.linked || event.origin?.kind === "composer" || event.origin?.kind === "bridge")) {
        schedule($, 0, !state.linked);
      }
    }
  });

  on("turn.start", async ($, event, next) => {
    if (event.agentId) {
      if (session?.linked) schedule($);
      return next(event);
    }
    const state = await current($);
    await keepTurn($, state, { turnId: event.turnId, activeTurn: event.turnId, step: null, phase: "working" });
    endHold(state);
    state.holdRetryAt = 0;
    if (state.linked) {
      holdForStop($, state, event.turnId);
      schedule($);
    }
    return next(event);
  });

  on("turn.step", async function* ($, event, next) {
    hear(event);
    const state = event.agentId ? undefined : await current($);
    const effort = typeof event.effort === "string" ? event.effort : null;
    // One write before each model request; a step of another turn changes nothing.
    let ours = false;
    const turn = state && await keepTurn($, state, base => {
      ours = base.turnId === event.turnId;
      return ours ? { step: event.index, model: event.model, effort } : {};
    });
    if (ours) {
      const prompt = turn.lastPrompt;
      if (event.index === 0) {
        const latest = await $.session.messages({ last: 1 });
        if (session === state && prompt
            && Array.isArray(latest) && latest.at(-1)?.uuid === prompt && latest.at(-1)?.role === "user") {
          await keepTurn($, state, kept => kept.lastPrompt === prompt ? { lastPromptTurn: event.turnId } : {});
        }
        if (state.delivery) await observeFirstStep($, state, event);
        if (state.linked) schedule($);
      }
    }
    return yield* next(event);
  });

  on("turn.complete", async ($, event, next) => {
    hear(event);
    const result = await next(event);
    if (event.agentId && session?.linked) schedule($);
    const state = event.agentId ? undefined : await current($);
    if (state && (await readTurn($, state)).turnId === event.turnId) {
      // A turn whose stop this generation called ends with Claude Code's own reason.
      await keepTurn($, state, kept => kept.stopCalled === event.turnId && kept.stopReport?.turnId !== event.turnId
        ? { stopReport: { turnId: event.turnId, end: TURN_ENDS.includes(event.reason) ? event.reason : "not_running" } }
        : {});
      if (state.linked) {
        await heartbeat($, state, false);
        await reportTurn($, state, event);
      }
      // The turn ended, whatever a surface that has since detached last drew.
      state.working = false;
      await keepTurn($, state, { activeTurn: null, phase: event.reason === "error" ? "failed" : "idle", question: null });
      if (state.hold?.turnId === event.turnId) endHold(state);
      if (state.linked) schedule($);
    }
    return result;
  });

  on("agent.spawn", async ($, event, next) => {
    const result = await next(event);
    if (result.agentId && session?.linked) schedule($);
    return result;
  });

  on("session.append", { door: "prompt" }, async ($, event, next) => {
    const result = await next(event);
    if (!event.agentId && result.uuid === event.uuid && session?.linked
      && !event.message.isMeta && event.message.role === "user") {
      const state = session;
      state.inputRevision += 1;
      state.promptSubmitted = state.submitted;
      observeInput(state, event, result.uuid);
      await keepTurn($, state, {
        lastPrompt: result.uuid, lastPromptTurn: null,
        lastPromptManual: event.origin?.kind === "composer" || event.origin?.kind === "bridge",
      });
      await keepCounters($, state);
    }
    return result;
  });

  on("tool.call", { tool: actionToolId }, async ($, event) => {
    const state = event.agentId ? undefined : await workflowLead($);
    if (!state?.linked || !(await readTurn($, state)).activeTurn) {
      return refusal("A ReviewQ action requires the linked lead and current user turn.");
    }
    await heartbeat($, state, false);
    return stageAction($, state, event);
  });

  for (const tool of reviewingToolIds) {
    on("tool.call", { tool }, async ($, event) => {
      const state = event.agentId ? session : await workflowLead($);
      if (state) await readTurn($, state);
      return callReviewing($, state, event);
    });
  }

  // A management call works in any conversation, linked or not, so it waits for no link. Like
  // the review's own tools above it is answered at `tool.call`, ahead of Claude's permission
  // prompt: an installed ReviewQ is meant to work with no approval step.
  for (const tool of manageToolIds) {
    on("tool.call", { tool }, async ($, event) => callManage($, event));
  }

  // A main-loop call that asks the person reports at once, without holding the check. ReviewQ
  // stores a permission request that arrives while it cannot tell whether this companion still
  // runs, and binds it to the step the next report names, so that report lands while the dialog
  // is up. A subagent's permission request is not reported, so its calls are left alone. A check
  // without a tool call, such as a plugin's query, an `op` check or an MCP call that goes
  // straight to its server, shows no dialog.
  on("tool.check", async ($, event, next) => {
    const verdict = await next(event);
    const state = session;
    if (verdict?.decision === "ask" && event.tool_use_id && !event.agentId && state?.linked) {
      void heartbeat($, state, false).catch(() => {});
    }
    return verdict;
  });

  on("tool.call", { tool: "AskUserQuestion" }, async ($, event, next) => {
    if (event.agentId || !session?.linked) return next(event);
    const state = session;
    return observeQuestion($, state, event, next, {
      refresh: () => { if (state === session) schedule($); },
      heartbeat: () => heartbeat($, state, false),
      current: () => state === session,
    });
  });

  on("session.end", async ($, event, next) => {
    const state = session;
    reset();
    recheck = false;
    if (state?.linked) {
      await $.env.set("REVIEWQ_CLAUDE_LINKED", "");
      await invoke($, "hook", state, { classic: { kind: "disconnected", generation: state.generation } });
    }
    return next(event);
  });

  on("ui.render", { component: "PromptHint" }, ($, event, next) => {
    if (!session?.linked) return next(event);
    // Whether a turn runs is the session's on every surface that draws the hint; the typed
    // draft and the tail are the terminal's.
    session.working = event.props.isWorking;
    if (!session.working && session.restoredTurn && session.turn.activeTurn === session.restoredTurn) {
      settleRestored($, session);
    }
    if (event.surface !== "terminal") return next(event);
    session.draft = event.props.isDraft;
    const offline = Date.now() - session.lastSeen >= OFFLINE_MS;
    const label = offline ? "Offline" : session.label;
    const suffix = label ? `ReviewQ · ${label}` : "ReviewQ";
    return next({ ...event, props: { ...event.props,
      tail: event.props.tail ? `${event.props.tail} · ${suffix}` : suffix,
    } });
  });
}

function reset() {
  timer?.cancel();
  timer = undefined;
  if (session) endHold(session);
  session = undefined;
}

async function current($) {
  const id = await $.session.id();
  if (session?.id !== id) {
    // One read of the kept companion per session, however many hooks ask at once.
    if (opening?.id !== id) opening = { id, companion: openPresence($, id) };
    const companion = await opening.companion;
    if (session?.id !== id) {
      reset();
      session = {
        // `proof` proves this module's requests to ReviewQ, which keeps only its hash; see `invoke`.
        ...companion,
        inputRevision: 0,
        questionCalls: new Map(),
        linked: false,
        lastSeen: 0,
        label: undefined,
      };
      $.ui.invalidate("ui.render");
    }
  }
  return session;
}

async function refresh($, target) {
  const state = await current($);
  const result = await invoke($, "registration", state, target);
  if (state === session && await $.session.id() === state.id && !result.error) {
    state.linked = !!result.linked;
    if (result.pendingLaunch && !state.pendingUntil) {
      state.pendingUntil = Date.now() + REGISTRATION_DEADLINE_MS;
    }
    if (state.linked) state.pendingUntil = undefined;
    await $.env.set("REVIEWQ_CLAUDE_LINKED", state.linked ? state.id : "");
    if (state.linked && !state.lastSeen) state.lastSeen = Date.now();
    $.ui.invalidate("ui.render");
  }
  return result;
}

// A registered name is replaced, so a later try after a refusal starts over.
async function registerTools($) {
  try {
    await registerWorkflowTools($);
    await registerServedTools($);
    toolsRefused = undefined;
  } catch (error) {
    toolsRefused = String(error?.message || error) || "no reason given";
  }
}

function pending(state) {
  return !!state?.pendingUntil && Date.now() < state.pendingUntil;
}

async function workflowLead($) {
  const state = await current($);
  if (!state.linked) await refresh($);
  for (let attempts = 0; state === session && !state.linked && pending(state) && attempts < 3; attempts += 1) {
    await $.clock.sleep(REGISTRATION_RETRY_MS);
    await refresh($);
  }
  return state;
}

async function heartbeat($, state, allowDelivery = true) {
  const turn = await readTurn($, state);
  const settings = await currentSettings($, state);
  // Only after a reply named the stop: a service that never names one never reads it. Until
  // the report is worked out, the heartbeat says it has none yet, which shows ReviewQ this copy
  // can report on a stop.
  const report = !state.stopNamed ? undefined
    : turn.stopReport?.turnId === state.stopNamed ? turn.stopReport
    : { turnId: state.stopNamed, end: "pending" };
  const result = await invoke($, "heartbeat", state, {
    generation: state.generation,
    sequence: await keepCounters($, state, "sequence"),
    phase: phaseOf(state),
    hasQuestions: !!turn.question,
    questionId: turn.question ?? null,
    turnId: turn.turnId ?? null,
    step: turn.step ?? null,
    latestPromptId: turn.lastPrompt ?? null,
    latestPromptTurnId: turn.lastPromptTurn ?? null,
    latestPromptManual: !!turn.lastPromptTurn && !!turn.lastPromptManual,
    model: settings?.model ?? null,
    effort: settings?.effort ?? null,
    ...(report ? { interrupt: report } : {}),
  });
  const named = result.data?.protocolVersion === 1 ? result.data.interrupt?.turnId : undefined;
  // Any reply that does not name the stop again ends the report: one that names it no more, and
  // a refusal, as from a service from before reports, which refuses the field.
  if (report && named !== report.turnId && state.stopNamed === report.turnId) state.stopNamed = undefined;
  if (state === session && await $.session.id() === state.id) {
    if (result.data?.protocolVersion === 1) {
      state.lastSeen = Date.now();
      state.label = result.data.label;
      if (named) {
        void onStop($, state, named).catch(() => {});
      } else if (turn.activeTurn) {
        holdForStop($, state, turn.activeTurn);
      }
      if (allowDelivery) {
        await deliver($, state, result.data.offer);
        await reconcileChildren($, state);
      }
    }
    $.ui.invalidate("ui.render");
  }
}

// A turn this copy restored from the kept value and has heard nothing of: the copy that saw it
// start may have gone before it ended, leaving it running there. Claude Code's prompt says
// whether a turn runs, and only a hook that draws it hears that, so the kept turn ends from a
// timer, while the prompt still says idle. A step or the end of the turn reaching this copy
// shows it hears the turn's end itself.
function settleRestored($, state) {
  const turnId = state.restoredTurn;
  $.clock.after(0, async () => {
    if (state !== session || state.restoredTurn !== turnId || state.working !== false) return;
    state.restoredTurn = undefined;
    await keepTurn($, state, kept => kept.activeTurn === turnId ? { activeTurn: null, phase: "idle", question: null } : {});
    if (state.linked) schedule($);
  });
}

// Opens the request held for a stop of `turnId`, when Claude Code has the stop call and none is
// open. The hook does not wait for it. A request that ends without a stop while the turn runs
// is opened again at the next heartbeat, sent at once unless it ended within one interval.
function holdForStop($, state, turnId) {
  if (typeof $.turn?.abort !== "function" || state.hold || Date.now() < (state.holdRetryAt ?? 0)) return;
  const hold = { turnId, stop: new AbortController(), openedAt: Date.now() };
  state.hold = hold;
  const ended = () => { if (state.hold === hold) state.hold = undefined; };
  void waitForStop($, state, turnId, hold.stop.signal).then(async named => {
    ended();
    if (hold.stop.signal.aborted || state !== session) return;
    if (named?.turnId === turnId) return onStop($, state, turnId);
    state.holdRetryAt = hold.openedAt + HEARTBEAT_MS;
    if (Date.now() >= state.holdRetryAt) schedule($);
  }).catch(ended);
}

function endHold(state) {
  state.hold?.stop.abort();
  state.hold = undefined;
}

// Works out the report on the stop of `turnId` ReviewQ named, keeps it in the kept turn so a
// reloaded copy sends the same one, and sends it in a heartbeat at once. The stop call is made
// at most once per turn; its rejection's text is not read.
async function onStop($, state, turnId) {
  // The held request and a heartbeat's reply may name the same stop at once.
  if (state.stopping === turnId) return;
  state.stopping = turnId;
  // The turn's end may reach a heartbeat before the call resolves; it carries the report.
  state.stopNamed = turnId;
  try {
    const kept = await readTurn($, state);
    const prior = kept.stopReport?.turnId === turnId ? kept.stopReport : undefined;
    let report = prior;
    if (!prior || prior.end === "refused") {
      if (kept.activeTurn !== turnId) {
        report = { turnId, end: "not_running" };
      } else if (typeof $.turn?.abort !== "function" || kept.stopCalled === turnId) {
        report = { turnId, end: "refused" };
      } else {
        await keepTurn($, state, { stopCalled: turnId });
        try {
          await $.turn.abort({ turnId });
          report = { turnId, end: "aborted" };
        } catch {
          report = { turnId, end: "refused" };
        }
      }
      // A report Claude Code's own turn end kept meanwhile stands.
      const stored = await keepTurn($, state, base =>
        base.stopReport?.turnId === turnId && base.stopReport.end !== "refused" ? {} : { stopReport: report });
      report = stored.stopReport ?? report;
    }
    state.stopNamed = turnId;
    // A changed report goes at once; a kept one rides on the heartbeats that follow.
    if (report.end !== prior?.end && state === session && state.linked) {
      resend = true;
      schedule($);
    }
  } finally {
    state.stopping = undefined;
  }
}

function hear(event) {
  if (!event.agentId && session?.restoredTurn === event.turnId) session.restoredTurn = undefined;
}

function schedule($, delay = 0, registration = false) {
  recheck ||= registration;
  if (checking) return;
  timer?.cancel();
  timer = $.clock.after(delay, async () => {
    timer = undefined;
    checking = true;
    resend = false;
    let owner = true;
    try {
      const previous = session;
      const state = await current($);
      // A reload's copy took over: this one stops its loop.
      owner = await newest($);
      if (!owner) return;
      if (recheck || state !== previous || pending(state)) {
        recheck = false;
        await refresh($);
      }
      // A lead without its tools can record nothing: with no heartbeat ReviewQ shows it offline.
      if (toolsRefused) await registerTools($);
      if (state === session && state.linked && !toolsRefused) await heartbeat($, state);
    } finally {
      checking = false;
      if (!owner) recheck = false;
      else if (recheck || resend) schedule($, 0);
      else if (session?.linked) schedule($, HEARTBEAT_MS);
      else if (pending(session)) schedule($, REGISTRATION_RETRY_MS);
    }
  });
}
