import { useMemo, useState } from "react";
import type { Root } from "hast";
import type { DocumentDisplay } from "../../api/generated/reports";
import { DiagramDisplayContext } from "./diagram-cache";
import { prepareLiveMarkdown, type LiveMarkdown } from "./live/blocks";
import { MarkdownTree } from "./MarkdownTree";
import { parseMarkdown } from "./parse-markdown";

type MarkdownContentProps = { readonly display?: DocumentDisplay | null | undefined } & (
  | { readonly tree: Root }
  | {
      readonly source: string;
      readonly base?: string | undefined;
      readonly provisional?: boolean;
      readonly formattingLimit?: boolean;
    }
);

export function MarkdownContent(props: MarkdownContentProps) {
  const { source, base, provisional, formattingLimit } = "source" in props ? props : {};
  const prepared = "tree" in props ? props.tree : undefined;
  const canonical = useMemo(
    () =>
      source !== undefined && !provisional && !formattingLimit
        ? parseMarkdown(source, base)
        : prepared,
    [source, base, provisional, formattingLimit, prepared],
  );
  const [live, setLive] = useState<LiveMarkdown>();
  let tree = canonical;
  if (provisional && !formattingLimit && source !== undefined) {
    const current =
      live?.source === source && live.base === base
        ? live
        : prepareLiveMarkdown(source, base, live);
    if (current !== live) setLive(current);
    tree = current.tree;
  } else if (live) {
    setLive(undefined);
  }
  return tree ? (
    <DiagramDisplayContext value={provisional ? undefined : props.display?.drawings}>
      <MarkdownTree tree={tree} provisional={provisional ?? false} />
    </DiagramDisplayContext>
  ) : (
    <MarkdownSource source={source ?? ""} />
  );
}

function MarkdownSource({ source }: { readonly source: string }) {
  return (
    <details className="surface-card">
      <summary>Markdown source · formatting limit</summary>
      <pre className="prose-source">{source.slice(0, 65_536)}</pre>
      {source.length > 65_536 && <p className="meta">Source preview ends here.</p>}
    </details>
  );
}
