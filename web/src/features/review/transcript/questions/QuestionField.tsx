import { useId, useRef, useState } from "react";
import type { Question } from "../../../../api/generated/sessions";
import { Notice } from "../../../../components/Notice";
import { readQuestionDraft, writeQuestionDraft } from "../../../../lib/question-draft";
import { useDraft } from "../../useDraft";
import type { DraftStore } from "../../../../lib/drafts";
import { QuestionWording } from "./QuestionWording";

export function QuestionField({
  question,
  store,
  draftKey,
  draftName,
}: {
  readonly question: Question;
  readonly store: DraftStore;
  readonly draftKey: string;
  readonly draftName: string;
}) {
  const name = useId();
  const other = useRef<HTMLTextAreaElement>(null);
  const composition = useRef(false);
  const draft = useDraft(store, draftKey);
  const [limited, setLimited] = useState(false);
  const [composing, setComposing] = useState<string>();
  const { choices, other: text } = readQuestionDraft(draft);
  const freeText = text !== null;
  const multiple = question.multiSelect === true;
  const options = question.options;
  function edit(selected: readonly string[], otherAnswer: string | null) {
    setLimited(!store.set(draftKey, draftName, writeQuestionDraft(selected, otherAnswer)));
  }
  return (
    <fieldset className="question-field" data-question={question.id}>
      <legend>
        <QuestionWording question={question} />
      </legend>
      {options.length > 0 && (
        <div className="question-choices">
          {options.map((option, index) => (
            <label key={option.label} className="question-option">
              <input
                type={multiple ? "checkbox" : "radio"}
                name={name}
                checked={choices.includes(option.label)}
                aria-labelledby={`${name}-choice-${index}`}
                aria-describedby={
                  option.description || option.preview ? `${name}-detail-${index}` : undefined
                }
                onChange={(event) => {
                  const selected = multiple
                    ? options
                        .filter(({ label }) =>
                          label === option.label ? event.target.checked : choices.includes(label),
                        )
                        .map(({ label }) => label)
                    : [option.label];
                  edit(selected, multiple ? text : null);
                }}
              />
              <span>
                <strong id={`${name}-choice-${index}`}>{option.label}</strong>
                {(option.description || option.preview) && (
                  <span id={`${name}-detail-${index}`}>
                    {option.description && <small>{option.description}</small>}
                    {option.preview && choices.includes(option.label) && (
                      <span className="question-preview">{option.preview}</span>
                    )}
                  </span>
                )}
              </span>
            </label>
          ))}
          {question.isOther && (
            <label className="question-option">
              <input
                type={multiple ? "checkbox" : "radio"}
                name={name}
                checked={freeText}
                onChange={(event) => {
                  const enabled = event.target.checked;
                  edit(multiple ? choices : [], enabled ? "" : null);
                  if (enabled) requestAnimationFrame(() => other.current?.focus());
                }}
              />
              Other
            </label>
          )}
        </div>
      )}
      {(!options.length || (question.isOther && freeText)) && (
        <label className="field">
          {options.length ? "Other answer" : "Your answer"}
          <textarea
            ref={other}
            value={composing ?? text ?? ""}
            rows={2}
            maxLength={8192}
            onCompositionStart={(event) => {
              composition.current = true;
              setComposing(event.currentTarget.value);
            }}
            onCompositionEnd={(event) => {
              composition.current = false;
              setComposing(undefined);
              edit(choices, event.currentTarget.value || (options.length ? "" : null));
            }}
            onChange={(event) => {
              const next = event.currentTarget.value;
              if (composition.current) setComposing(next);
              else edit(choices, next || (options.length ? "" : null));
            }}
          />
        </label>
      )}
      {limited && <Notice>Draft storage full. Free space before adding more text.</Notice>}
    </fieldset>
  );
}
