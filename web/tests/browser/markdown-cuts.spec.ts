import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import type { Element as HastElement, Root as HastRoot } from "hast";
import type {
  MarkdownContainer,
  MarkdownDefinition,
  MarkdownWindow,
} from "../../src/api/generated/markdown";
import { agrees, cutKind } from "../../src/components/markdown/document/check";
import type { CutKind } from "../../src/components/markdown/document/check";
import { joinRuns } from "../../src/components/markdown/document/merge";
import type { RunPart } from "../../src/components/markdown/document/merge";
import { drawnRuns, keptDraw } from "../../src/components/markdown/document/runs";
import type { RunMemory } from "../../src/components/markdown/document/runs";
import {
  definitionKey,
  drawRun,
  readerWindow,
} from "../../src/components/markdown/document/window-tree";
import type { DrawnRun } from "../../src/components/markdown/document/window-tree";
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
  readonly allowed: readonly (readonly [number, CutKind, number])[];
  readonly opens: readonly (readonly MarkdownContainer[])[];
};
type Tree = ReturnType<typeof rich.parse>;
type Node = Tree | Tree["children"][number];

// `make markdown-cuts` writes the cases and the service's cuts of them here.
const directory = process.env.MARKDOWN_CUTS;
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
test.setTimeout(60 * 60_000);

