import { invoke } from "./bridge.js";
import { currentSettings } from "./settings.js";
import { claimDelivery, phaseOf } from "./presence.js";

const PLUGIN = "reviewq";

export function reviewqOrigin(origin) {
  return origin?.kind === "plugin" && origin.name === PLUGIN && origin.asUser === true;
}

export async function deliver($, state, offer) {
  const held = state.delivery;
  const same = offer?.deliveryId === held?.offer.deliveryId && offer?.fence === held?.offer.fence;
  if (held && (held.outcome || !offer || same)) {
    await postOutcome($, state, held);
    return;
  }
  // An attempt with nothing to post that ReviewQ no longer offers was settled by ReviewQ's own
  // read of the transcript.
  state.delivery = undefined;
  if (!offer || offer.generation !== state.generation) return;
  // Another copy of this module works the offer; it or ReviewQ settles it.
  if (!await claimDelivery($, state, offer)) return;
  const attempt = {
    offer,
    revision: state.inputRevision,
    started: false,
    candidate: undefined,
  };
  state.delivery = attempt;
  const sameSession = await $.session.id() === state.id;
  if (!canSend(state) || !sameSession) {
    await defer($, state, attempt, `linked ${state.linked}, draft ${!!state.draft}, phase ${phaseOf(state)}, same session ${sameSession}`);
    return;
  }
  // The row the prompt must follow. A conversation with no message yet has none, and the
  // prompt is then its first.
  const prior = await $.session.messages({ last: 1 });
  const read = Array.isArray(prior) && (prior.length === 0 || !!prior[0].uuid);
  if (!read || attempt.revision !== state.inputRevision) {
    await defer($, state, attempt, read ? "new input" : `no last row (${prior?.deny ?? typeof prior})`);
    return;
  }
  const authorization = await invoke($, "delivery-check", state, { offer });
  if (!authorization.data) {
    attempt.authorizationUnknown = true;
    await defer($, state, attempt, authorization.error ?? "no authorization");
    return;
  }
  if (!canSend(state) || attempt.revision !== state.inputRevision || await $.session.id() !== state.id) {
    attempt.outcome = { kind: "dropped" };
    await postOutcome($, state, attempt);
    return;
  }

  if (authorization.data.settings) {
    const wanted = authorization.data.settings;
    const observed = await currentSettings($, state);
    if (observed?.model !== wanted.model || observed.effort !== wanted.effort
        || !canSend(state) || attempt.revision !== state.inputRevision || await $.session.id() !== state.id) {
      attempt.outcome = { kind: "dropped" };
      await postOutcome($, state, attempt);
      return;
    }
  }
  attempt.started = true;
  attempt.context = authorization.data.reportContext;
  try {
    const accepted = await $.prompt.submit({ text: authorization.data.text, asUser: true });
    if (accepted.drop !== undefined && !attempt.candidate) {
      attempt.outcome = { kind: "dropped" };
    }
  } catch {
    // Nothing is posted: the prompt's own row proves it, and ReviewQ reads the transcript
    // when no row is reported.
  }
  await postOutcome($, state, attempt);
}

// The prompt's own row: the first row of ReviewQ's origin after the submit.
export function observeInput(state, event, entryId) {
  const attempt = state?.delivery;
  if (attempt?.started && !attempt.candidate && reviewqOrigin(event.origin)) {
    attempt.candidate = entryId;
  }
}

// The first step of the turn the prompt started names that turn.
export async function observeFirstStep($, state, event) {
  const attempt = state?.delivery;
  if (!attempt?.started || !attempt.candidate || attempt.outcome) return;
  attempt.outcome = {
    kind: "started", origin: PLUGIN, entryId: attempt.candidate, turnId: event.turnId,
  };
  await postOutcome($, state, attempt);
}

function canSend(state) {
  return state.linked && !state.draft && phaseOf(state) === "idle";
}

async function postOutcome($, state, attempt) {
  const { offer, outcome } = attempt;
  if (!outcome || outcome === attempt.posted || await $.session.id() !== state.id) return;
  let accepted = outcome;
  let result = await invoke($, "hook", state, { offer, outcome });
  if (result.error && attempt.authorizationUnknown && !attempt.started
      && outcome.kind === "deferred" && await $.session.id() === state.id
      && state.delivery === attempt) {
    // A lost authorization reply can leave a sealed fence. This Mod has never
    // called prompt.submit for the offer, so it can safely settle either state.
    accepted = { kind: "dropped" };
    result = await invoke($, "hook", state, { offer, outcome: accepted });
  }
  if (!result.error && state.delivery === attempt) {
    attempt.posted = accepted;
    state.delivery = undefined;
  }
}

// Leaves the offer for a later heartbeat. Why goes to Claude Code's debug log alone.
async function defer($, state, attempt, why) {
  $.ui.log(`reviewq: delivery deferred: ${why}`, { to: "debug" });
  attempt.outcome = { kind: "deferred" };
  await postOutcome($, state, attempt);
}
