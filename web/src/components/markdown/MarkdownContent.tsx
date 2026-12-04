import { useMemo, useState } from "react";
import type { Root } from "hast";
import type { DocumentDisplay } from "../../api/generated/reports";
import { DiagramDisplayContext } from "./diagram-cache";
import { MarkdownDocument } from "./document/MarkdownDocument";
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
  // The key is found only for the windowed path, so a live text's deltas hash nothing.
  const windowed = !tree && !provisional && source !== undefined;
  const key = useMemo(() => (windowed ? textKey(source) : ""), [windowed, source]);
  if (tree)
    return (
      <DiagramDisplayContext value={provisional ? undefined : props.display?.drawings}>
        <MarkdownTree tree={tree} provisional={provisional ?? false} />
      </DiagramDisplayContext>
    );
  // Past the page's limits the card shows first, then the text in windows the service cut.
  return provisional || source === undefined ? (
    <MarkdownSource source={source ?? ""} />
  ) : (
    <MarkdownDocument
      source={{ kind: "text", key, text: source }}
      base={base}
      sourceClassName="prose-source"
    >
      <MarkdownSource source={source} />
    </MarkdownDocument>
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

// A key for a text in hand: its length and a hash of its UTF-16 units.
function textKey(text: string) {
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index++)
    hash = Math.imul(hash ^ text.charCodeAt(index), 0x01000193);
  return `text:${text.length}:${(hash >>> 0).toString(16)}`;
}
