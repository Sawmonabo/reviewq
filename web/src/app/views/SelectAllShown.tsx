/** Checks every eligible row shown, or clears them all when every one is checked. */
export function SelectAllShown({
  eligible,
  checked,
  onChecked,
}: {
  readonly eligible: readonly string[];
  readonly checked: number;
  readonly onChecked: (ids: readonly string[]) => void;
}) {
  return (
    <button
      type="button"
      className="select-all-reviews"
      role="checkbox"
      aria-checked={
        eligible.length > 0 && checked === eligible.length ? true : checked ? "mixed" : false
      }
      disabled={!eligible.length}
      onClick={() => onChecked(checked === eligible.length ? [] : eligible)}
    >
      <span className="row-checkbox" aria-hidden="true">
        {checked ? (checked === eligible.length ? "✓" : "−") : ""}
      </span>
      Select all shown
    </button>
  );
}
