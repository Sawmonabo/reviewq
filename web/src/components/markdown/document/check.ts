import type { MarkdownContainer } from "../../../api/generated/markdown";
import { rich } from "../parse-markdown";

export type SyntaxRoot = ReturnType<typeof rich.parse>;
type SyntaxNode = SyntaxRoot | SyntaxRoot["children"][number];
/** The next window's first line with that window's context lines. */
export type NextLine = { readonly context: string; readonly text: string };
/** The kind of a cut: between top-level blocks, between children, between lines or inside a
 * line of a leaf. */
export type CutKind = "top" | "children" | "lines" | "inline";

// The blocks a cut can fall between or inside.
const blocks = new Set([
  "root",
  "blockquote",
  "list",
  "listItem",
  "footnoteDefinition",
  "table",
  "tableRow",
  "paragraph",
  "heading",
  "code",
  "html",
  "thematicBreak",
  "definition",
]);
const leaves = new Set(["paragraph", "code", "html"]);
// The blocks and leaves a cut's open list names, by the page parser's node kinds.
const containers = new Set([
  "blockquote",
  "list",
  "listItem",
  "footnoteDefinition",
  "table",
  "tableRow",
]);
const ends = new Set(["paragraph", "code", "html", "heading", "thematicBreak", "definition"]);
const kinds: Record<MarkdownContainer, string> = {
  quote: "blockquote",
  list: "list",
  item: "listItem",
  table: "table",
  footnote: "footnoteDefinition",
  code: "code",
  html: "html",
  paragraph: "paragraph",
};
const spans = new Set([
  "emphasis",
  "strong",
  "delete",
  "link",
  "linkReference",
  "inlineCode",
  "image",
  "imageReference",
]);
const VOID = new Set(["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta"]);
// A span longer than a window may be cut; the service's window is 60 KiB.
const WINDOW_UNITS = 60 * 1024;
const insides = new WeakMap<object, readonly (readonly [number, number])[]>();

/**
 * Whether the cut at offset `cut` of `tree`, the page parser's reading of a window, its context
 * lines and the next window's first line, reads as the service read it. The kind of cut comes
 * from the next window's context lines: none for a cut between top-level blocks, a leaf open
 * at the next line's first byte for a cut inside a leaf, and otherwise a cut between the
 * children of the containers open there.
 */
export function cutPasses(tree: SyntaxRoot, cut: number, next: NextLine | undefined): boolean {
  if (!next?.text) return true;
  if (!next.context) return !across(tree.children, cut);
  const start = next.context.length;
  const following = path(rich.parse(next.context + next.text), start, false);
  const held = following.at(-1);
  if (!held || held.type === "root") return false;
  const opened = (held.position?.start.offset ?? start) < start;
  if (leaves.has(held.type) && opened) {
    // A cut inside a leaf: the window's leaf of that kind runs on past the cut.
    const before = path(tree, cut - 1, false);
    const leaf = before.at(-1);
    return (
      !!leaf &&
      leaf.type === held.type &&
      (leaf.position?.end.offset ?? 0) > cut &&
      sameKinds(before.slice(0, -1), following.slice(0, -1))
    );
  }
  if (opened) return false;
  // A cut between children: the same containers are open at the cut, and none of their
  // children runs across it.
  const containers = path(tree, cut, true);
  const parent = containers.at(-1);
  return (
    !!parent &&
    sameKinds(containers, following.slice(0, -1)) &&
    "children" in parent &&
    !across(parent.children as SyntaxNode[], cut)
  );
}

// The block nodes that hold `at`, from the root down. With `before`, only those that start
// before it, so a node starting at the cut is not counted as open there.
function path(tree: SyntaxRoot, at: number, before: boolean): SyntaxNode[] {
  const found: SyntaxNode[] = [tree];
  for (let node: SyntaxNode | undefined = tree; node && "children" in node;) {
    node = (node.children as SyntaxNode[]).find((child, index, children) => {
      const start = child.position?.start.offset ?? 0;
      return (
        blocks.has(child.type) && (before ? start < at : start <= at) && at < endOf(children, index)
      );
    });
    if (node) found.push(node);
  }
  return found;
}

// Whether one of `children` starts before `at` and ends after it.
function across(children: readonly SyntaxNode[], at: number) {
  return children.some(
    (node, index) => (node.position?.start.offset ?? at) < at && endOf(children, index) > at,
  );
}

function sameKinds(left: readonly SyntaxNode[], right: readonly SyntaxNode[]) {
  return (
    left.length === right.length && left.every((node, index) => node.type === right[index]?.type)
  );
}

