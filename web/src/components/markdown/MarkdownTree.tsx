import { createContext, useContext, useMemo } from "react";
import type { CSSProperties, ReactNode } from "react";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";
import { toJsxRuntime } from "hast-util-to-jsx-runtime";
import type { Components } from "hast-util-to-jsx-runtime";
import type { Element, Root, RootContent } from "hast";
import { DiagramCacheContext } from "./diagram-cache";
import { diagramSource } from "./mermaid";
import MermaidDiagram from "./MermaidDiagram";
import "./markdown.css";

const ProvisionalMarkdown = createContext(false);

export function MarkdownTree({
  tree,
  provisional = false,
  components,
  blocks = false,
}: {
  readonly tree: Root;
  readonly provisional?: boolean;
  // Elements the caller draws itself, such as the report's table bodies.
  readonly components?: Partial<Components>;
  // Draws each top-level node apart, so a reader of windows that keeps a node's object
  // redraws only the nodes it changed.
  readonly blocks?: boolean;
}) {
  return (
    <div className="prose">
      <ProvisionalMarkdown value={provisional}>
        {blocks
          ? tree.children.map((node, index) => (
              <MarkdownBlock key={blockKey(node, index)} node={node} components={components} />
            ))
          : drawTree(tree, components)}
      </ProvisionalMarkdown>
    </div>
  );
}

// A top-level node drawn again only when its object changes.
function MarkdownBlock({
  node,
  components,
}: {
  readonly node: RootContent;
  readonly components: Partial<Components> | undefined;
}) {
  return useMemo(
    () => drawTree({ type: "root", children: [node] }, components),
    [node, components],
  );
}

function MarkdownTable({
  children,
  className,
  style,
}: {
  readonly children?: ReactNode;
  readonly className?: string;
  readonly style?: CSSProperties;
}) {
  return (
    <div className="table-scroll" tabIndex={0}>
      <table className={className} style={style}>
        {children}
      </table>
    </div>
  );
}

function CodeBlock({
  node,
  children,
}: {
  readonly node?: Element | undefined;
  readonly children?: ReactNode;
}) {
  const provisional = useContext(ProvisionalMarkdown);
  const scope = useContext(DiagramCacheContext)?.scope ?? "";
  const source = diagramSource(node);
  if (source !== undefined) {
    return (
      <MermaidDiagram
        key={JSON.stringify([scope, node?.position?.start.offset])}
        source={source}
        provisional={provisional}
      />
    );
  }
  return <pre>{children}</pre>;
}

function drawTree(tree: Root, components: Partial<Components> | undefined) {
  return (
    <>
      {toJsxRuntime(tree, {
        Fragment,
        jsx,
        jsxs,
        passNode: true,
        components: {
          pre: CodeBlock,
          table: MarkdownTable,
          ...components,
        },
      })}
    </>
  );
}

// A drawn block keeps its key while blocks above it come and go: its source byte when it has
// one, else its place.
function blockKey(node: RootContent, index: number) {
  const byte = node.type === "element" ? node.properties.dataByte : undefined;
  return byte === undefined ? `n${index}` : `b${String(byte)}`;
}
