import { createContext, useContext } from "react";
import type { CSSProperties, ReactNode } from "react";
import { Fragment, jsx, jsxs } from "react/jsx-runtime";
import { toJsxRuntime } from "hast-util-to-jsx-runtime";
import type { Components } from "hast-util-to-jsx-runtime";
import type { Element, Root } from "hast";
import { DiagramCacheContext } from "./diagram-cache";
import { diagramSource } from "./mermaid";
import MermaidDiagram from "./MermaidDiagram";
import "./markdown.css";

const ProvisionalMarkdown = createContext(false);

export function MarkdownTree({
  tree,
  provisional = false,
  components,
}: {
  readonly tree: Root;
  readonly provisional?: boolean;
  // Elements the caller draws itself, such as the report's table bodies.
  readonly components?: Partial<Components>;
}) {
  return (
    <div className="prose">
      <ProvisionalMarkdown value={provisional}>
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
      </ProvisionalMarkdown>
    </div>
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
