import type { Element, Root, RootContent } from "hast";
import type {
  MarkdownContainer,
  MarkdownDefinitionUse,
  MarkdownFact,
  MarkdownFootnote,
  MarkdownWindow,
} from "../../../api/generated/markdown";
import { MAX_DEPTH, MAX_MARKDOWN_NODES, rich, safeTree } from "../parse-markdown";
import { keepTextBytes } from "../projection";
import { sizeColumns } from "../table-page";
import { agrees, cutKind, cutPasses } from "./check";
import type { NextLine, SyntaxRoot } from "./check";

/** One window of a long text, with its text in hand. Bytes count from the text's start. */
export type ReaderWindow = {
  readonly start: number;
  readonly end: number;
  readonly text: string;
  readonly context: string;
  readonly open: readonly MarkdownContainer[];
  /** The byte where each block of `open` starts. */
  readonly openStarts: readonly number[];
  readonly forced: boolean;
  readonly footnotes: readonly MarkdownFootnote[];
  readonly definitions: readonly MarkdownDefinitionUse[];
  readonly next?: NextLine | undefined;
};
/**
 * A run of windows drawn as one parse: its tree, or `undefined` when the page's parser cannot
 * draw it and its lines show as written; and whether the cut at its end reads as the service
 * read it.
 */
export type DrawnRun = {
  readonly windows: readonly ReaderWindow[];
  readonly tree: Root | undefined;
  readonly nodes: number;
  readonly passes: boolean;
  /** The text the run was parsed from, which its tree's positions count in, and where its
   * first window's text starts in it. */
  readonly composed?: { readonly text: string; readonly start: number };
};

type SyntaxNode = SyntaxRoot | SyntaxRoot["children"][number];
type Literal = Extract<SyntaxNode, { value: string }>;

// The blocks a window's open list names, by the page parser's node kinds.
const openKinds = new Set([
  "blockquote",
  "list",
  "listItem",
  "table",
  "footnoteDefinition",
  "code",
  "html",
  "paragraph",
]);
const LABEL = /\[([^\]\n]{1,999})\]/g;
// A line nested in more quotes than a drawn tree keeps. The page's parser takes time that grows
// with the square of the depth, so such a run shows as written without a parse.
const DEEP_QUOTE = new RegExp(`^(?: {0,3}>){${MAX_DEPTH + 1}}`, "m");
const encoder = new TextEncoder();

/**
 * A window as the page reads it. When the answer holds no text, its text is sliced from
 * `whole`, the text in hand, each time it is read, so no second copy is kept.
 */
export function readerWindow(answer: MarkdownWindow, whole?: string): ReaderWindow {
  const next = answer.nextLine;
  return {
    start: answer.byteStart,
    end: answer.byteEnd,
    get text() {
      return answer.text ?? whole?.slice(answer.utf16Start, answer.utf16End) ?? "";
    },
    context: answer.context,
    open: answer.open,
    openStarts: answer.openStarts,
    forced: answer.forced,
    footnotes: answer.footnotes,
    definitions: answer.definitions,
    next: next
      ? {
          context: next.context,
          get text() {
            return next.text ?? whole?.slice(answer.utf16End, next.utf16End) ?? "";
          },
        }
      : undefined,
  };
}

/** A label as CommonMark matches it: case folded, with its runs of whitespace as one space. */
export function definitionKey(label: string) {
  return label.trim().replace(/\s+/g, " ").toLowerCase();
}

/**
 * Draws `windows`, consecutive windows of one text, as one parse: the held definitions the run
 * uses and a stub for each footnote it calls go ahead, then its first window's context lines,
 * its text and its last window's next first line. What the context lines and that line draw
 * is dropped. A report's text draws with the processor that shows its raw HTML as written.
 * To `settle` a run whose first window's check failed, the run ends at the first cut between
 * its windows that agrees with this one parse, and draws only the windows before it; it does
 * not pass when no cut agrees. The late facts the service learned past the windows apply to
 * the blocks open at their edges.
 */