test("every cut reads as the page's parser reads it, or the reader's check catches it", () => {
  const cases = jsonLines<Case>(`${directory}/cases.jsonl`);
  const answers = jsonLines<Cuts>(`${directory}/cuts.jsonl`);
  const gate1 = {
    listed: 0,
    count: 0,
    disagree: [] as string[],
    byKind: {} as Record<string, number>,
  };
  const gate2 = { runs: 0, differ: [] as string[], passing: [] as string[] };
  const jump = { runs: 0, differ: [] as string[] };
  const late = { differ: [] as string[], unsized: [] as string[] };
  const drawnDiffers: string[] = [];
  const defects: string[] = [];
  const projected = { compared: 0, events: 0, markdownRs: 0, examples: [] as unknown[] };
  cases.forEach(({ name, text }, index) => {
    const answer = answers[index];
    if (!answer) throw new Error(`No cuts for ${name}.`);
    const whole = rich.parse(text);
    // Gate 1: every cut the rule allows, against the whole text's parse.
    for (const [cut, kind, open] of answer.allowed) {
      gate1.listed++;
      if (agrees(whole, cut, answer.opens[open] ?? [], kind)) continue;
      gate1.count++;
      gate1.byKind[kind] = (gate1.byKind[kind] ?? 0) + 1;
      if (gate1.disagree.length < 60) gate1.disagree.push(`${name}: ${kind} at ${cut}`);
    }
    const windows = answer.windows.map((window) => readerWindow(window, text));
    const units = new Map(answer.windows.map((window) => [window.byteStart, window.utf16Start]));
    const held = new Map(
      answer.definitions.map((definition) => [
        definitionKey(definition.label),
        definition.markdown,
      ]),
    );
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
    const differs = new Set(
      answer.windows.flatMap((window, at) =>
        at > 0 && !agrees(whole, window.utf16Start, window.open, cutKind(window)) ? [at] : [],
      ),
    );
    const wholeBlocks = blockIndex(whole, 0, 0, Infinity);
    const facts = new Map(
      answer.windows.flatMap((window) => window.facts.map((fact) => [fact.start, fact] as const)),
    );
    const draw = keptDraw(new Map(), name, held, undefined, facts);
    const compared = new Map<DrawnRun, boolean>();
    const check = (run: DrawnRun) => {
      const known = compared.get(run);
      if (known !== undefined) return known;
      const same = sameBlocks(run, units, wholeBlocks);
      compared.set(run, same);
      return same;
    };
    // Gate 2, reading from the top and scrolling: the reader's own run function draws the
    // window that holds the view and one on each side, for each window in turn.
    const parts: RunPart[] = [];
    const memory: RunMemory = new Map();
    let joinedTo = 0;
    for (let holding = 0; holding < windows.length; holding++) {
      const indexes = [holding - 1, holding, holding + 1].filter(
        (at) => at >= 0 && at < windows.length,
      );
      const { runs } = drawnRuns(windows, indexes, windows[holding]!.start, draw, memory);
      for (const run of runs) {
        const first = run.windows[0]!;
        const last = run.windows.at(-1)!;
        if (run.tree && !compared.has(run)) {
          gate2.runs++;
          if (unsizedTables(run)) late.unsized.push(`${name} at byte ${first.start}`);
          if (!check(run)) gate2.differ.push(`${name} at byte ${first.start}`);
          const next = windows.indexOf(last) + 1;
          if (next < windows.length && differs.has(next) && run.passes)
            gate2.passing.push(`${name} at window ${next}`);
        }
        if (first.start >= joinedTo) {
          joinedTo = last.end;
          if (run.tree)
            parts.push({
              start: first.start,
              tree: run.tree,
              open: parts.length ? first.open : [],
              inline: !first.context.endsWith("\n"),
            });
        }
      }
    }
    // A jump (S19): the reader holds nothing above the windows it is given.
    for (let holding = 0; holding < windows.length; holding++) {
      const indexes = [holding - 1, holding, holding + 1].filter(
        (at) => at >= 0 && at < windows.length,
      );
      const { runs } = drawnRuns(windows, indexes, windows[holding]!.start, draw, new Map());
      for (const run of runs) {
        if (!run.tree) continue;
        jump.runs++;
        if (!check(run)) jump.differ.push(`${name} at byte ${run.windows[0]!.start}`);
      }
    }
    // Measurement 7: the windows drawn one after another show the whole text's words. A text
    // too deep for one draw of the whole is not compared. A footnote list is drawn after the
    // window that defines it (R4); any other difference is a defect, named by its first word.
    const drawnWhole = wholeTree(text);
    if (!drawnWhole) return;
    const joined = joinRuns(parts);
    // The late facts: headings and loose list items drawn as in the whole text.
    if (shape(joined) !== shape(drawnWhole)) late.differ.push(name);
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
    `${cases.length} cases; gate 1: ${gate1.listed} cuts the rule allows, ` +
      `${gate1.count} disagree ` +
      `${JSON.stringify(gate1.byKind)}; gate 2: ${gate2.runs} drawn runs, ${gate2.differ.length} ` +
      `differ from the whole parse, ${gate2.passing.length} disagreeing cuts pass the check; ` +
      `jump: ${jump.runs} runs, ${jump.differ.length} differ; late facts: ${late.differ.length} ` +
      `texts drawn with another shape, ${late.unsized.length} tables continued without widths; ` +
      `drawn text differs in ` +
      `${drawnDiffers.length}, of which ${defects.length} not by footnote lists`,
  );
  console.log(
    JSON.stringify(
      {
        gate1: gate1.disagree,
        gate2: gate2.differ.slice(0, 60),
        passing: gate2.passing,
        jump: jump.differ.slice(0, 20),
        late,
        drawnDiffers,
        defects,
      },
      null,
      1,
    ),
  );
  console.log(
    `measurement 10: of ${projected.compared} windows, the event projection agrees on ` +
      `${projected.events} and markdown-rs on ${projected.markdownRs}`,
  );
  console.log(JSON.stringify(projected.examples, null, 1));
  expect(gate1.count).toBe(0);
  expect(gate2.differ).toEqual([]);
  expect(gate2.passing).toEqual([]);
  expect(defects).toEqual([]);
  expect(late).toEqual({ differ: [], unsized: [] });
  expect(projected.events).toBeGreaterThanOrEqual(projected.markdownRs);
});

function jsonLines<T>(path: string): T[] {
  return readFileSync(path, "utf8")
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line) as T);
}

