import { questionDraftValues } from "./question-draft";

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
