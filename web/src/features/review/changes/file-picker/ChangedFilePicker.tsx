import { useId, useRef, useState } from "react";
import { Icon } from "../../../../components/Icon";
import { splitPath } from "../file-search";
import { FileDialog } from "./FileDialog";
import type { FileChoices } from "./FileDialog";

type Props = FileChoices & {
  readonly position: number;
  readonly total: string | undefined;
  readonly pending: boolean;
  readonly navigation: {
    readonly previous: boolean;
    readonly next: boolean;
    readonly onStep: (direction: -1 | 1) => void;
  };
  readonly onOpen: () => void;
};

export function ChangedFilePicker(props: Props) {
  const { selected, position, total, pending, navigation, onOpen } = props;
  const id = useId();
  const trigger = useRef<HTMLButtonElement>(null);
  const [opening, setOpening] = useState<{ fileId: string | undefined }>();
  const fileName = selected
    ? splitPath(selected.newPath).name
    : pending
      ? "Loading files…"
      : "Changed files";
  const ordinal =
    total === "0" ? undefined : total ? `${position} of ${total}` : `File ${position}`;

  return (
    <nav
      className="changes-file-nav"
      aria-label="Changed file navigation"
      onKeyDown={(event) => {
        if (event.target instanceof Element && event.target.closest("dialog")) return;
        if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
        event.preventDefault();
        navigation.onStep(event.key === "ArrowLeft" ? -1 : 1);
      }}
    >
      <button
        type="button"
        className="changes-picker-trigger"
        ref={trigger}
        aria-haspopup="dialog"
        aria-controls={opening ? id : undefined}
        aria-expanded={Boolean(opening)}
        aria-label="Choose a changed file"
        aria-describedby={`${id}-position`}
        title={selected?.newPath}
        onClick={() => {
          onOpen();
          setOpening({ fileId: selected?.fileId });
        }}
      >
        <Icon name="file" size={13} />
        <span className="changes-current-name" aria-hidden="true">
          {fileName}
        </span>
        <span className="changes-picker-position" aria-hidden="true">
          {ordinal}
          <Icon name="chevron" size={12} />
        </span>
      </button>
      <span id={`${id}-position`} hidden>
        {[selected?.newPath, ordinal].filter(Boolean).join(" · ")}
      </span>
      {(["Previous", "Next"] as const).map((label) => {
        const previous = label === "Previous";
        const available = previous ? navigation.previous : navigation.next;
        return (
          <button
            key={label}
            type="button"
            className="changes-file-step"
            aria-label={`${label} file`}
            aria-keyshortcuts={previous ? "ArrowLeft" : "ArrowRight"}
            aria-disabled={!available}
            title={`${label} file (${previous ? "←" : "→"} when focused here)`}
            onClick={() => available && navigation.onStep(previous ? -1 : 1)}
          >
            <Icon name={previous ? "chevronLeft" : "chevronRight"} size={14} />
          </button>
        );
      })}
      {opening && (
        <FileDialog
          id={id}
          trigger={trigger}
          visibleFileId={opening.fileId}
          onClose={() => setOpening(undefined)}
          picker={props}
        />
      )}
    </nav>
  );
}
