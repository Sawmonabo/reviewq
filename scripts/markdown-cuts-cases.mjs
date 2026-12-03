// Writes the case file for `make markdown-cuts`: each of the project's fragments repeated past
// two windows, with CR LF and bare CR copies; seeded mixes of them; and the large single-block
// cases. One JSON object per line: {"name", "text"}.
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

const [fragmentsPath, outPath] = process.argv.slice(2);
const fragments = readFileSync(fragmentsPath, "utf8").split("\n%%%\n").map((text) => text.trim());
const SIZE = 150 * 1024;
const cases = [];
const repeated = (text, join) => {
  let out = "";
  while (out.length < SIZE) out += text + join;
  return out;
};
fragments.forEach((text, index) => {
  cases.push({ name: `fragment ${index}`, text: repeated(text, "\n\n") });
  cases.push({ name: `fragment ${index} crlf`, text: repeated(text, "\n\n").replaceAll("\n", "\r\n") });
  cases.push({ name: `fragment ${index} cr`, text: repeated(text, "\n\n").replaceAll("\n", "\r") });
});

let seed = 0x2f6e2b1;
const random = () => (seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0) / 4294967296;
const pick = (list) => list[Math.floor(random() * list.length)];
const joins = ["\n", "\n\n", "", "\n\n\n"];
const prefixes = ["", "", "", "> ", "- ", "1. ", "    ", "  ", "| "];
for (let n = 0; n < 30; n += 1) {
  let text = "";
  while (text.length < SIZE) {
    let part = pick(fragments);
    if (random() < 0.3) {
      const prefix = pick(prefixes);
      part = part
        .split("\n")
        .map((line) => (random() < 0.8 ? prefix + line : line))
        .join("\n");
    }
    text += part + pick(joins);
  }
  cases.push({ name: `mix ${n}`, text });
}

const lines = (count, line) => Array.from({ length: count }, (_, index) => line(index)).join("\n");
cases.push({ name: "code block", text: "```\n" + lines(100_000, (i) => `line ${i} of code`) + "\n```\nafter\n" });
cases.push({ name: "table", text: "| a | b |\n| - | - |\n" + lines(100_000, (i) => `| ${i} | row |`) + "\n\nafter\n" });
cases.push({ name: "list 100 deep", text: repeated(lines(100, (i) => " ".repeat(i * 2) + `- item ${i}`), "\n") });
cases.push({ name: "long line", text: "word ".repeat(200_000) + "\n\nafter\n" });
cases.push({ name: "comment", text: "<!--\n" + "comment line\n\n".repeat(10_000) + "-->\nafter\n" });
cases.push({ name: "pre", text: "<pre>\n" + "pre line\n\n".repeat(10_000) + "</pre>\n\nafter\n" });
cases.push({ name: "details around a fence", text: "<details>\n<summary>Logs</summary>\n\n```\n" + lines(20_000, (i) => `log ${i}`) + "\n```\n\n</details>\n\nafter\n" });
cases.push({ name: "strong across lines", text: lines(40_000, (i) => (i % 7 === 3 ? "short **two" : i % 7 === 4 ? "words** short" : "a short line")) + "\n" });

mkdirSync(dirname(outPath), { recursive: true });
writeFileSync(outPath, cases.map((entry) => JSON.stringify(entry)).join("\n") + "\n");
console.log(`${cases.length} cases`);
