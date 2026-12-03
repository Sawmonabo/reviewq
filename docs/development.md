# Developing ReviewQ

This page is for people changing ReviewQ. To install and use it, start with the [README](../README.md) and the [guide](guide.md).

## Build and install from a checkout

On Linux or WSL with a running systemd user manager, version 242 or newer, build from a clean checkout. Use GNU Make, Rust 1.100.0, Node.js 24.19.0 or newer, pnpm 12.15.0, cargo-deny 0.21.0 and `readelf` from GNU binutils. Build with a Linux runtime compatible with the target machine.

```sh
make web-install
make package
```

`make package` refuses a tree with uncommitted changes, builds the web files and the program, and then asks the program to write its own release folder with `reviewq internal build-release`. It prints the folder, the bundle digest and the platform loader `readelf` reports. The release check validates the Claude plugin and marketplace with `~/.local/bin/claude` when present. Set `REVIEWQ_PACKAGE_CLAUDE` to select another executable, or to `skip` to package without that check. Use the printed folder, an absolute path, as `<release folder>`.

```sh
<release folder>/bin/reviewq install --from <release folder>
~/.local/bin/reviewq
```

The first command installs and starts the user service. The second opens the dashboard. Open the address printed by your installation or `reviewq open --print-url` directly in any local browser while the service is running. Use `reviewq status` to check the running service, `reviewq stop` and `reviewq start` to control it, and `reviewq logs` for the service journal. The command lives in `~/.local/bin`. Install a new verified bundle with the same command to update. After the new service is ready, ReviewQ retires verified older bundles. Keep a separate verified bundle if you need to downgrade later. `reviewq uninstall` removes the installed software and keeps the local database and runtime settings.

The installer prints the runtime configuration path and reports a missing agent by name. Configure the agents' executables there with `codexCommand` and `claudeCommand` if they live outside `~/.local/bin`. In an open Claude Code session, use `/reload-plugins` after installation or an update. Run `reviewq notify-test` to check the local desktop notification service. [Runtime configuration and recovery](specs/operations.md)

ReviewQ adds two user hooks to Codex, `Stop` and `SessionStart`. The first reminds a lead that ends its turn without closing its review, and the second gives it the saved findings again after its context is compacted. Codex runs only hooks it trusts, so ReviewQ trusts these two, and no others, in Codex's `config.toml`; you can review or turn them off on Codex's `/hooks` screen. Codex sessions started after that run them, and ReviewQ asks Codex's running app-server to load them into the sessions it already holds open. A session Codex runs in a process of its own picks them up once Codex loads it again, as after Codex restarts. Uninstalling removes that trust again. A Codex older than 0.129.0 cannot be asked, and there you trust them on `/hooks` yourself. Without the hooks ReviewQ still saves a review's findings and sections and the lead can still submit it; a review that is not submitted still shows as unfinished. [Codex hook trust](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks)

## Develop

Install the locked browser dependencies once, then start the development server:

```sh
make web-install
pnpm --dir web run dev
```

`web/dev.mjs` binds `127.0.0.1` on port 5173 and runs Vite on that listener. Set `REVIEWQ_WEB_PORT=0` to bind an available port. The runner owns the listener because Vite's own port probe looks at the all-addresses ports first, and on WSL that probe can hold the loopback port for several seconds. Saving browser code updates the page through hot module replacement. Ctrl+C stops the runner.

Without a backend the browser runs alone, and every API call answers 503. Set `REVIEWQ_BACKEND` to a loopback address, such as `http://127.0.0.1:8766` for the installed service, to forward `/api/v1/` to it. The page then also gets the provider lists that service serves.

To work against this checkout's own service, start it on a separate data directory, then start the browser's server in a second terminal:

```sh
make dev-backend DATA_DIR="$HOME/reviewq-dev"
REVIEWQ_BACKEND=http://127.0.0.1:8790 REVIEWQ_READ_ONLY=0 pnpm --dir web run dev
```

`make dev-backend` builds the web files and runs this checkout's `reviewq serve` on port 8790; `PORT=<port>` changes the port. It refuses a data directory that is or could be the installed ReviewQ's: a relative path, a path under `web/` or under the installed data directory, and a folder that holds `current`, `releases` or `service.json`. Add `VALIDATION=1` for a disposable service with background provider polling and agent actions turned off. Rebuild and restart the service yourself after changing Rust sources.

Two protections keep the installed ReviewQ safe. The development server refuses every write unless `REVIEWQ_READ_ONLY=0`, and even then it asks the backend before each write and passes it only when the backend reports that it runs in the foreground, so the installed service and a validation service are never written. A validation service refuses the installed data directory.

Run checks from a second terminal. Use cargo-nextest, cargo-deny, ripgrep, rustfmt and Clippy. The browser suite uses the Chromium build that matches the locked Playwright version.

