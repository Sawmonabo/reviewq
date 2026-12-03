import type { Element, ElementContent, Root, RootContent } from "hast";
import type { MarkdownContainer } from "../../../api/generated/markdown";
import { NEWLINE } from "../live/positions";

/** A drawn run of windows, with what its first window continues from the one before. */
export type RunPart = {
  readonly start: number;
  readonly tree: Root;
  readonly open: readonly MarkdownContainer[];
  // Whether the run starts inside a line, so a continued paragraph takes no line break.
  readonly inline: boolean;
};

// The elements that each container kind draws as.
const tags: Record<MarkdownContainer, readonly string[]> = {
  quote: ["blockquote"],
  list: ["ul", "ol"],
  item: ["li"],
  code: ["pre"],
  html: [],
  table: ["table"],
  paragraph: ["p"],
  footnote: [],
};

/**
 * One tree of consecutive drawn runs. Where a run continues a container of the run before, its
 * part merges into that run's element when that element is a direct child of the run's root
 * of the kind named, so a merge never enters an element that raw HTML closed. The first node
 * each run adds carries its start byte, so the reader can measure each run's height.
 */
export function joinRuns(parts: readonly RunPart[]): Root {
  const children: RootContent[] = [];
  for (const part of parts) {
    const incoming = [...part.tree.children];
    const merged = part.open.length > 0 && merge(children, incoming, part, 0);
    const first = incoming.findIndex((node) => node.type === "element");
    if (!merged && first >= 0) incoming[first] = marked(incoming[first] as Element, part.start);
    if (children.length && incoming.length) children.push(NEWLINE);
    children.push(...incoming);
  }
  return { type: "root", children };
}

// Merges the first element of `incoming` into the last element of `target` along the open
// containers from `depth` on. Both arrays are copies; the elements on the path are copied too,
// so a drawn run's own tree is never changed.
function merge(
  target: RootContent[] | ElementContent[],
  incoming: RootContent[] | ElementContent[],
  part: RunPart,
  depth: number,
): boolean {
  const kind = part.open[depth];
  const before = lastElement(target);
  const after = firstElement(incoming);
  if (!kind || !before || !after) return false;
  const left = before.node;
  const right = after.node;
  const sameTag = tags[kind].length ? tags[kind].includes(left.tagName) : kind === "html";
  if (!sameTag || left.tagName !== right.tagName) return false;
  const joined: Element = { ...left, children: [...left.children] };
  target[before.index] = joined;
  const rest: ElementContent[] = [...right.children];
  if (kind === "table" || kind === "code") {
    // Rows go into the last row group, and lines into the code element.
    const inner = (node: Element) =>
      [...node.children].reverse().find((child): child is Element => child.type === "element");
    const into = inner(joined);
    const from = inner(right);
    if (!into || !from) return false;
    const copy: Element = { ...into, children: [...into.children] };
    joined.children[joined.children.lastIndexOf(into)] = copy;
    copy.children.push(...markFirst(from.children, part.start));
  } else if (depth + 1 < part.open.length && merge(joined.children, rest, part, depth + 1)) {
    joined.children.push(...rest);
  } else {
    if (kind === "paragraph" && !part.inline) joined.children.push({ type: "text", value: "\n" });
    joined.children.push(...markFirst(rest, part.start));
  }
  incoming.splice(after.index, 1);
  return true;
}

function markFirst(nodes: readonly ElementContent[], start: number): ElementContent[] {
  const copy = [...nodes];
  const first = copy[0];
  if (!first) return copy;
  copy[0] =
    first.type === "element"
      ? marked(first, start)
      : { type: "element", tagName: "span", properties: { dataWindow: start }, children: [first] };
  return copy;
}

function marked(node: Element, start: number): Element {
  return { ...node, properties: { ...node.properties, dataWindow: start } };
}

function lastElement(nodes: readonly (RootContent | ElementContent)[]) {
  for (let index = nodes.length - 1; index >= 0; index--) {
    const node = nodes[index];
    if (node?.type === "element") return { node, index };
    if (node?.type !== "text" || node.value.trim()) return;
  }
}

function firstElement(nodes: readonly (RootContent | ElementContent)[]) {
  for (const [index, node] of nodes.entries()) {
    if (node.type === "element") return { node, index };
    if (node.type !== "text" || node.value.trim()) return;
  }
}
