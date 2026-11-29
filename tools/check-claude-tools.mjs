// Holds the tools the Claude plugin registers to one valid schema. The model reads each tool's
// input schema, the MCP server lists it and the service checks every call against it, so it
// must be a valid draft 2020-12 schema that compiles, and the reviewing tools' examples must pass
// it. Claude Code does not check a plugin tool's input itself. The plugin's draft 7 fallback must
// also reproduce schemars' own draft 7 output for every generated tool.
// Usage: node tools/check-claude-tools.mjs <folder with the freshly generated contracts>
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";

const generated = resolve(process.argv[2]);
const root = resolve(import.meta.dirname, "..");
const { Ajv2020 } = loadAjv();
const load = path => import(pathToFileURL(path).href);
const readJson = path => JSON.parse(readFileSync(path, "utf8"));

const { actionTool, ledgerTools, manageTools } = await load(join(generated, "tool-schema.js"));
const { draft07 } = await load(join(root, "hosts/claude/plugin/hooks/tools.js"));
const { actionInput } = await load(join(root, "hosts/claude/plugin/hooks/workflow.js"));
const fallback = readJson(join(generated, "tool-fallback.json"));
const examples = readJson(join(generated, "ledger-tools.json"));

// Not strict, because the schemas carry the service's own keywords, such as `maxUtf8Bytes`.
const compile = schema => new Ajv2020({ allErrors: true, strict: false, validateFormats: false }).compile(schema);
const DRAFT_2020_12 = "https://json-schema.org/draft/2020-12/schema";
const metaSchema = new Ajv2020({ validateFormats: false }).getSchema(DRAFT_2020_12);

const failures = [];
const generatedTools = [...ledgerTools, ...manageTools];
for (const { name, inputSchema } of [...generatedTools, { name: actionTool.name, inputSchema: actionInput }]) {
  if (![undefined, DRAFT_2020_12].includes(inputSchema.$schema)) {
    failures.push(`${name}: the schema declares ${inputSchema.$schema}, not draft 2020-12`);
  }
  if (!metaSchema(inputSchema)) {
    failures.push(`${name}: not a valid draft 2020-12 schema: ${JSON.stringify(metaSchema.errors?.[0])}`);
  }
  let validate;
  try {
    validate = compile(inputSchema);
  } catch (error) {
    failures.push(`${name}: Ajv cannot compile the schema: ${error.message}`);
    continue;
  }
  if (Object.hasOwn(examples, name) && !validate(examples[name])) {
    failures.push(`${name}: the example fails its own schema: ${JSON.stringify(validate.errors)}`);
  }
}
for (const { name, inputSchema } of generatedTools) {
  if (!isDeepStrictEqual(draft07(inputSchema), fallback[name])) {
    failures.push(`${name}: the draft 7 fallback differs from schemars' draft 7 output`);
  }
}
if (!isDeepStrictEqual(generatedTools.map(tool => tool.name).sort(), Object.keys(fallback).sort())) {
  failures.push("the draft 7 output names other tools than the plugin registers");
}
if (failures.length > 0) {
  console.error(failures.join("\n"));
  process.exit(1);
}

// Ajv is one of the web's locked development dependencies.
function loadAjv() {
  try {
    return createRequire(join(root, "web/package.json"))("ajv/dist/2020.js");
  } catch (error) {
    if (error?.code !== "MODULE_NOT_FOUND") throw error;
    console.error("The contracts check needs the web dependencies. Run make web-install, then run it again.");
    process.exit(1);
  }
}