```sh
make check
make web-build
make web-test
```

`make check` runs five parts: `make file-names` (no Rust file or folder is named for a kind of thing), `make deny` (which crates may use SQLite, the MCP library, the HTTP server and client, and the file watcher), `make types-check` (the browser's type modules against the Rust types), `make rust-check` (formatting, Clippy, tests and doctests) and `make web-check` (TypeScript, ESLint, import rules, unused files, Prettier, the report layout test, and ESLint over the Claude Code plugin's scripts). `make fmt` formats both stacks; `make fmt-check` only checks Rust formatting. Run `make types` after changing an API type in `reviewq-protocol`. The next two commands build production assets and run Playwright. On a fresh development machine, `pnpm --dir web exec playwright install chromium` provisions the browser. `make check-low` uses one Rust build job and one test slot. Developers using mbx can run `make check-cached`. The [CI workflow](../.github/workflows/ci.yml) runs `make check` on every push to `main` and every pull request; the README's CI badge shows its result. [Make targets](../Makefile) · [Rust toolchain](../rust-toolchain.toml) · [Web tooling](../web/package.json)

## The installer and a release

[`install.sh`](../install.sh) is what the README's one-line install runs. It gets one bundle and hands it to that bundle's own `reviewq install`, so the setup steps live only in the program.

| Piece | What it does |
| --- | --- |
| [`install.sh`](../install.sh) | Downloads a release archive and checks it against `checksums.txt`, or clones a branch and builds it. It never uses sudo, refuses root, and works in a folder under `~/.cache` that it deletes. `--dry-run` prints the steps. |
| [`scripts/with-tools.sh`](../scripts/with-tools.sh) | Runs one command with the Rust, Node and pnpm versions this checkout pins. A missing tool is fetched into the folder you name. Both the installer's branch build and the release workflow call it, so a clean machine builds one way. |
| `make release-assets` | Packages the bundle and writes the files of one release into `target/release-assets`: the bundle as `reviewq-<version>-<target>.tar.gz` with `LICENSE` and `NOTICE` beside the bundle folder, `install.sh` and `checksums.txt`. |
| [Release workflow](../.github/workflows/release.yml) | Runs on a pushed `v*` tag that names the workspace version. It builds in an old Linux base so the program starts on older distributions, then publishes the release. A tag with a suffix, such as `v0.2.0-rc.1`, becomes a pre-release. |

To test the installer without GitHub, serve a `release-assets` folder over HTTP as `<address>/latest/download/` and set `REVIEWQ_INSTALL_BASE_URL=<address>`. For a branch build from a local clone, set `REVIEWQ_INSTALL_REPO_URL=file:///path/to/repository`.

## Find the design

| Question | Start here |
| --- | --- |
| What owns the review, its data and the user interaction? | [Architecture](architecture.md) and [project layout](project-layout.md) |
| Which behaviors must hold? | [Data contracts](specs/data-contracts.md), [persistence](specs/persistence.md), [agent sessions](specs/agent-sessions.md), [queue and settings](specs/queue-and-settings.md), [review workflow](specs/review-workflow.md), [review reader](specs/review-reader.md), [browser experience](specs/browser-experience.md) and [operations](specs/operations.md) |
| How do I choose a package or place code? | [Dependency decisions](dependency-decisions.md), [Rust conventions](rust-conventions.md), [React and TypeScript conventions](react-typescript-conventions.md) and [repository rules](../AGENTS.md) |
| What qualifies the product for release? | [Acceptance criteria](specs/acceptance.md), with its browser and release qualification |

## Dispatch, merge and cleanup

### Dispatch and merge

