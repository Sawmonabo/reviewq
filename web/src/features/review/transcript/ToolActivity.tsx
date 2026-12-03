import type { ToolRun, ToolSummary } from "./tool-activity";
import { ToolGlyph } from "./ToolGlyph";
import "./tool-activity.css";

export function ToolRunHeader({
  run,
  onToggle,
}: {
  readonly run: ToolRun;
  readonly onToggle: () => void;
}) {
  return (
    <button
      type="button"
      className="transcript-tool-run"
      aria-expanded={run.open}
      onClick={onToggle}
    >
      <ToolGlyph kind="other" />
      <span className="tool-run-families">
        {run.summary.families.map(({ label, kind, count }) => (
          <span className="tool-style" data-tool-kind={kind} key={label}>
            <span className="tool-name">{label}</span>
            <CallCount count={count} partial={run.summary.partial} />
          </span>
        ))}
      </span>
      <GroupStatus summary={run.summary} />
      <span className="tool-chevron" aria-hidden="true">
        ›
      </span>
    </button>
  );
}

export function CallCount({
  count,
  partial,
}: {
  readonly count: number;
  readonly partial: boolean;
}) {
  return (
    <span className="tool-count" title={partial ? "Calls shown in this history window" : undefined}>
      × {count}
      {partial && "+"}
    </span>
  );
}

export function GroupStatus({ summary }: { readonly summary: ToolSummary }) {
  return (
    <>
      {summary.failed > 0 && (
        <span className="tool-failed" role="status">
          {summary.failed} failed
        </span>
      )}
      {summary.running > 0 && (
        <span className="tool-running" role="status">
          {summary.running} running
        </span>
      )}
    </>
  );
}
