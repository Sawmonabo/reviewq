import type { Question } from "../../../../api/generated/sessions";
import { QuestionOptions } from "./QuestionOptions";
import { QuestionWording } from "./QuestionWording";

export function QuestionContent({
  items,
  showChoices = true,
}: {
  readonly items: readonly Question[];
  readonly showChoices?: boolean;
}) {
  return items.map((question) => (
    <div className="question-wording" key={question.id}>
      <p>
        <QuestionWording question={question} />
      </p>
      {showChoices && <QuestionOptions options={question.options} />}
    </div>
  ));
}
