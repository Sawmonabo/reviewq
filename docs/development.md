# Developing ReviewQ

This page is for people changing ReviewQ. To install and use it, start with the [README](../README.md) and the [guide](guide.md).

## Build and install from a checkout

On native Linux or WSL with a running systemd user manager, version 242 or newer, build from a clean checkout. Use GNU Make, Rust 1.100.0, Node.js 24.19.0 or newer, pnpm 12.15.0 and `readelf` from GNU binutils. Build with a Linux runtime compatible with the target machine.

```sh
make web-install
make package
```

The package target prints its directory, manifest digest and required platform loader. It validates the Claude plugin and marketplace with `~/.local/bin/claude` when present. Set `REVIEWQ_PACKAGE_CLAUDE` to select another executable, or to `skip` to package without that check. Use the printed package directory, an absolute path, as `<release folder>`.

```sh
<release folder>/bin/reviewq install --from <release folder>
~/.local/bin/reviewq
```

The first command installs and starts the user service. The second opens the dashboard. Open the address printed by your installation or `reviewq open --print-url` directly in any local browser profile while the service is running. Use `reviewq status` to check the running profile, `reviewq stop` and `reviewq start` to control it, and `reviewq logs` for the service journal. The CLI lives in `~/.local/bin`. Install a new verified bundle with the same command to update. After the new service is ready, ReviewQ retires verified older bundles. Keep a separate verified bundle if you need to downgrade later. `reviewq uninstall` removes the installed software and retains the local database and runtime settings.

The installer prints the runtime configuration path and reports missing native providers by name. Configure exact native executables there with `codexCommand` and `claudeCommand` if they live outside `~/.local/bin`. In an open Claude Code session, use `/reload-plugins` after installation or an update. Run `reviewq notify-test` to check the local desktop notification service. [Runtime configuration and recovery](specs/operations.md)

ReviewQ adds two user hooks to Codex, `Stop` and `SessionStart`. The first reminds a lead that ends its turn without closing its review, and the second gives it the saved findings again after its context is compacted. Codex runs only hooks it trusts, so ReviewQ trusts these two, and no others, in Codex's `config.toml`; you can review or turn them off on Codex's `/hooks` screen. Codex sessions started after that run them, and ReviewQ asks Codex's running app-server to load them into the sessions it already holds open. A session Codex runs in a process of its own picks them up once Codex loads it again, as after Codex restarts. Uninstalling removes that trust again. A Codex older than 0.129.0 cannot be asked, and there you trust them on `/hooks` yourself. Without the hooks ReviewQ still saves a review's findings and sections and the lead can still submit it; a review that is not submitted still shows as unfinished. [Codex hook trust](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks)

## Develop

For UI development against your installed ReviewQ service, run `pnpm --dir web run dev --installed` and open the printed loopback URL. Vite updates the UI live and forwards read-only requests to the running service. The installed backend updates when you install a new package.

Install the locked browser dependencies once. The development URL serves the current checkout through Vite. Saving browser code or applying a branch change there uses hot module replacement when possible. The installed ReviewQ URL serves its packaged release until the next installation.

```sh
make web-install
pnpm --dir web run dev --profile "$PWD/.agents/tmp/reviewq-dev-profile"
```

The runner prints its loopback frontend URL and uses port 5173 by default. Set `REVIEWQ_WEB_PORT=0` to bind an available port. Run without `--profile` for browser-only development. With an explicit separate profile, the same URL also proxies the Rust API. Save Rust sources or merge a branch that changes them to rebuild the checkout's backend. The current backend keeps serving during the build and stays available if compilation fails. After a successful build the runner restarts its backend against the same profile and browser port. Ctrl+C stops the development processes.

