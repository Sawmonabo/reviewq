import type { Preview } from "../../api/generated/launch";
import { agentShortLabel } from "../../api/providers";

/** One previewed start: its MR, then its checkout, agent and options, then the prompt it sends. */
export function LaunchPreview({
  item,
  title,
  open,
}: {
  readonly item: Preview;
  readonly title: string | undefined;
  readonly open: boolean;
}) {
  return (
    <details className="launch-preview-panel" open={open}>
      <summary>
        <strong>{title}</strong> · <code>{item.sourceSha}</code>
      </summary>
      <div className="stack">
        <p className="meta">
          <code>{item.checkout}</code> · {agentShortLabel(item.provider)}
          {item.model && ` · ${item.model}`}
          {item.effort && ` · ${item.effort}`}
        </p>
        <pre className="launch-preview">{item.prompt}</pre>
      </div>
    </details>
  );
}
