import { rich } from "../parse-markdown";

export type SyntaxRoot = ReturnType<typeof rich.parse>;
type SyntaxNode = SyntaxRoot | SyntaxRoot["children"][number];
/** The next window's first line with that window's context lines. */
export type NextLine = { readonly context: string; readonly text: string };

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

/**
 * Whether the cut at offset `cut` of `tree`, the page parser's reading of a window, its context
 * lines and the next window's first line, reads as the service read it. The kind of cut comes
 * from the next window's context lines: none for a cut between top-level blocks, a leaf open
 * at the next line's first byte for a cut inside a leaf, and otherwise a cut between the
 * children of the containers open there.
 */
export function cutPasses(tree: SyntaxRoot, cut: number, next: NextLine | undefined): boolean {
  if (!next?.text) return true;
  if (!next.context) return !tree.children.some((node) => straddles(node, cut));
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
    !parent.children.some((node) => straddles(node, cut))
  );
}

// The block nodes that hold `at`, from the root down. With `before`, only those that start
// before it, so a node starting at the cut is not counted as open there.
function path(tree: SyntaxRoot, at: number, before: boolean): SyntaxNode[] {
  const found: SyntaxNode[] = [tree];
  for (let node: SyntaxNode | undefined = tree; node && "children" in node;) {
    node = (node.children as SyntaxNode[]).find((child) => {
      const start = child.position?.start.offset ?? 0;
      const end = child.position?.end.offset ?? 0;
      return blocks.has(child.type) && (before ? start < at : start <= at) && at < end;
    });
    if (node) found.push(node);
  }
  return found;
}

function straddles(node: SyntaxNode, at: number) {
  return (node.position?.start.offset ?? at) < at && (node.position?.end.offset ?? at) > at;
}

function sameKinds(left: readonly SyntaxNode[], right: readonly SyntaxNode[]) {
  return (
    left.length === right.length && left.every((node, index) => node.type === right[index]?.type)
  );
}
