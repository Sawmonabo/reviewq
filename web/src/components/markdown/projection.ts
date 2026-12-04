import type { Element, Root, RootContent, Text } from "hast";

/**
 * One piece of a drawn tree's displayed text: where it shows, in UTF-16 units, and the source
 * byte it is written at. An exact piece is its source text; another, such as an entity or a
 * footnote number, stands for the source at its byte.
 */
type ProjectionRun = {
  readonly displayed: number;
  readonly byte: number;
  readonly length: number;
  readonly exact: boolean;
};
/** The text a drawn tree shows, by the rule the service's find matches, with its pieces. */
export type Projection = { readonly text: string; readonly runs: readonly ProjectionRun[] };
type Part = { readonly value: string; readonly byte?: number | undefined; readonly exact: boolean };

// Containers whose shown children are joined by a line break; a row's cells take a tab.
const lineContainers = new Set([
  "root",
  "blockquote",
  "ul",
  "ol",
  "li",
  "table",
  "thead",
  "tbody",
  "tfoot",
  "details",
  "div",
]);
const blockTags = new Set([
  ...lineContainers,
  "p",
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "pre",
  "tr",
  "hr",
  "summary",
  "section",
]);
const encoder = new TextEncoder();
// The source byte of each drawn text node that is written in the window, and whether its value
// is that source text.
const textBytes = new WeakMap<Text, { readonly byte: number; readonly exact: boolean }>();

/**
 * Keeps the source byte of each text node of `tree`, a window drawn from `source` whose window
 * text runs from `start` to `end` and begins at byte `startByte` of the whole text.
 */
export function keepTextBytes(
  tree: Root,
  source: string,
  {
    start,
    end,
    startByte,
  }: { readonly start: number; readonly end: number; readonly startByte: number },
) {
  let at = start;
  let byte = startByte;
  const pending: (Root | RootContent)[] = [tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if ("children" in node) {
      for (let index = node.children.length - 1; index >= 0; index--)
        pending.push(node.children[index]!);
      continue;
    }
    if (node.type !== "text") continue;
    const from = node.position?.start.offset;
    const to = node.position?.end.offset;
    if (from === undefined || to === undefined || from < start || from >= end) continue;
    if (from < at) {
      at = start;
      byte = startByte;
    }
    byte += encoder.encode(source.slice(at, from)).length;
    at = from;
    textBytes.set(node, { byte, exact: source.slice(from, to) === node.value });
  }
}

/**
 * The text `tree` shows, as the service's find reads a window: the shown children of the root,
 * a list, an item, a quote and a table joined by a line break, a row's shown cells by a tab; a
 * code block without its last line ending, a diagram and the footnote list nothing.
 */
export function projectionOf(tree: Root): Projection {
  let text = "";
  const runs: ProjectionRun[] = [];
  for (const part of parts(tree)) {
    if (part.byte !== undefined && part.value)
      runs.push({
        displayed: text.length,
        byte: part.byte,
        length: part.value.length,
        exact: part.exact,
      });
    text += part.value;
  }
  return { text, runs };
}

function parts(node: Root | RootContent): Part[] {
  if (node.type === "text") {
    const source = textBytes.get(node);
    return [{ value: node.value, byte: source?.byte, exact: source?.exact ?? false }];
  }
  if (node.type !== "root" && node.type !== "element") return [];
  if (node.type === "element" && hidden(node)) return [];
  if (node.type === "element" && node.tagName === "br") return [{ value: "\n", exact: false }];
  const name = node.type === "root" ? "root" : node.tagName;
  if (name === "tr") return joined(cells(node as Element), "\t");
  if (lineContainers.has(name)) return joined(groups(node), "\n");
  const inner = node.children.flatMap(parts);
  if (name === "pre") return withoutLineEnding(inner);
  return inner;
}

function hidden(node: Element) {
  const className = node.properties.className;
  const classes = Array.isArray(className) ? className : [];
  return (
    node.properties.hidden !== undefined ||
    node.properties.dataFootnotes !== undefined ||
    (node.tagName === "pre" &&
      node.children.some(
        (child) =>
          child.type === "element" &&
          Array.isArray(child.properties.className) &&
          child.properties.className.includes("language-mermaid"),
      )) ||
    classes.includes("sr-only")
  );
}

// A container's children as shown pieces: each block apart, and each run of text and inline
// elements between blocks as one. The line breaks the drawing adds between blocks go.
function groups(node: Root | Element): Part[][] {
  const result: Part[][] = [];
  let inline: Part[] = [];
  for (const child of node.children) {
    if (child.type === "text" && !child.position && !child.value.trim()) continue;
    if (child.type === "element" && blockTags.has(child.tagName)) {
      result.push(inline, parts(child));
      inline = [];
    } else inline.push(...parts(child));
  }
  result.push(inline);
  return result;
}

function cells(row: Element): Part[][] {
  return row.children
    .filter(
      (child) => child.type === "element" && (child.tagName === "td" || child.tagName === "th"),
    )
    .map(parts);
}

function joined(pieces: readonly Part[][], separator: string): Part[] {
  const shown = pieces.filter((piece) => piece.some((part) => part.value));
  return shown.flatMap((piece, index) =>
    index ? [{ value: separator, exact: false }, ...piece] : piece,
  );
}

function withoutLineEnding(inner: Part[]): Part[] {
  const last = inner.at(-1);
  if (!last?.value.endsWith("\n")) return inner;
  return [...inner.slice(0, -1), { ...last, value: last.value.slice(0, -1) }];
}
