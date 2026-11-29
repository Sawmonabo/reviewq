import { execFileSync } from "node:child_process";
import {
  chmodSync, copyFileSync, existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync,
  realpathSync, renameSync, rmSync, writeFileSync,
} from "node:fs";
import { join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { copyTracked, copyTree, digest, files, hashFile, json } from "./files.mjs";
import { stageHosts, validateClaude } from "./hosts.mjs";

const root = fileURLToPath(new URL("../../", import.meta.url));
const run = (program, args, cwd = root) =>
  execFileSync(program, args, { cwd, encoding: "utf8", maxBuffer: 24 * 1024 * 1024 }).trim();
const clean = () => !run("git", ["status", "--porcelain"]);

function put(path, bytes) {
  writeFileSync(path, bytes, { mode: 0o600, flag: "wx" });
}

function checkWeb(web, inventory) {
  for (const entry of ["index.html", "diagram-producer.html"]) {
    const index = readFileSync(join(web, entry), "utf8");
    if (!/<script\b[^>]*type="module"/.test(index)) throw new Error(`Missing production module entry ${entry}`);
    for (const [, reference] of index.matchAll(/\b(?:src|href)="(\/[^"]+)"/g)) {
      if (!inventory.has(reference.slice(1).split(/[?#]/, 1)[0])) {
        throw new Error(`Missing web entry reference ${reference}`);
      }
    }
  }
  for (const entry of ["stopped.html", "worker.js", "manifest.webmanifest"]) {
    if (!inventory.has(entry)) throw new Error(`Missing web file ${entry}`);
  }
  // The service swaps this one literal to show the stopped page's Start button.
  if (readFileSync(join(web, "stopped.html"), "utf8").split('data-door="off"').length !== 2) {
    throw new Error('stopped.html must contain data-door="off" exactly once');
  }
  for (const path of inventory) {
    if (!path.endsWith(".js")) continue;
    const code = readFileSync(join(web, path), "utf8");
    for (const [, target] of code.matchAll(/(?:import\(\s*|from\s*)["']\.\/([A-Za-z0-9_@.+-]+\.(?:js|css))["']/g)) {
      const nearby = path.slice(0, path.lastIndexOf("/") + 1) + target;
      if (!inventory.has(nearby)) throw new Error(`Missing lazy web asset ${nearby}`);
    }
  }
}

async function main() {
  if (!clean()) throw new Error("Package an exact committed source tree");
  const source = run("git", ["rev-parse", "HEAD"]);
  const platform = run("rustc", ["-vV"]).match(/^host: (.+)$/m)?.[1];
  if (!platform || !/^[A-Za-z0-9_-]+-linux-[A-Za-z0-9_-]+$/.test(platform)) {
    throw new Error("The current target is not a supported native Linux target");
  }
  const metadata = JSON.parse(run("cargo", ["metadata", "--locked", "--format-version", "1", "--filter-platform", platform]));
  const application = metadata.packages.find((item) => item.name === "reviewq");
  const target = metadata.target_directory;
  const dist = resolve(root, "web/dist");
  const requested = process.argv[2] ? resolve(process.argv[2]) : join(target, "package");
  if (process.argv.length > 3) throw new Error("Usage: assemble.mjs [output-parent]");
  mkdirSync(requested, { recursive: true, mode: 0o700 });
  if (lstatSync(requested).isSymbolicLink()) throw new Error("Package output is a symlink");
  // The bundle check takes only a canonical path, and a build driver may link the target folder.
  const output = realpathSync(requested);
  const directory = join(output, `reviewq-${application.version}-${platform}`);
  const stage = mkdtempSync(join(output, ".reviewq-package."));
  try {
    const binary = join(stage, "bin/reviewq");
    mkdirSync(join(stage, "bin"), { mode: 0o700 });
    copyFileSync(join(target, "release/reviewq"), binary);
    chmodSync(binary, 0o700);
    copyTree(dist, join(stage, "web"));
    checkWeb(join(stage, "web"), new Set(files(join(stage, "web"))));
    await stageHosts(join(root, "hosts"), join(stage, "hosts"), application.version);
    validateClaude(join(stage, "hosts/claude"));
    copyTracked(join(root, "packaging"), join(stage, "packaging"));
    const inventory = await Promise.all(files(stage).sort().map(async (path) => {
      const absolute = join(stage, path);
      const meta = lstatSync(absolute);
      return { path, mode: meta.mode & 0o777, size: meta.size, sha256: await hashFile(absolute) };
    }));
    const manifest = json({ format: 1, version: application.version, target: platform, source,
      protocol: 1, store: 2, files: inventory });
    put(join(stage, "manifest.json"), manifest);
    if (!clean() || source !== run("git", ["rev-parse", "HEAD"])) throw new Error("Source changed while packaging");
    if (run(binary, ["--version"], stage) !== `reviewq ${application.version}`) throw new Error("Wrong staged binary version");
    run(binary, ["--help"], stage);
    run(binary, ["internal", "verify-bundle", stage], stage);
    const elf = run("readelf", ["--wide", "--program-headers", binary], stage);
    const loader = elf.match(/Requesting program interpreter: ([^\]]+)\]/)?.[1];
    console.log(loader ? `Platform loader ${loader}` : "Static executable (no ELF interpreter)");
    if (existsSync(directory)) {
      if (lstatSync(directory).isSymbolicLink() ||
          readFileSync(join(directory, "manifest.json"), "utf8") !== manifest) {
        throw new Error(`A different release already exists at ${directory}`);
      }
      run(binary, ["internal", "verify-bundle", directory], stage);
    } else {
      renameSync(stage, directory);
    }
    console.log(`${directory}\nBundle SHA-256 ${digest(manifest)}`);
  } finally {
    rmSync(stage, { recursive: true, force: true });
  }
}

await main();
