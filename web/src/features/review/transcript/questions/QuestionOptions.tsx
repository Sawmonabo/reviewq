import type { Choice } from "../../../../api/generated/sessions";
import type { RecordedAnswer } from "../../../../api/generated/transcripts";

export function QuestionOptions({
  options,
  answer,
}: {
  readonly options: readonly Choice[];
  readonly answer?: RecordedAnswer | undefined;
}) {
  return (
    <>
      {options.length > 0 && (
        <ul>
          {options.map((option) => (
            <li key={option.label}>
              {option.label}
              {answer?.chosen.includes(option.label) && (
                <small className="question-chosen">Selected</small>
              )}
              {option.description && ` · ${option.description}`}
              {option.preview && <span className="question-preview">{option.preview}</span>}
            </li>
          ))}
        </ul>
      )}
      {answer?.written.map((written) => (
        <p className="question-written-answer" key={written}>
          <strong>Recorded answer</strong> {written}
        </p>
      ))}
    </>
  );
}