/** The kind of the cut at a window's start, from what its context lines replay. */
export function cutKind(window: {
  readonly open: readonly MarkdownContainer[];
  readonly context: string;
}): CutKind {
  const last = window.open.at(-1);
  if (!last) return "top";
  if (last === "paragraph" || last === "code" || last === "html")
    return window.context.endsWith("\n") ? "lines" : "inline";
  return "children";
}

/**
 * Whether a cut at offset `cut` of `tree` with the blocks `open` open at it falls where the
 * service's rule says: between top-level blocks, between the children of the same open
 * containers, or inside a leaf of the same kind under them, and inside a paragraph never
 * inside an inline span shorter than a window.
 */
export function agrees(
  tree: SyntaxRoot,
  cut: number,
  open: readonly MarkdownContainer[],
  kind: CutKind,
): boolean {
  if (!open.length) return !childAt(tree, cut);
  const found: SyntaxNode[] = [];
  for (let node: SyntaxNode | undefined = tree; node && "children" in node;) {
    const child = childAt(node, cut);
    node = child && (containers.has(child.type) || ends.has(child.type)) ? child : undefined;
    if (node) found.push(node);
  }
  const expected = open.map((container) => kinds[container]);
  if (found.map((node) => node.type).join() !== expected.join()) return false;
  const last = found.at(-1);
  if (!last) return false;
  if (!ends.has(last.type)) return kind !== "inline" && !childAt(last, cut);
  return kind !== "children" && !spanAcross(last, cut);
}

// The child of `node` that starts before `at` and ends after it.
function childAt(node: SyntaxNode, at: number): SyntaxNode | undefined {
  if (!("children" in node)) return;
  const children = node.children as SyntaxNode[];
  let [low, high] = [0, children.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    if (endOf(children, middle) <= at) low = middle + 1;
    else high = middle;
  }
  const child = children[low];
  return child && (child.position?.start.offset ?? Infinity) < at ? child : undefined;
}

// Where the child at `index` ends: the page's parser gives an item that ends in an unclosed
// fence or HTML block the end of the next item's first line, so a child ends at the latest where
// its next sibling starts.
function endOf(children: readonly SyntaxNode[], index: number) {
  const end = children[index]?.position?.end.offset ?? 0;
  const next = children[index + 1]?.position?.start.offset;
  return next !== undefined && next < end ? next : end;
}

// Whether an inline span shorter than a window runs across `at` inside `leaf`.
function spanAcross(leaf: SyntaxNode, at: number): boolean {
  const inside = insideOf(leaf);
  let [low, high] = [0, inside.length];
  while (low < high) {
    const middle = (low + high) >> 1;
    if (inside[middle]![1] <= at) low = middle + 1;
    else high = middle;
  }
  const span = inside[low];
  return !!span && span[0] <= at;
}

// The offsets strictly inside each inline span of `leaf` no longer than a window, in order and
// merged: span nodes, and inline HTML from an opening tag to its closing tag. Found once per
// leaf.
function insideOf(leaf: SyntaxNode): readonly (readonly [number, number])[] {
  const known = insides.get(leaf);
  if (known) return known;
  const found: [number, number][] = [];
  const walk = (node: SyntaxNode) => {
    if (!("children" in node)) return;
    const open: { name: string; from: number }[] = [];
    for (const child of node.children as SyntaxNode[]) {
      const from = child.position?.start.offset ?? 0;
      const to = child.position?.end.offset ?? 0;
      if (child.type === "html") {
        const tag = /^<(\/?)([A-Za-z][A-Za-z0-9-]*)/.exec(child.value);
        const name = tag?.[2]?.toLowerCase();
        if (!tag || !name) continue;
        if (tag[1]) {
          const index = open.map((entry) => entry.name).lastIndexOf(name);
          if (index >= 0) found.push([open[index]!.from + 1, to]);
          if (index >= 0) open.length = index;
        } else if (!child.value.trimEnd().endsWith("/>") && !VOID.has(name))
          open.push({ name, from });
        continue;
      }
      if (spans.has(child.type)) found.push([from + 1, to]);
      walk(child);
    }
  };
  walk(leaf);
  const merged: [number, number][] = [];
  for (const [from, to] of found
    .filter(([from, to]) => to - from < WINDOW_UNITS)
    .sort((left, right) => left[0] - right[0])) {
    const last = merged.at(-1);
    if (last && from <= last[1]) last[1] = Math.max(last[1], to);
    else merged.push([from, to]);
  }
  insides.set(leaf, merged);
  return merged;
}