1. **Default to one writer in the primary checkout.** Record accepted local `main`, the design revision, affected callers, owned paths and one observable end-to-end result. Use a short-lived local branch in this checkout for the candidate. Include the smallest real caller and its implementation. Review and merge each runnable slice as soon as it passes, before accumulating another slice or waiting for a whole layer.
2. **Add a second writer only for independent work.** The lead records both scopes, accepted prerequisites, each first caller and why the changes can run and be accepted separately. Implement a shared capability, changing contract, registration, schema step, lockfile or generator once with one writer and merge it before assigning its consumers. Different filenames alone do not establish independence. Use at most two ReviewQ implementation checkouts in total, the primary and **one** temporary worktree for that second writer. A paused worktree still occupies the slot. The independent reviewer uses the existing candidate checkout with a private data directory. Each implementation checkout uses its own Cargo target directory when their workspace sources differ. The package registry and toolchain cache can be shared. Remove the temporary target after merge.
3. **Compare behavior before dispatch and again before every merge.** Trace the planned behavior, its callers and existing implementations on accepted `main`. In each active checkout inspect `git diff main...HEAD`, staged changes with `git diff --cached`, unstaged changes with `git diff` and new files listed by `git status --short --untracked-files=all`. Read the new source files as well. Compare both changes side by side for repeated queries, adapters, validation, state transitions or UI behavior even in unrelated paths. Record the matching owners and call sites. When the work overlaps, pause the affected writer, give the common implementation and its first consumer one owner, then redirect the remaining callers to the accepted revision.
4. The lead brings the latest accepted `main` into the candidate, registers the actual callers and regenerates affected locks and the browser types. Record the candidate SHA, diff and focused checks. Run `make deny` after manifest edits, `make web-install` for locked web tooling, `make check` or `make check-low` for cross-stack work, `make web-build` for production assets and `make web-test` against the intended target. Exercise the change's command, HTTP, MCP, terminal or populated browser entry. Keep acceptance evidence for that candidate.
5. A separate reviewer independently checks the material user path, source observations and affected callers on the recorded candidate. The lead records the disposition, evidence, proof limits and accepted SHA, and fast-forwards local `main` to the reviewed commit. If `main` advances during review, integrate it and repeat the affected comparison, checks and review. After each merge, bring any remaining work onto the new accepted base, update ownership and retire duplicate proposals before resuming. Publication requires separate user authorization.

For a Cargo addition, apply the manifest change with its real consumer, run `cargo check -p <package>` once to update the lock, inspect the diff and run `cargo check --locked -p <package>`. For a direct web dependency, apply the manifest change and run `pnpm --dir web install --lockfile-only --no-frozen-lockfile` on the candidate, inspect the lock and run `make web-install`. Carry only the integrated locks forward. After changing an API type, run `make types` and check `git status --porcelain -- web/src/api/generated/` for changed, removed or untracked modules.

### Working rules

- An implementer edits only the paths its task owns. A needed change elsewhere is reported to the lead with the reason, and the lead assigns it.
- Implementers run no Git command that writes. The lead checks each task's paths, runs the checks and commits one task per commit.
- An implementer never signals a process it did not start and starts no service on the installed data directory.
- Before dispatch the lead searches the tree for an existing implementation of anything a task is about to add. After the work lands the lead compares the new files side by side for repeated queries, validation or text, and gives a repeat one owner before the next task starts.

### Cleanup after each merge

The lead keeps a private cleanup list of task-created branch names, checkout paths, temporary roots (including their parents created for the task), processes and output destinations. For each artifact kept after merge, record the user request or open issue it serves. A closed task normally keeps one small receipt with its revision, artifact digest, result and proof limits. When an issue closes, remove its working captures, benchmark binaries and superseded checkpoints. This includes build and dependency directories, generated repositories and worktrees, databases, disposable agent homes and browser profiles, logs, traces, screenshots, packages and test output under or outside the checkout. Direct new output into task-owned locations. Record any existing shared cache or pre-existing files to preserve.

1. Stop the task's services, agents, browsers and test servers. Save the accepted SHA, artifact digest, measurements and reviewer receipt, plus any required private artifacts, outside the directories to be removed. Inventory `git worktree list --porcelain`, branch tips and each checkout's `git status --short --untracked-files=all`. List ignored paths by directory with `git ls-files --others --ignored --exclude-standard --directory`. Inspect them against the cleanup list, including any unexpected contents inside generated directories and external roots. An unexpected file keeps its checkout or directory in place until ownership is resolved.
2. Use the primary checkout on the receiving branch. Set `accepted_ref` to local `main` or the recorded temporary integration branch that accepted the slice. Verify its accepted SHA, re-read the task branch tip and require it to match the cleanup list. Run `git merge-base --is-ancestor "$tip" "$accepted_ref"` and require exit 0. Keep the integration branch until its own tip passes the same check against `main`. For a squash, cherry-pick, diverged tip or uncommitted work, keep the branch and any unique files, report what remains and reconcile outstanding work with its owner. Matching patch bytes alone do not establish Git ancestry.
3. Delete only the verified, task-owned generated files and disposable directories, including ignored artifacts. Preserve versioned deliverables, unrelated user files, shared caches and retained private evidence. Once the temporary checkout is clean, run `git worktree remove "$worktree"` from the primary checkout, then `git branch -d "$branch"` after the ancestry check. For work done in the primary checkout, switch to the accepted receiving branch before deleting the merged task branch. Apply the same reachability and deletion steps to any temporary integration branch at final acceptance. A refusal leaves the work available for inspection. Avoid force removal, `git clean -fdx` and global cache pruning.
4. Remove the recorded, now-empty temporary parents with `rmdir`. Read back the worktree list, local branches, checkout status and every owned output path. Record each removal or retained evidence path. Keep unresolved items open with a named owner.
