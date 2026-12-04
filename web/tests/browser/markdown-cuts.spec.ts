import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import type { Element as HastElement, Root as HastRoot } from "hast";
import type {
  MarkdownContainer,
  MarkdownDefinition,
  MarkdownWindow,
} from "../../src/api/generated/markdown";
import { joinRuns } from "../../src/components/markdown/document/merge";
import type { RunPart } from "../../src/components/markdown/document/merge";
import {
  definitionKey,
  drawRun,
  readerWindow,
} from "../../src/components/markdown/document/window-tree";
import { rich, safeTree } from "../../src/components/markdown/parse-markdown";
import { projectionOf } from "../../src/components/markdown/projection";
import { markdownText } from "../../src/components/markdown/reading-range";

type Case = { readonly name: string; readonly text: string };
type Shown = {
  readonly events: { readonly text: string; readonly reading: string } | null;
  readonly markdownRs: string | null;
};
type Cuts = {
  readonly windows: readonly MarkdownWindow[];
  readonly definitions: readonly MarkdownDefinition[];
  readonly shown: readonly Shown[];
};
type Tree = ReturnType<typeof rich.parse>;
type Node = Tree | Tree["children"][number];

// `make markdown-cuts` writes the cases and the service's cuts of them here.
const directory = process.env.MARKDOWN_CUTS;
const MAX_MERGE_BYTES = 2 * 1024 * 1024;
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
const blocks = new Set([
  "blockquote",
  "list",
  "listItem",
  "footnoteDefinition",
  "table",
  "tableRow",
]);
const leaves = new Set(["paragraph", "code", "html", "heading", "thematicBreak", "definition"]);

test.skip(!directory, "The cuts come from make markdown-cuts.");
test.setTimeout(30 * 60_000);

test("every cut reads as the page's parser reads it, or the reader's check catches it", () => {
  const cases = jsonLines<Case>(`${directory}/cases.jsonl`);
  const answers = jsonLines<Cuts>(`${directory}/cuts.jsonl`);
  let cuts = 0;
  const disagreeing: string[] = [];
  const passing: string[] = [];
  const drawnDiffers: string[] = [];
  const defects: string[] = [];
  const projected = { compared: 0, events: 0, markdownRs: 0, examples: [] as unknown[] };
  cases.forEach(({ name, text }, index) => {
    const answer = answers[index];
    if (!answer) throw new Error(`No cuts for ${name}.`);
    const whole = rich.parse(text);
    const windows = answer.windows.map((window) => readerWindow(window, text));
    const held = new Map(
      answer.definitions.map((definition) => [
        definitionKey(definition.label),
        definition.markdown,
      ]),
    );
    // Gate 1: each cut against the whole text's parse.
    const differs = new Set<number>();
    answer.windows.forEach((window, at) => {
      if (at === 0) return;
      cuts++;
      if (agrees(whole, window)) return;
      differs.add(at);
      disagreeing.push(`${name} at byte ${window.byteStart}`);
    });
    // Measurement 10: each window's displayed text by the service's projection on the parser's
    // events, and by markdown-rs, against the text the page draws for it.
    windows.forEach((window, at) => {
      const shown = answer.shown[at];
      const drawn = drawRun([window], held, undefined);
      if (!shown || !drawn.tree) return;
      const page = projectionOf(drawn.tree).text;
      projected.compared++;
      if (shown.events?.text === page) projected.events++;
      else if (projected.examples.length < 8)
        projected.examples.push({
          name,
          at,
          page: page.slice(0, 160),
          events: shown.events?.text.slice(0, 160),
        });
      if (shown.markdownRs === page) projected.markdownRs++;
    });
    // Gate 2, reading from the top: the reader draws a run and takes in the next window while
    // the check at its end fails, up to the merge bound.
    const parts: RunPart[] = [];
    for (let at = 0; at < windows.length;) {
      const run = [windows[at++]!];
      let drawn = drawRun(run, held, undefined);
      while (
        !drawn.passes &&
        at < windows.length &&
        run.at(-1)!.end - run[0]!.start < MAX_MERGE_BYTES
      ) {
        run.push(windows[at++]!);
        drawn = drawRun(run, held, undefined);
      }
      if (at < windows.length && differs.has(at) && drawn.passes)
        passing.push(`${name} at window ${at}`);
      if (drawn.tree)
        parts.push({
          start: run[0]!.start,
          tree: drawn.tree,
          open: parts.length ? run[0]!.open : [],
          inline: !run[0]!.context.endsWith("\n"),
        });
    }
    // Measurement 7: the windows drawn one after another show the whole text's words. A text
    // too deep for one draw of the whole is not compared. A footnote list is drawn after the
    // window that defines it (R4); any other difference is a defect, named by its first word.
    const drawnWhole = wholeTree(text);
    if (!drawnWhole) return;
    const joined = joinRuns(parts);
    if (words(markdownText(joined)) === words(markdownText(drawnWhole))) return;
    drawnDiffers.push(name);
    const [expected, drawn] = [drawnWhole, joined].map((tree) =>
      words(markdownText(withoutFootnoteLists(tree))).split(" "),
    );
    const at = expected!.findIndex((word, index) => word !== drawn![index]);
    if (at >= 0 || expected!.length !== drawn!.length)
      defects.push(
        `${name}: ${expected!.slice(at, at + 6).join(" ")} / ${drawn!.slice(at, at + 6).join(" ")}`,
      );
  });
  console.log(
    `${cases.length} cases, ${cuts} cuts; gate 1: ${disagreeing.length} disagree; ` +
      `gate 2: ${passing.length} pass the check; drawn text differs in ${drawnDiffers.length}, ` +
      `of which ${defects.length} not by footnote lists`,
  );
  console.log(
    JSON.stringify(
      { disagreeing: disagreeing.slice(0, 40), passing, drawnDiffers, defects },
      null,
      1,
    ),
  );
  console.log(
    `measurement 10: of ${projected.compared} windows, the event projection agrees on ` +
      `${projected.events} and markdown-rs on ${projected.markdownRs}`,
  );
  console.log(JSON.stringify(projected.examples, null, 1));
  expect(passing).toEqual([]);
  expect(defects).toEqual([]);
  expect(projected.events).toBeGreaterThanOrEqual(projected.markdownRs);
});

