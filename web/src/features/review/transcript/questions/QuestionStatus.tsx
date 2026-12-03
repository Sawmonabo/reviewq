import type { Form } from "../../../../api/generated/sessions";
import type { Questions } from "./useQuestions";

export function QuestionStatus({
  form,
  questions,
}: {
  readonly form: Form;
  readonly questions: Questions;
}) {
  if (form.status === "submitting") return <small role="status">Sending answer…</small>;
  return (
    <>
      {form.status === "uncertain" && (
        <>
          <small role="status">Answer delivery unconfirmed</small>
          <button type="button" className="quiet-button" onClick={questions.refresh}>
            Check request
          </button>
        </>
      )}
      <button type="button" className="quiet-button" onClick={questions.onTerminal}>
        Open in terminal
      </button>
    </>
  );
}