Use `--backend-port 8790` to select a fixed backend port across runner launches. The backend selects an available loopback port by default and keeps it across restarts; it listens on IPv4 and IPv6 loopback at that port. Add `--read-only` to limit the frontend to reads and report quote lookup. Add `--validation` for a disposable runtime with background provider polling and native actions disabled. Use a separate profile for development, with its own SQLite state. Stop an existing daemon for that profile before starting the runner.

Run checks from a second terminal. Use cargo-nextest, rustfmt and Clippy. The browser suite uses the Chromium build that matches the locked Playwright version.

```sh
make check
make web-build
make web-test
```

`make check` runs crate boundary checks, compares the browser types (`make types-check`) and the Claude plugin's tool modules (`make contracts-check`) with the Rust types, and runs Rust formatting/lints/tests/doctests and web static checks. The next two commands build production assets and run Playwright. On a fresh development machine, `pnpm --dir web exec playwright install chromium` provisions the browser. `make check-low` uses one Rust build job and one test slot. Developers using mbx can run `make check-cached`. The [CI workflow](../.github/workflows/ci.yml) runs `make check` on every push to `main` and every pull request; the README's CI badge shows its result. [Make targets](../Makefile) · [Rust toolchain](../rust-toolchain.toml) · [Web tooling](../web/package.json)

## The installer and a release

[`install.sh`](../install.sh) is what the README's one-line install runs. It gets one bundle and hands it to that bundle's own `reviewq install`, so the setup steps live only in the program.

| Piece | What it does |
| --- | --- |
| [`install.sh`](../install.sh) | Downloads a release archive and checks it against `checksums.txt`, or clones a branch and builds it. It never uses sudo, refuses root, and works in a folder under `~/.cache` that it deletes. `--dry-run` prints the steps. |
| [`tools/package/with-tools.sh`](../tools/package/with-tools.sh) | Runs one command with the Rust, Node and pnpm versions this checkout pins. A missing tool is fetched into the folder you name. Both the installer's branch build and the release workflow call it, so a clean machine builds one way. |
| `make release-assets` | Packages the bundle and writes the files of one release into `target/release-assets`: the bundle as `reviewq-<version>-<target>.tar.gz` with `LICENSE` and `NOTICE` beside the bundle folder, `install.sh` and `checksums.txt`. |
| [Release workflow](../.github/workflows/release.yml) | Runs on a pushed `v*` tag that names the workspace version. It builds in an old Linux base so the program starts on older distributions, then publishes the release. A tag with a suffix, such as `v0.2.0-rc.1`, becomes a pre-release. |

To test the installer without GitHub, serve a `release-assets` folder over HTTP as `<address>/latest/download/` and set `REVIEWQ_INSTALL_BASE_URL=<address>`. For a branch build from a local clone, set `REVIEWQ_INSTALL_REPO_URL=file:///path/to/repository`.

## Find the design or the next task

| Question | Start here |
| --- | --- |
| What owns the review, its data and the user interaction? | [Architecture](architecture.md) and [source layout](project-layout.md) |
| Which behaviors must survive implementation? | [Data contracts](specs/data-contracts.md), [persistence](specs/persistence.md), [native sessions](specs/agent-sessions.md), [queue and settings](specs/queue-and-settings.md), [review workflow](specs/review-workflow.md), [browser experience](specs/browser-experience.md) and [operations](specs/operations.md) |
| How do I choose a package or place code? | [Dependency decisions](dependency-decisions.md), [Rust conventions](rust-conventions.md), [React and TypeScript conventions](react-typescript-conventions.md) and [repository rules](../AGENTS.md) |
| Which work can run independently? | The [implementation roadmap](plans/roadmap.md) lists prerequisite revisions, file owners and a brief for each task. The integration owner wires shared files. A separate reviewer exercises the resulting revision before dependent work advances. |
| What qualifies the product for release? | [Acceptance criteria](specs/acceptance.md), [browser qualification](plans/06-release/browser-qualification.md) and the [installed release check](plans/06-release/release-check.md) define the fixture, real-host and desktop evidence required from the built artifact. |
