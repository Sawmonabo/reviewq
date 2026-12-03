import type { Question } from "../../../../api/generated/sessions";

export function QuestionWording({ question }: { readonly question: Question }) {
  return (
    <>
      {question.header && question.question && question.header !== question.question && (
        <small>{question.header}</small>
      )}
      {question.question || question.header}
    </>
  );
}