export function drawRun(
  windows: readonly ReaderWindow[],
  held: ReadonlyMap<string, string>,
  base: string | undefined,
  processor: typeof rich = rich,
  settle = false,
  facts: ReadonlyMap<number, MarkdownFact> = new Map(),
): DrawnRun {
  const first = windows[0];
  const last = windows.at(-1);
  if (!first || !last) return { windows, tree: undefined, nodes: 0, passes: true };
  const text = windows.map((window) => window.text).join("");
  const ahead = [
    ...new Set([...text.matchAll(LABEL)].map((found) => definitionKey(found[1] ?? ""))),
  ].flatMap((label) => held.get(label) ?? []);
  const numbers = new Map<string, number>();
  for (const window of windows)
    for (const footnote of window.footnotes)
      numbers.set(definitionKey(footnote.label), footnote.number);
  // A stub for each footnote the run calls, so the call reads as a call wherever its definition
  // is. The stubs go with the lines ahead, so the list holds only the run's own definitions.
  for (const label of numbers.keys()) ahead.push(`[^${label}]: x`);
  // An unindented line ends the last stub, so a window that starts with indented code does not
  // continue it. Like the stubs, it lies ahead of the window and is dropped.
  if (numbers.size) ahead.push("<!-- -->");
  const prefix = ahead.length ? `${ahead.join("\n\n")}\n\n` : "";
  const composed = prefix + first.context + text + (last.next?.text ?? "");
  const start = prefix.length + first.context.length;
  if (DEEP_QUOTE.test(composed)) return { windows, tree: undefined, nodes: 0, passes: true };
  try {
    const syntax = processor.parse(composed);
    let end = start + text.length;
    let passes: boolean;
    if (settle) {
      let at = start;
      const ending = windows.findIndex((window, index) => {
        if (!index) return false;
        at += windows[index - 1]!.text.length;
        return agrees(syntax, at, window.open, cutKind(window));
      });
      passes = ending > 0;
      if (passes) {
        windows = windows.slice(0, ending);
        end = at;
      }
    } else passes = cutPasses(syntax, end, last.next);
    const unreferenced = new Set(
      windows.flatMap((window) =>
        window.definitions.filter((use) => !use.referenced).map((use) => definitionKey(use.label)),
      ),
    );
    const sized = facts.size ? applyFacts(syntax, composed, { windows, start, end }, facts) : [];
    trim(syntax, composed, { start, end });
    showDefinitions(syntax, composed, { unreferenced, start });
    const tree = processor.runSync(syntax, composed);
    dropTableHeads(tree, start);
    sizeTables(tree, sized);
    numberFootnotes(tree, numbers);
    keepTextBytes(tree, composed, { start, end, startByte: first.start });
    markBytes(tree, composed, start, first.start);
    const nodes = safeTree(tree, base);
    return {
      windows,
      tree: nodes > MAX_MARKDOWN_NODES ? undefined : tree,
      nodes,
      passes,
      composed: { text: composed, start },
    };
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
    return { windows, tree: undefined, nodes: 0, passes: true };
  }
}

