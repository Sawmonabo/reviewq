import type { ReactNode } from "react";

type SprintChoice = { readonly id: string };

/**
 * One board's sprints in a sprint picker: a checkbox for each sprint whose `searchKey` holds
 * `query`, in `compare` order when given. The `selected` keys show as checked unless `shown` is
 * false. A sprint not checked is disabled while `busy` or once `cap` sprints are selected.
 * `noMatch` shows when a query matches none; `children` follow the list.
 */
export function SprintBoardGroup<T extends SprintChoice>({
  name,
  className,
  optionClassName,
  choices,
  query,
  searchKey,
  compare,
  selected,
  shown = true,
  keyOf,
  cap,
  busy = false,
  noMatch,
  render,
  onChange,
  children,
}: {
  readonly name: string;
  readonly className: string;
  readonly optionClassName: string;
  readonly choices: readonly T[];
  readonly query: string;
  readonly searchKey: (choice: T) => string;
  readonly compare?: (left: T, right: T) => number;
  readonly selected: readonly string[];
  readonly shown?: boolean;
  readonly keyOf: (choice: T) => string;
  readonly cap: number;
  readonly busy?: boolean;
  readonly noMatch?: ReactNode;
  readonly render: (choice: T) => ReactNode;
  readonly onChange: (next: readonly string[]) => void;
  readonly children?: ReactNode;
}) {
  const matching = choices.filter((choice) =>
    searchKey(choice).toLocaleLowerCase().includes(query),
  );
  if (compare) matching.sort(compare);
  return (
    <fieldset className={className}>
      <legend>{name}</legend>
      {matching.map((choice) => {
        const key = keyOf(choice);
        const checked = shown && selected.includes(key);
        return (
          <label key={choice.id} className={optionClassName}>
            <input
              type="checkbox"
              checked={checked}
              disabled={busy || (!checked && selected.length >= cap)}
              onChange={(event) =>
                onChange(
                  event.currentTarget.checked
                    ? [...selected, key]
                    : selected.filter((item) => item !== key),
                )
              }
            />
            {render(choice)}
          </label>
        );
      })}
      {!matching.length && query && noMatch}
      {children}
    </fieldset>
  );
}
