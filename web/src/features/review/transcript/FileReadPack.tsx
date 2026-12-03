import type { ReadPack, ReadTarget } from "./tool-activity";
import { CallCount, GroupStatus } from "./ToolActivity";
import { ToolGlyph } from "./ToolGlyph";
import "./tool-activity.css";

export function FileReadPack({
  pack,
  onInspect,
}: {
  readonly pack: ReadPack;
  readonly onInspect: (target: ReadTarget) => void;
}) {
  return (
    <div className="transcript-read-pack">
      <div className="tool-heading tool-style" data-tool-kind="read">
        <ToolGlyph kind="read" />
        <span className="tool-heading-main">
          <span className="tool-name">FileRead</span>
          <CallCount count={pack.summary.count} partial={pack.summary.partial} />
        </span>
        <GroupStatus summary={pack.summary} />
      </div>
      <button
        type="button"
        className="tool-inspect-link quiet-button"
        onClick={() => onInspect(pack.first)}
      >
        Inspect calls{pack.files.length > 6 ? ` · ${pack.files.length - 6} more files` : ""}
      </button>
      {pack.files.length > 0 && (
        <span className="tool-read-files">
          {pack.files.slice(0, 6).map((file) => (
            <button
              type="button"
              className="quiet-button"
              key={file.label}
              title={file.label}
              onClick={() => onInspect(file)}
            >
              {file.label}
            </button>
          ))}
        </span>
      )}
    </div>
  );
}
