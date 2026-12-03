# ReviewQ project layout

The repository holds a Rust workspace of ten crates, a Vite browser app and their checks. Who may use whom is in the [crate table](../crates/AGENTS.md), the one copy of that rule.

```text
.
├── AGENTS.md, crates/AGENTS.md, web/AGENTS.md   repository, Rust and web rules
├── Cargo.toml, Cargo.lock, rust-toolchain.toml, rustfmt.toml, clippy.toml, deny.toml
├── .cargo/config.toml, .config/nextest.toml, .mbx.toml   build jobs, test slots, build cache
├── Makefile                                     every check and build command
├── crates/reviewq-*/                            the ten crates
├── web/                                         the browser app, its tooling and tests
├── docs/                                        guide, development notes and specifications
├── scripts/with-tools.sh                        runs a command with the pinned toolchains
├── install.sh                                   the one-line installer
├── .github/workflows/                           CI and the release workflow
└── LICENSE, NOTICE, README.md
```

## Crates

- **`reviewq-utils`** holds small helpers that know nothing of reviews: clock, files, hashing, process, text, waiting and small caches.
- **`reviewq-platform`** talks to the machine: the browser, the terminal, systemd, WSL, desktop notifications and the user's folders. Its `assets/` hold the notification picture and the Windows helper script.
- **`reviewq-protocol`** defines what crosses a boundary: the API types under `src/api/`, the agents' tool arguments and replies under `src/tools/`, IDs, events and the value lists the browser shares. Its `export-schema` program writes the JSON Schema the browser's types come from.
- **`reviewq-store`** opens the SQLite file, hands out transactions, runs each owner's schema steps, journals changes and wakes subscribers. It also keeps side caches and the transcript search index. It names no feature's table.
- **`reviewq-core`** holds the product: one folder per feature (`queue`, `changes`, `launch`, `sessions`, `transcripts`, `reports`, `actions`, `decisions`, `followups`, `notifications`, `settings`, `markdown`), each with its tables and queries, and the provider contracts in `src/providers/`. `Core` opens the store with every owner's schema steps.
- **`reviewq-agents`** holds the two agent providers under `src/providers/` and the tools agents call: the reviewing and managing tools, the MCP server and the dispatcher that checks the caller. The management skill's one source is `assets/skills/reviewq-manage/SKILL.md`.
- **`reviewq-git-hosting`** and **`reviewq-issue-trackers`** hold the GitLab and Jira providers: settings checks, lists, reads and the calls behind core's contracts.
- **`reviewq-daemon`** is the service: start-up, which builds the providers and hands them to core, the HTTP routes under `src/http/`, the background jobs, the service descriptor, the agent key and the diagram renderer.
- **`reviewq-cli`** builds the program `reviewq`: the command tree, the client of the running service, `ack`, `action`, `review` and `serve` each in its file under `src/commands/`, the service commands in `src/service.rs`, `status`, `refresh` and `open`'s request in `src/client.rs`, the installer under `src/install/` and the hidden `internal` commands, including `build-release`, which writes the release folder. Its `assets/reviewq.service.in` is the user unit template.

A crate's tests read their data from its `tests/fixtures/` folder, such as the worked report in `crates/reviewq-core/tests/fixtures/worked.md`.

## Providers

Each provider is a private module with its file and folder in its kind's crate:

- `crates/reviewq-agents/src/providers/codex/` and `crates/reviewq-agents/src/providers/claude/`, listed in `AGENT_PROVIDERS`;
- `crates/reviewq-git-hosting/src/gitlab/`, listed in `GIT_HOSTING_PROVIDERS`;
- `crates/reviewq-issue-trackers/src/jira/`, listed in `ISSUE_TRACKER_PROVIDERS`.

An agent's folder also holds its release files: Codex's plugin and skill under `plugin/` and `skills/`, Claude Code's plugin under `plugin/`. Core knows each kind only through its contract in `crates/reviewq-core/src/providers/`.

## Where SQL lives

Each feature keeps its tables in its own `tables.sql` beside its code, such as `crates/reviewq-core/src/reports/tables.sql`, and writes its queries in its own files. The store's own tables are in `crates/reviewq-store/src/schema.sql`. An agent keeps its own tables in `schema.sql` in its folder, such as `crates/reviewq-agents/src/providers/codex/schema.sql`, listed in its registration's `schema_steps`. The tables and how they relate are in [persistence](specs/persistence.md).

## Browser source

`web/src/main.tsx` starts the app. `web/src/app/` holds the shell, navigation and the queue views. `web/src/api/` holds the client, the live event stream and one module per API area; `web/src/api/generated/` holds the type modules `make types` writes, one per protocol area, which nobody edits by hand. `web/src/features/` holds one folder per feature (`review`, `launch`, `settings`, `tickets`, `notifications`), and `web/src/components/`, `web/src/hooks/` and `web/src/lib/` hold what several features share. `web/tests/browser/` holds the Playwright checks. The [web rules](../web/AGENTS.md) and the [React and TypeScript conventions](react-typescript-conventions.md) say where a new file goes.

## Names

Use these words in code, tables, texts and documents. Do not coin another.

| Word | Means |
| --- | --- |
| agent | a coding agent ReviewQ launches or links: Codex or Claude Code (`AgentProvider`, `AgentSessionId`) |
| the agent's home | the folder an agent keeps its own settings and transcripts in |
| data directory | ReviewQ's own folder for its database and runtime files (`--data-dir`) |
| Git hosting provider | where merge requests live: GitLab (`GitHostingProvider`) |
| issue tracker | where tickets live: Jira (`IssueTrackerProvider`) |
| session | an agent conversation ReviewQ registered, with its `SessionState` |
| presence, polling | how ReviewQ learns that a Claude Code session is alive and what it holds |
| plugin | the files an agent loads to reach ReviewQ |
| transcript | an agent's own record of a conversation |
| report | a review's findings and sections, in a draft state and then published versions |
| reminder | the saved findings given back to a lead after its context is compacted |
| stop check | the check that a lead does not end its turn with its review open |
| readiness | whether a session can take a launch or a message |
| launch queue | launches waiting to start, with their pending and retry states |
| circuit breaker | the pause after repeated launch failures |
| start socket | the systemd socket that starts ReviewQ from the browser's Start button |
| schema steps | each owner's ordered list of table changes, recorded by owner and step number |

Two words are not used. Never call what belongs to an agent "native": say "the agent's". Never call ReviewQ's folder or an agent's folder a "profile": say "data directory" and the agent's "home". A browser's, a terminal's or Codex's own profile keeps its word. The command `reviewq start-door` and the unit texts keep their names.

## Installed files

The data directory, `~/.local/share/reviewq` by default, holds `reviewq.sqlite3`, the active bundle under `releases/`, its `current` link and any old-only fingerprinted files for the preceding web build under `previous-assets/`. The config folder `~/.config/reviewq` holds the startup options in `runtime.json` and the private `bridge.json` descriptor; the user units are in `~/.config/systemd/user`. Live preferences and credentials are kept in SQLite. The state folder `~/.local/state/reviewq` holds the install lock, the install record and journal, and bounded diagnostics. Each agent keeps its own transcripts in its home. An uninstall removes the installed entries one by one and keeps the review data. [Exact paths, defaults and ownership](specs/operations.md) · [Tables](specs/persistence.md)