// Each block node of `tree` that starts in `[from, to)`, keyed by its offset moved by `shift`
// and its kind, with its depth and, for a list item, the number it shows.
function blockIndex(tree: Tree, shift: number, from: number, to: number) {
  const index = new Map<string, string>();
  const walk = (node: Node, depth: number) => {
    if (!("children" in node)) return;
    (node.children as Node[]).forEach((child, at) => {
      if (!blocks.has(child.type) && !leaves.has(child.type)) return;
      const offset = child.position?.start.offset ?? 0;
      if (offset >= from && offset < to) {
        const number =
          child.type === "listItem" && node.type === "list" && node.ordered
            ? (node.start ?? 1) + at
            : "";
        index.set(`${offset + shift}:${child.type}`, `${depth}:${number}`);
      }
      walk(child, depth + 1);
    });
  };
  walk(tree, 0);
  return index;
}

// Whether a drawn run's parse, with its context lines, reads the run's bytes as the whole
// parse does: the same block kinds at the same offsets and depths, each list item with the
// same number; and whether the drawn tree shows each ordered item that number.
function sameBlocks(
  run: DrawnRun,
  units: ReadonlyMap<number, number>,
  whole: ReadonlyMap<string, string>,
) {
  const composed = run.composed;
  const first = run.windows[0];
  const at = first && units.get(first.start);
  if (!composed || at === undefined || !run.tree) return true;
  const length = run.windows.reduce((total, window) => total + window.text.length, 0);
  const shift = at - composed.start;
  const drawn = blockIndex(
    rich.parse(composed.text),
    shift,
    composed.start,
    composed.start + length,
  );
  for (const [key, value] of drawn) if (whole.get(key) !== value) return false;
  for (const [key, value] of whole) {
    const offset = Number(key.slice(0, key.indexOf(":")));
    if (offset >= at && offset < at + length && drawn.get(key) !== value) return false;
  }
  // The drawn tree: each ordered item shows its number from its list's start.
  const pending: (HastRoot | HastElement)[] = [run.tree];
  for (let node = pending.pop(); node; node = pending.pop()) {
    const items = (node.children as HastRoot["children"]).filter(
      (child): child is HastElement => child.type === "element",
    );
    if (node.type === "element" && node.tagName === "ol") {
      const start = Number(node.properties.start ?? 1);
      for (const [index, item] of items.entries()) {
        const offset = item.position?.start.offset;
        if (offset === undefined || offset < composed.start) continue;
        const expected = whole.get(`${offset + shift}:listItem`);
        if (expected !== undefined && !expected.endsWith(`:${start + index}`)) return false;
      }
    }
    pending.push(...items);
  }
  return true;
}

// The headings by level and the list items that hold paragraphs, outside footnote lists.
function shape(tree: HastRoot) {
  const counts = new Map<string, number>();
  const walk = (node: HastRoot | HastElement) => {
    for (const child of node.children) {
      if (child.type !== "element" || child.properties.dataFootnotes !== undefined) continue;
      const loose =
        child.tagName === "li" &&
        child.children.some((item) => item.type === "element" && item.tagName === "p");
      const key = /^h[1-6]$/.test(child.tagName) ? child.tagName : loose ? "loose li" : "";
      if (key) counts.set(key, (counts.get(key) ?? 0) + 1);
      walk(child);
    }
  };
  walk(tree);
  return JSON.stringify([...counts].sort());
}

// Whether a table the run continues from the windows before is drawn without its widths.
function unsizedTables(run: DrawnRun) {
  const start = run.composed?.start ?? 0;
  const pending: (HastRoot | HastElement)[] = run.tree ? [run.tree] : [];
  for (let node = pending.pop(); node; node = pending.pop()) {
    if (
      node.type === "element" &&
      node.tagName === "table" &&
      (node.position?.start.offset ?? start) < start &&
      !node.children.some((child) => child.type === "element" && child.tagName === "colgroup")
    )
      return true;
    for (const child of node.children) if (child.type === "element") pending.push(child);
  }
  return false;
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
