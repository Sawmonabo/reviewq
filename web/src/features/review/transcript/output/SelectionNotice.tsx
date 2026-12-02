import { Notice } from "../../../../components/Notice";

export function SelectionNotice({ onClear }: { readonly onClear: () => void }) {
  return (
    <Notice>
      Clear the active text selection to change output ranges.{" "}
      <button
        type="button"
        onClick={() => {
          getSelection()?.removeAllRanges();
          onClear();
        }}
      >
        Clear selection
      </button>
    </Notice>
  );
}