// Applies the late facts to the blocks open at each window's start and at the run's end: a
// list turns loose, a paragraph turns into a heading. Gives each table's offset with its
// widths, which apply once the tree is drawn.
function applyFacts(
  tree: SyntaxRoot,
  source: string,
  run: { readonly windows: readonly ReaderWindow[]; readonly start: number; readonly end: number },
  facts: ReadonlyMap<number, MarkdownFact>,
) {
  const first = run.windows[0];
  const sized: { offset: number; widths: readonly number[] }[] = [];
  if (!first) return sized;
  const byteAt = (offset: number) =>
    first.start + encoder.encode(source.slice(run.start, offset)).length;
  const edges = [run.end - 1];
  let at = run.start;
  for (const window of run.windows) {
    edges.push(at);
    at += window.text.length;
  }
  const seen = new Set<SyntaxNode>();
  for (const edge of edges) {
    let depth = 0;
    const found = (node: SyntaxNode): boolean => {
      if (!("children" in node)) return false;
      const children = node.children as SyntaxNode[];
      const index = children.findIndex(
        (child) =>
          (child.position?.start.offset ?? Infinity) <= edge &&
          edge < (child.position?.end.offset ?? 0),
      );
      const child = children[index];
      if (!child || !openKinds.has(child.type)) return false;
      const offset = child.position?.start.offset ?? 0;
      const byte = offset < run.start ? first.openStarts[depth] : byteAt(offset);
      depth++;
      const fact = byte === undefined ? undefined : facts.get(byte);
      if (fact && !seen.has(child)) {
        seen.add(child);
        if (child.type === "list" && fact.loose) child.spread = true;
        if (child.type === "table" && fact.widths.length)
          sized.push({ offset, widths: fact.widths });
        if (child.type === "paragraph" && fact.headingLevel)
          children[index] = {
            type: "heading",
            depth: Math.min(6, Math.max(1, fact.headingLevel)) as 1 | 2 | 3 | 4 | 5 | 6,
            children: child.children,
            ...(child.position ? { position: child.position } : {}),
          };
      }
      return found(child);
    };
    found(tree);
  }
  return sized;
}

// Gives each drawn table that `sized` names a table page's fixed columns.
function sizeTables(tree: Root, sized: readonly { offset: number; widths: readonly number[] }[]) {
  if (!sized.length) return;
  const pending: (Root | RootContent)[] = [tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (node.type === "element" && node.tagName === "table") {
      const widths = sized.find((table) => table.offset === node.position?.start.offset)?.widths;
      if (widths) sizeColumns(node, widths);
    }
    if ("children" in node) pending.push(...node.children);
  }
}

// Drops what lies before `start` or from `end` on, keeping a node that runs across either edge
// with only its part inside. A literal's value is cut by its source when it is that source,
// else by the placeholder line or character the context ends with and the line that follows.
// An ordered list keeps numbering from its first item drawn.
function trim(
  node: SyntaxNode,
  source: string,
  edges: { readonly start: number; readonly end: number },
) {
  if (!("children" in node)) return;
  const kept: SyntaxNode[] = [];
  let dropped = 0;
  for (const child of node.children as SyntaxNode[]) {
    const from = child.position?.start.offset ?? edges.start;
    const to = child.position?.end.offset ?? edges.start;
    if (from >= edges.end) continue;
    // The held definitions ahead stay, drawing nothing, so the window's references resolve.
    if (
      to <= edges.start &&
      child.type !== "definition" &&
      !(child.type === "tableRow" && node.type === "table")
    ) {
      dropped++;
      continue;
    }
    if ("value" in child && typeof child.value === "string") {
      cutLiteral(child, source, from, to, edges);
      if (child.value || child.type === "code") kept.push(child);
      continue;
    }
    trim(child, source, edges);
    kept.push(child);
  }
  (node as { children: SyntaxNode[] }).children = kept;
  if (node.type === "list" && node.ordered && dropped) node.start = (node.start ?? 1) + dropped;
}

