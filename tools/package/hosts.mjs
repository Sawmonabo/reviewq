import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir, tmpdir } from "node:os";
import { copyFile, copyTracked, digest, files, hashFile, json } from "./files.mjs";

// The management skill has one source file, in the agents crate. Each host's plugin carries its
// own copy.
const SKILL = "crates/reviewq-agents/assets/skills/reviewq-manage/SKILL.md";
const PLUGIN_SKILL = "skills/reviewq-manage/SKILL.md";
const CLAUDE_PLUGIN = "claude/plugin";
const CODEX_MARKETPLACE = "codex/marketplace";
const CODEX_PLUGIN = `${CODEX_MARKETPLACE}/plugins/reviewq`;

const readJson = (path) => JSON.parse(readFileSync(path, "utf8"));

// Stages the hosts' files from the repository at `root` into `hosts` and stamps each plugin's
// version.
export async function stageHosts(root, hosts, version) {
  for (const host of ["claude", "codex"]) copyTracked(join(root, "hosts", host), join(hosts, host));
  for (const plugin of [CLAUDE_PLUGIN, CODEX_PLUGIN]) {
    copyFile(join(root, SKILL), join(hosts, plugin, PLUGIN_SKILL));
  }
  await stampClaude(hosts, version);
  await stampCodex(hosts, version);
}

// The release version with a digest of what the host installs, taken before the stamp, so a
// change to any plugin file, the skill copy included, gives the host a new version to update to.
async function contentVersion(directory, version) {
  const source = await Promise.all(files(directory).sort().map(async (path) =>
    [path, await hashFile(join(directory, path))],
  ));
  return `${version.split("+", 1)[0]}+reviewq.${digest(json(source)).slice(0, 20)}`;
}

async function stampClaude(hosts, version) {
  const pluginPath = join(hosts, CLAUDE_PLUGIN, ".claude-plugin/plugin.json");
  const marketPath = join(hosts, "claude/.claude-plugin/marketplace.json");
  const nativeVersion = await contentVersion(join(hosts, "claude"), version);
  const plugin = readJson(pluginPath);
  const market = readJson(marketPath);
  const entry = market.plugins.find((item) => item.name === "reviewq");
  if (plugin.name !== "reviewq" || market.name !== "reviewq" || entry?.source !== "./plugin") {
    throw new Error("Invalid ReviewQ Claude plugin or marketplace identity");
  }
  plugin.version = nativeVersion;
  market.metadata = { ...market.metadata, version: nativeVersion };
  entry.version = nativeVersion;
  writeFileSync(pluginPath, json(plugin));
  writeFileSync(marketPath, json(market));
}

// Codex copies the plugin into a cache folder named for its version. `plugin add` replaces
// that copy, at a new version or the same one.
async function stampCodex(hosts, version) {
  const pluginPath = join(hosts, CODEX_PLUGIN, ".codex-plugin/plugin.json");
  const market = readJson(join(hosts, CODEX_MARKETPLACE, ".agents/plugins/marketplace.json"));
  const nativeVersion = await contentVersion(join(hosts, CODEX_MARKETPLACE), version);
  const plugin = readJson(pluginPath);
  const entry = market.plugins.find((item) => item.name === "reviewq");
  if (plugin.name !== "reviewq" || market.name !== "reviewq" ||
      entry?.source?.source !== "local" || entry.source.path !== "./plugins/reviewq") {
    throw new Error("Invalid ReviewQ Codex plugin or marketplace identity");
  }
  plugin.version = nativeVersion;
  writeFileSync(pluginPath, json(plugin));
}

export function validateClaude(marketplace) {
  const selected = process.env.REVIEWQ_PACKAGE_CLAUDE;
  if (selected === "skip") {
    console.log("Claude validation skipped.");
    return;
  }
  const executable = selected || join(homedir(), ".local/bin/claude");
  if (!existsSync(executable)) {
    if (selected) throw new Error("REVIEWQ_PACKAGE_CLAUDE does not exist");
    console.log("Claude validation unavailable. Set REVIEWQ_PACKAGE_CLAUDE to select the host.");
    return;
  }
  const config = mkdtempSync(join(tmpdir(), "reviewq-claude-validate."));
  try {
    const verify = (args) => execFileSync(resolve(executable), args, {
      cwd: config, env: { HOME: config, CLAUDE_CONFIG_DIR: config, PATH: process.env.PATH },
      encoding: "utf8", timeout: 25_000,
    }).trim();
    const version = verify(["--version"]);
    for (const directory of [marketplace, join(marketplace, "plugin")]) {
      const result = JSON.parse(verify(["plugin", "validate", "--strict", "--json", directory]));
      if (result.success !== true) throw new Error("Claude strict validation failed");
    }
    console.log(`Claude strict marketplace and plugin validation passed (${version})`);
  } finally {
    rmSync(config, { recursive: true, force: true });
  }
}
