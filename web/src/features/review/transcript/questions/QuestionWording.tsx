import type { Question } from "../../../../api/generated";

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