function cutLiteral(
  node: Literal,
  source: string,
  from: number,
  to: number,
  edges: { readonly start: number; readonly end: number },
) {
  const exact = source.slice(from, to) === node.value;
  if (to > edges.end) {
    if (exact) node.value = node.value.slice(0, edges.end - from);
    else if (source[edges.end - 1] === "\n") {
      const line = source.slice(edges.end, to).replace(/\n$/, "");
      if (node.type !== "code" || !/^ {0,3}(`{3,}|~{3,})\s*$/.test(line))
        node.value = node.value.slice(0, Math.max(0, node.value.lastIndexOf("\n")));
    } else node.value = node.value.slice(0, Math.max(0, node.value.length - (to - edges.end)));
  }
  // An HTML block keeps the bare opener its context lines replay, so a comment or a `<pre>`
  // reads in this window as in the whole text and the opener draws no text. Otherwise the
  // value loses what the context lines gave it, by its length, never by its text.
  if (from < edges.start && node.type !== "html")
    node.value = node.value.slice(
      exact ? edges.start - from : contextValue(node, source.slice(from, edges.start)).length,
    );
}

// What the context lines `before` a window add to a literal's value: nothing past a fence's
// opening line, an indented code line without its indentation, else the placeholder as
// written.
function contextValue(node: Literal, before: string) {
  if (node.type !== "code") return before;
  if (/^ {0,3}(`{3,}|~{3,})/.test(before)) return "";
  return before.replace(/^ {1,4}/gm, "");
}

// A definition whose label nothing references draws as written, so its address can be read.
function showDefinitions(
  tree: SyntaxRoot,
  source: string,
  { unreferenced, start }: { readonly unreferenced: ReadonlySet<string>; readonly start: number },
) {
  const pending: SyntaxNode[] = [tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (!("children" in node)) continue;
    const children = node.children as SyntaxNode[];
    children.forEach((child, index) => {
      if (
        child.type !== "definition" ||
        (child.position?.start.offset ?? 0) < start ||
        !unreferenced.has(definitionKey(child.label ?? child.identifier))
      )
        return pending.push(child);
      const position = child.position;
      const value = source.slice(position?.start.offset ?? 0, position?.end.offset ?? 0);
      children[index] = {
        type: "paragraph",
        children: [{ type: "text", value }],
        ...(position ? { position } : {}),
      };
    });
  }
}

// A table that opened in the context lines starts with their placeholder header.
function dropTableHeads(tree: Root, start: number) {
  const pending: (Root | RootContent)[] = [tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (!("children" in node)) continue;
    if (
      node.type === "element" &&
      node.tagName === "table" &&
      (node.position?.start.offset ?? start) < start
    )
      node.children = node.children.filter(
        (child) => child.type !== "element" || child.tagName !== "thead",
      );
    pending.push(...node.children);
  }
}

// Each footnote call shows the number the text gives it. The stubs went with the lines ahead,
// so the window's list holds only the footnotes it defines, numbered on from the text's count.
function numberFootnotes(tree: Root, numbers: ReadonlyMap<string, number>) {
  const pending: (Root | RootContent)[] = [tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (node.type === "element" && node.properties.dataFootnoteRef !== undefined) {
      const label = footnoteLabel(node.properties.href, "#user-content-fn-");
      const number = label === undefined ? undefined : numbers.get(label);
      if (number !== undefined) node.children = [{ type: "text", value: String(number) }];
    }
    if ("children" in node) pending.push(...node.children);
  }
  tree.children = tree.children.filter((child) => {
    if (child.type !== "element" || child.properties.dataFootnotes === undefined) return true;
    const list = child.children.find(
      (item): item is Element => item.type === "element" && item.tagName === "ol",
    );
    if (!list) return false;
    const first = list.children.find((item): item is Element => item.type === "element");
    const number =
      first && numbers.get(footnoteLabel(first.properties.id, "user-content-fn-") ?? "");
    if (number !== undefined && number > 1) list.properties.start = number;
    return first !== undefined;
  });
}

function footnoteLabel(value: unknown, prefix: string) {
  if (typeof value !== "string" || !value.startsWith(prefix)) return;
  return definitionKey(decodeURIComponent(value.slice(prefix.length)));
}

// Each top-level element carries the byte of the text it starts at, which the switch reads.
function markBytes(tree: Root, source: string, start: number, startByte: number) {
  let at = start;
  let byte = startByte;
  for (const child of tree.children) {
    if (child.type !== "element") continue;
    const offset = Math.max(start, child.position?.start.offset ?? start);
    if (offset < at) continue;
    byte += encoder.encode(source.slice(at, offset)).length;
    at = offset;
    child.properties.dataByte = byte;
  }
}
