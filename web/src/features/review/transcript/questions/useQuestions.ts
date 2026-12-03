import { useCallback, useEffect, useState, useSyncExternalStore } from "react";
import type { Form, QuestionState } from "../../../../api/generated/sessions";
import { ApiResponseError } from "../../../../api/client";
import { answerQuestion, readQuestions } from "../../../../api/transcripts";
import type { SessionAddress } from "../../../../api/transcripts";
import { useResource } from "../../../../hooks/useResource";
import { questionDraftKey } from "../../../../lib/draft-keys";
import type { DraftStore } from "../../../../lib/drafts";
import { describeError } from "../../../../lib/presentation";
import { AttemptStore } from "../../attempt-store";
import { questionKey } from "./question-key";

export type Questions = ReturnType<typeof useQuestions>;
type Attempt = {
  readonly status: QuestionState;
  readonly drafts: readonly string[];
  readonly error?: string;
  /** Its send failed before the service answered, and the same submission is sent again. */
  readonly offersTerminal?: true;
  /** The service answered its send. */
  readonly answered?: true;
};
type QuestionView = {
  readonly form: Form;
  readonly error: string | undefined;
};

/** How long the tab waits before it sends an answer again: 1 s, doubling to 30 s. */
const FIRST_RESEND_MS = 1000;
const LAST_RESEND_MS = 30_000;

const registries = new WeakMap<DraftStore, Map<string, AttemptStore<Attempt>>>();

export function useQuestions(
  target: SessionAddress,
  store: DraftStore,
  draftName: string,
  onTerminal: () => void,
) {
  const { runId, sessionKey } = target;
  const [attempts] = useState(() => attemptsFor(store, target));
  const snapshot = useSyncExternalStore(attempts.subscribe, attempts.getSnapshot);
  const resource = useResource(
    `questions:${runId}:${sessionKey}`,
    (signal) => readQuestions(target, signal),
    questionResources(target),
  );
  const items = resource.data?.items;
  function stateFor(form: Form, failed = false): QuestionView {
    const attempt = snapshot.get(questionKey(form));
    const own = attempt && needsResponse(form.status) && !reopened(form, attempt);
    const status = own ? attempt.status : form.status;
    return {
      form: {
        ...form,
        status,
        answerable: form.answerable && status === "pending" && !failed,
        ...(own && attempt.offersTerminal ? { offersTerminal: true } : {}),
      },
      error: attempt?.error,
    };
  }
  const byKey = new Map(
    (items ?? []).map((form) => [questionKey(form), stateFor(form, Boolean(resource.error))]),
  );

  const reconcile = useCallback(
    (form: Form) => {
      const key = questionKey(form);
      const attempt = attempts.getSnapshot().get(key);
      if (!attempt || (needsResponse(form.status) && !reopened(form, attempt))) return;
      finish(store, attempt, form.status === "answered" && !form.answeredElsewhere);
      attempts.set(key, undefined);
    },
    [attempts, store],
  );

  useEffect(() => {
    for (const item of items ?? []) reconcile(item);
  }, [items, reconcile]);

  async function respond(form: Form, values: Readonly<Record<string, readonly string[]>>) {
    const key = questionKey(form);
    const current = byKey.get(key)?.form ?? form;
    if (
      current.runId !== runId ||
      current.sessionKey !== sessionKey ||
      !canAnswer(current) ||
      (attempts.getSnapshot().get(key)?.status ?? "pending") !== "pending"
    )
      return;
    const privateForm = current.questions.some((question) => question.isSecret);
    const locked = current.questions
      .filter((question) => !question.isSecret)
      .map((question) => questionDraftKey(target, current, question.id));
    for (const draft of locked) store.freeze(draft);
    const started: Attempt = { status: "submitting", drafts: locked };
    attempts.set(key, started);
    // One submission, sent again until the service answers it: the service takes it once.
    const answer = {
      submissionId: crypto.randomUUID(),
      answers: Object.fromEntries(
        Object.entries(values).map(([id, answers]) => [id, { answers: [...answers] }]),
      ),
    };
    let sending = started;
    let wait = FIRST_RESEND_MS;
    for (;;) {
      try {
        const result = await answerQuestion(target, current, answer);
        if (result.mode !== current.mode || result.blocking !== current.blocking)
          throw new ApiResponseError("conflict", "The question changed.", false);
        if (attempts.getSnapshot().get(key) !== sending) return;
        if (result.status === "pending" || !needsResponse(result.status)) {
          finish(store, started, result.status === "answered" && !result.answeredElsewhere);
          attempts.set(
            key,
            result.status === "pending" ? undefined : { status: result.status, drafts: [] },
          );
        } else attempts.set(key, { ...started, status: result.status, answered: true });
        resource.retry();
        return;
      } catch (failure) {
        if (attempts.getSnapshot().get(key) !== sending) return;
        // The service answered with a refusal: the question takes an answer again.
        if (failure instanceof ApiResponseError && !failure.retryable) {
          const error = privateForm
            ? "ReviewQ could not confirm the answer."
            : describeError(failure);
          finish(store, started, false);
          attempts.set(key, { status: "pending", drafts: [], error });
          resource.retry();
          return;
        }
        // Not answered: the same submission is sent again, and the terminal is offered.
        sending = { ...started, offersTerminal: true };
        attempts.set(key, sending);
      }
      await new Promise((resolve) => setTimeout(resolve, wait));
      wait = Math.min(wait * 2, LAST_RESEND_MS);
      if (attempts.getSnapshot().get(key) !== sending) return;
    }
  }

  const actions = [...byKey.values()];
  return {
    target,
    store,
    draftName,
    byKey,
    stateFor,
    reconcile,
    blocking: actions.filter(
      ({ form }) => form.blocking && form.mode === "agent" && needsResponse(form.status),
    ),
    nonblocking: actions.flatMap(({ form }) =>
      !form.blocking && needsResponse(form.status) ? [form] : [],
    ),
    respond,
    refresh: resource.retry,
    onTerminal,
  };
}

export function questionResources({ runId, sessionKey }: SessionAddress) {
  return [
    { kind: "session", id: sessionKey },
    { kind: "history", id: sessionKey },
    { kind: "run", id: runId },
  ] as const;
}

export function needsResponse(status: QuestionState) {
  return status === "pending" || status === "submitting";
}

export function canAnswer(form: Form) {
  return (
    form.status === "pending" &&
    form.answerable &&
    form.questions.length > 0 &&
    ((form.mode === "agent" && form.blocking) ||
      form.questions.every((question) => !question.isSecret))
  );
}

/** The service reads the question waiting again after it answered this tab's send. */
function reopened(form: Form, attempt: Attempt) {
  return form.status === "pending" && attempt.answered === true;
}

function finish(store: DraftStore, attempt: Attempt, accepted: boolean) {
  for (const key of attempt.drafts) store.finish(key, accepted);
}

function attemptsFor(store: DraftStore, { runId, sessionKey }: SessionAddress) {
  const scope = JSON.stringify([runId, sessionKey]);
  return (
    registries.get(store)?.get(scope) ??
    new AttemptStore<Attempt>({
      keep: (attempt) => needsResponse(attempt.status),
      onSize: (owner, size) => {
        const sessions = registries.get(store);
        if (!size) {
          if (sessions?.get(scope) === owner) sessions.delete(scope);
        } else if (sessions) sessions.set(scope, owner);
        else registries.set(store, new Map([[scope, owner]]));
      },
    })
  );
}
