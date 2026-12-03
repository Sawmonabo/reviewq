import type { Form } from "../../../../api/generated/sessions";
import type { Questions } from "./useQuestions";

export function QuestionStatus({
  form,
  questions,
}: {
  readonly form: Form;
  readonly questions: Questions;
}) {
  const terminal = (
    <button type="button" className="quiet-button" onClick={questions.onTerminal}>
      Open in terminal
    </button>
  );
  if (form.status !== "submitting") return terminal;
  return (
    <>
      <small role="status">Sending answer…</small>
      {form.offersTerminal && terminal}
    </>
  );
}