function jsonLines<T>(path: string): T[] {
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line) as T);
}

// A cut agrees when, in the whole text's parse, it falls where the window says: between
// top-level blocks, between the children of the same open containers, or inside a leaf of the
// same kind under them.
function agrees(whole: Tree, window: MarkdownWindow): boolean {
  const cut = window.utf16Start;
  if (!window.open.length) return !whole.children.some((node) => straddles(node, cut));
  const path: Node[] = [];
  for (let node: Node | undefined = whole; node && "children" in node;) {
    node = (node.children as Node[]).find(
      (child) => (blocks.has(child.type) || leaves.has(child.type)) && straddles(child, cut),
    );
    if (node) path.push(node);
  }
  const expected = window.open.map((kind) => kinds[kind]);
  if (path.map((node) => node.type).join() !== expected.join()) return false;
  const last = path.at(-1);
  return (
    !!last &&
    (leaves.has(last.type) ||
      !("children" in last) ||
      !last.children.some((node) => straddles(node, cut)))
  );
}

function straddles(node: Node, at: number) {
  return (node.position?.start.offset ?? at) < at && (node.position?.end.offset ?? at) > at;
}

function wholeTree(text: string) {
  try {
    const tree = rich.runSync(rich.parse(text), text);
    safeTree(tree);
    return tree;
  } catch (error) {
    if (!(error instanceof RangeError)) throw error;
  }
}

function words(text: string) {
  return text.split(/\s+/).filter(Boolean).join(" ");
}

// The tree without its footnote lists, which windows draw where their definitions stand.
function withoutFootnoteLists(tree: HastRoot): HastRoot {
  const strip = <T extends HastRoot | HastElement>(node: T): T => ({
    ...node,
    children: node.children
      .filter((child) => child.type !== "element" || child.properties.dataFootnotes === undefined)
      .map((child) => (child.type === "element" ? strip(child) : child)),
  });
  return strip(tree);
}
