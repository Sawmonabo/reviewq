import type { TranscriptToolState } from "../../../api/generated/transcripts";
import { ItemTime } from "./ItemTime";
import type { ToolCall } from "./tool-activity";
import { ToolGlyph } from "./ToolGlyph";
import "./tool-activity.css";

export function ToolHeading({
  call,
  state,
  timestamp,
}: {
  readonly call: ToolCall;
  readonly state: TranscriptToolState;
  readonly timestamp?: string | null | undefined;
}) {
  return (
    <span className="tool-heading tool-style" data-tool-kind={call.kind}>
      <ToolGlyph kind={call.kind} />
      <span className="tool-heading-main">
        <span className="tool-name">{call.label}</span>
        {(call.detail || call.toolName) && (
          <span className="tool-description" title={call.detail || call.toolName}>
            {call.detail || call.toolName}
          </span>
        )}
      </span>
      <span className="tool-heading-meta">
        {state === "failed" && <span className="tool-failed">Failed</span>}
        {state === "running" && <span className="tool-running">Running</span>}
        {timestamp && <ItemTime timestamp={timestamp} />}
      </span>
    </span>
  );
}
