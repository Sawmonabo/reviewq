import { useState } from "react";
import type { Question } from "../../../../api/generated/sessions";
import { QuestionWording } from "./QuestionWording";
import { secretName } from "./secret-answers";

export function SecretQuestionField({ question }: { readonly question: Question }) {
  const [other, setOther] = useState(false);
  const options = question.options;
  return (
    <fieldset className="question-field" data-question={question.id}>
      <legend>
        <QuestionWording question={question} />
      </legend>
      {options.length > 0 && (
        <label className="field">
          Private selection
          <select
            name={secretName(question.id, "choice")}
            data-private-answer
            autoComplete="off"
            defaultValue=""
            onChange={(event) => setOther(event.currentTarget.value === "other")}
          >
            <option value="">Choose an answer</option>
            {options.map((option, index) => (
              <option key={option.label} value={index}>
                {option.label}
                {option.description && ` · ${option.description}`}
              </option>
            ))}
            {question.isOther && <option value="other">Other</option>}
          </select>
        </label>
      )}
      {(!options.length || other) && (
        <label className="field">
          Secret answer
          <input
            type="password"
            name={secretName(question.id, "text")}
            data-private-answer
            autoComplete="off"
            maxLength={8192}
          />
        </label>
      )}
    </fieldset>
  );
}
