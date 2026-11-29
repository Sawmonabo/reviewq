import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { chmodSync, copyFileSync, lstatSync, mkdirSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";

export const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
export const hashFile = async (path) => {
  const hash = createHash("sha256");
  for await (const bytes of createReadStream(path)) hash.update(bytes);
  return hash.digest("hex");
};
export const json = (value) => JSON.stringify(value) + "\n";

export function files(root, prefix = "") {
  const inventory = [];
  for (const name of readdirSync(join(root, prefix)).sort()) {
    if (!/^[A-Za-z0-9._@+-]+$/.test(name)) throw new Error(`Unsupported package filename ${name}`);
    const relative = prefix ? `${prefix}/${name}` : name;
    const meta = lstatSync(join(root, relative));
    if (meta.isDirectory()) inventory.push(...files(root, relative));
    else if (meta.isFile()) inventory.push(relative);
    else throw new Error(`Expected a regular package file at ${relative}`);
  }
  return inventory;
}

// Every staged file is private to the user, as the bundle check requires.
export function copyFile(from, to) {
  mkdirSync(dirname(to), { recursive: true, mode: 0o700 });
  copyFileSync(from, to);
  chmodSync(to, 0o600);
}

export function copyTree(from, to) {
  mkdirSync(to, { recursive: true, mode: 0o700 });
  for (const path of files(from)) copyFile(join(from, path), join(to, path));
}

// Copies only the files Git tracks under `from`. A development checkout also holds files a host
// writes beside a plugin it loads from the folder, and those are not part of a release.
export function copyTracked(from, to) {
  const listed = execFileSync("git", ["ls-files", "-z"], { cwd: from, encoding: "utf8" });
  for (const path of listed.split("\0").filter(Boolean)) {
    if (!lstatSync(join(from, path)).isFile()) throw new Error(`Expected a regular package file at ${path}`);
    copyFile(join(from, path), join(to, path));
  }
}
