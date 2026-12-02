import { questionDraftValues } from "./question-draft";

/** The run a message, quote, feedback or disposition draft belongs to. */
type DraftRun = {
  readonly reviewId: string;
  readonly runId: string;
  readonly leadSessionKey: string;
};
/** The report version a quote, feedback or disposition draft belongs to. */
type DraftReport = { readonly receiptId: string; readonly sha256: string };
/** The session a question draft belongs to. */
type DraftSession = { readonly runId: string; readonly sessionKey: string };
/** The question form a draft answers; a form read before its turn is known has none. */
type DraftQuestion = {
  readonly requestId: string;
  readonly itemId: string;
  readonly turnId: string | null;
};

/** The key of the follow-up message draft to a run's lead session. */
export function messageDraftKey(run: DraftRun) {
  return JSON.stringify(["message", run.reviewId, run.runId, run.leadSessionKey]);
}

/** The key of the quote draft taken from a report version. */
export function quoteDraftKey(run: DraftRun, report: DraftReport) {
  return JSON.stringify(["quote", ...reportScope(run, report)]);
}

/** The key of the feedback draft on a report version. */
export function feedbackDraftKey(run: DraftRun, report: DraftReport) {
  return JSON.stringify(["feedback", ...reportScope(run, report)]);
}

/** The key of the disposition draft of one finding of a report version. */
export function dispositionDraftKey(run: DraftRun, report: DraftReport, findingId: string) {
  return JSON.stringify(["disposition", ...reportScope(run, report), findingId]);
}

/** The key of the answer draft to one question of a form. */
export function questionDraftKey(
  session: DraftSession,
  form: DraftQuestion & { readonly turnId: string },
  questionId: string,
) {
  return JSON.stringify(["question", ...questionScope(session, form), questionId]);
}

/** What every answer draft key of a form starts with. */
export function questionDraftPrefix(session: DraftSession, form: DraftQuestion) {
  return JSON.stringify(["question", ...questionScope(session, form)]).slice(0, -1) + ",";
}

/** The text a draft dialog shows for the draft saved under `key`. */
export function draftContent(key: string, text: string) {
  if (key.startsWith('["question",')) return questionDraftValues(text).join(", ");
  if (!key.startsWith('["quote",')) return text;
  try {
    const value: unknown = JSON.parse(text);
    if (value && typeof value === "object" && "text" in value && typeof value.text === "string")
      return value.text;
  } catch {
    /* Preserve the charged draft string. */
  }
  return text;
}

/** The review, run and tab a draft saved under `key` belongs to, when its key names them. */
export function draftRoute(
  key: string,
): { review: string; run: string; tab: "agent" | "findings" } | undefined {
  try {
    const value: unknown = JSON.parse(key);
    if (
      Array.isArray(value) &&
      (value[0] === "message" ||
        value[0] === "feedback" ||
        value[0] === "disposition" ||
        value[0] === "quote") &&
      typeof value[1] === "string" &&
      typeof value[2] === "string"
    ) {
      return {
        review: value[1],
        run: value[2],
        tab: value[0] === "message" ? "agent" : "findings",
      };
    }
  } catch {
    /* Draft keys are local to this tab. */
  }
}

function reportScope(run: DraftRun, report: DraftReport) {
  return [run.reviewId, run.runId, run.leadSessionKey, report.receiptId, report.sha256];
}

function questionScope(session: DraftSession, { requestId, turnId, itemId }: DraftQuestion) {
  const opening = [session.runId, session.sessionKey, requestId, itemId];
  return turnId === null ? opening : [...opening, turnId];
}
