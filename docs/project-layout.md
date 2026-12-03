# ReviewQ project layout

The repository contains a Rust workspace, a Vite browser app and their checks. The layout below assigns each planned file to its first production use and its subsequent owner. SLICE implements a narrow working review inside these same paths. The full feature owner takes that implementation forward. Create a module when its first consumer lands. [Task graph and integration ownership](plans/roadmap.md)

## Existing scaffold

| Path | Scope |
| --- | --- |
| `AGENTS.md`, `crates/AGENTS.md`, `web/AGENTS.md` | Repository rules, Rust import policy, browser ownership and interaction requirements |
| `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `rustfmt.toml`, `.cargo/`, `.config/nextest.toml`, `.mbx.toml` | Pinned workspace, per-checkout build configuration, cache and test scheduling |
| `Makefile`, `deny.toml`, `tools/check-claude-tools.mjs` | Root check commands, the crates permitted to use SQLite, the MCP library, the HTTP server and client, and the file watcher, and the Claude plugin tools held to one valid draft 2020-12 schema each, the one the model, the service and `/mcp` share, and their draft 7 fallback to schemars' own draft 7 output |
| `crates/reviewq-*/`, `crates/reviewq/` | Six libraries and the binary package. Each has its own Cargo manifest. The binary owns the existing CLI/version entry. |
| `web/package.json`, `web/pnpm-lock.yaml`, `web/pnpm-workspace.yaml`, `web/tsconfig.json` | One browser dependency graph, frozen install and strict TS build |
| `web/{vite.config,playwright.config,dependency-cruiser,eslint.config}.mjs`, `web/knip.json`, `web/.prettierrc.json` | Dev/build, browser test, import boundaries, lint, unused reachability and formatting |
| `web/index.html`, `web/src/main.tsx`, `web/src/app/App.tsx`, `web/tests/` | Browser entry, application shell and initial browser checks |

The integration writer changes workspace/member manifests, locks, shared module roots, command registries, route assembly and application composition on the current integration revision. Each leaf owner supplies concrete symbols, dependency features, auth/limits, first caller and focused check. Build and review the leaf with its registrations in an existing writer checkout. Merge them together. The downstream owner starts from the accepted revision and regenerates shared outputs from that tree when needed. [Integration procedure](plans/roadmap.md) · [Build tools](../Makefile)

## Rust source

Each package is directly under `crates/` in a directory that matches its package name. Each library has a `src/lib.rs` controlled by the integration writer for public exports. The allowed first-party dependency direction is exact.

| Package | Allowed direct workspace dependencies | Main files and ownership |
| --- | --- | --- |
| `reviewq-protocol` | `reviewq-utils` | `src/{ids,reply,events,labelled,message_text,timestamp}.rs`, `src/bin/export-schema.rs` (CONTRACT). Named DTO leaves in `src/api/`: `queue,sessions,changes,transcripts` start with CONTRACT/SLICE, then QUEUE/HOST/SOURCES/HISTORY; `notifications,settings,actions,reports,followups,decisions,launch,tickets,system` belong to their feature owner. `src/tools/` holds the tools agents call. External Serde/Schemars imports are local to this boundary. |
| `reviewq-core` | `reviewq-platform`, `reviewq-protocol`, `reviewq-store`, `reviewq-utils` | `src/{access,events}.rs` (CONTRACT). `sessions,queue,notifications` start with STORE; `sessions,transcripts,sources,queue` deliver the first slice then the named full feature. `settings.rs` (PREFS). `src/workflow/{actions,reports,report_evidence,followups}.rs` (ACTION, REPORT, FOLLOW). Application-owned inputs/ports define the atomic or provider work each use case needs. `src/changes/` holds the changes engine (files, patches, source windows, search, discussions, notes and approvals), which asks the Git host through the contract's change reads. `src/lib.rs` holds `Core`, which opens the store with every owner's schema steps; `src/sqlite/` implements the typed feature ports in SQL, with their schema in `src/sqlite/schema/`. |
| `reviewq-store` | `reviewq-utils` | `src/{database,schema,events,cache,search_index,files}.rs` and the store's own `src/schema.sql` (STORE): the database file, its reader and writer, schema steps per owner, the change journal and topics, side caches and the transcript search index. It names no feature. |
| `reviewq-git-hosting` | `reviewq-core`, `reviewq-protocol`, `reviewq-utils` | `src/gitlab.rs` and `src/gitlab/` (SOURCES): GitLab as a Git hosting provider, with its settings checks, merge request lists, and the GitLab calls behind the Git hosting contract's change reads. `src/lib.rs` lists the providers the build registers. |
| `reviewq-issue-trackers` | `reviewq-core`, `reviewq-protocol`, `reviewq-utils` | `src/jira.rs` and `src/jira/` (SOURCES): Jira Cloud as an issue tracker provider, with its settings checks, board and sprint catalogs, issue pages, ticket reads and the wiki markup it converts to Markdown. `src/lib.rs` lists the providers the build registers. |
| `reviewq-providers` | `reviewq-core`, `reviewq-protocol` | `src/codex/{connection,session,inputs,capacity}.rs`, `claude/{session,companion}.rs`, `terminal.rs` (HOST); `report_file.rs` (REPORT); `desktop.rs` (QUEUE). The transcript reader is `reviewq-core/src/transcripts/`, and each agent's transcript format is `reviewq-agents/src/providers/{codex,claude}/transcript/`. SLICE introduces the first Codex/GitLab/history subset. |
| `reviewq-transport` | `reviewq-core`, `reviewq-protocol` | `src/{entry,mcp}.rs` (SLICE → ENTRY), `hosts,history,changes,queue,notifications,settings` for their HTTP adapters; `src/http/{actions,reports,followups}.rs` for workflow handlers. Compose one Axum application, durable and scoped SSE, and the shared MCP endpoint. |
| `reviewq` | `reviewq-core`, `reviewq-git-hosting`, `reviewq-issue-trackers`, `reviewq-protocol`, `reviewq-store`, `reviewq-providers`, `reviewq-transport` | `src/main.rs` bootstrap/composition (integration writer). The foreground composition root opens STORE with a validated domain path and resolves configured project identities before constructing provider adapters. `src/{cli,native_client}.rs` (SLICE → ENTRY). `src/cli/action.rs` (ACTION) and `src/cli/report.rs` (REPORT) supply early installed-helper subcommands and their exact native wire requests; the integration writer wires their dispatch. `src/{install,service}.rs` (PACK). Actual CLI, native host plugins, local instance/process control and activation. |

Business rules stay in their named domain/use-case modules. A new presentation or remote DTO can map onto an existing use case without a forwarding module in every crate. A shared `rusqlite::Connection` never escapes the store adapter. [Dependency bans](../deny.toml) · [Rust conventions](rust-conventions.md)

## Browser source

```text
web/src/
├── main.tsx                                  SLICE → SHELL · production entry
├── app/
│   ├── App.tsx, selection.ts                 SHELL · navigation and confirmed selection
│   └── views/{QueueView,RunsView,AttentionView}.tsx    QUEUEUI
├── api/
│   ├── client.ts, events.ts                  SHELL · auth, scoped requests and global SSE
│   ├── generated/                            CONTRACT · type modules written by `make types`
│   └── <resource>.ts                         feature owner · typed operations near first use
├── features/
│   ├── queue/{queue-rows.ts,BulkLaunch.tsx}   QUEUEUI · row models, selection and launch
│   ├── Archive.tsx, Notifications.tsx        QUEUEUI
│   ├── Tickets.tsx                           REVIEWUI · reusable ticket panel
│   ├── SettingsPane.tsx                      PREFUI
│   └── review/
│       ├── ReviewDrawer.tsx, DiscussionThread.tsx, Findings.tsx, Followups.tsx   REVIEWUI
│       ├── changes/{Changes.tsx,patch-document.ts}     REVIEWUI · stable code and anchors
│       ├── AgentPanel.tsx, Composer.tsx                CHATUI
│       └── transcript/{Transcript.tsx,useHistory.ts,history-window.ts}           CHATUI
├── components/                               reusable JSX and shared rich-content controls
├── hooks/useScrollPosition.ts                shared reading anchor lifecycle
├── lib/view-preferences.ts                   shared plain logic and versioned preferences
└── styles/{base,tokens}.css                   SHELL · common layout and tokens
```

The first review owns the initial Changes, transcript, composer and drawer files, with the ownership transitions shown above at its gate. The shell composes features, including sharing Tickets and passing Agent/Composer into the drawer. Feature folders do not import another feature. Shared API never imports presentation. Feature-specific behavior and styles stay with their consumer. Generated TS declarations and runtime predicates both come from the Rust schema. [Browser conventions](react-typescript-conventions.md) · [Web import checker](../web/dependency-cruiser.mjs) · [Browser plans](plans/05-browser/shell.md)

## Contracts, host assets and evidence

| Path | Writer and role |
| --- | --- |
| `web/src/api/generated/` | CONTRACT. `make types` writes the schema to `target/schema/api.schema.json` with `export-schema`, the browser types from it with `json2ts`, and `export-schema --browser-modules` splits them into one module per protocol area (`queue.ts`, `reports/table.ts`, …) with type imports between them; `make types-check` compares a fresh set without touching the checkout, so a changed, missing or extra module fails it. Regenerate whenever a registered type changes. |
| `hosts/claude/plugin/hooks/{tool-schema.js,tool-schema/}` | CONTRACT. `make contracts` writes the Claude plugin's tool modules with `export-schema` and checks them with `tools/check-claude-tools.mjs`; `make contracts-check`, run by `make check`, compares fresh copies. Regenerate whenever a tool's input or description changes. |
| `hosts/codex/skills/reviewq/{SKILL.md,agents/openai.yaml}`, `hosts/codex/marketplace/`, `crates/reviewq-agents/assets/skills/reviewq-manage/SKILL.md` | SLICE → HOST. Explicit in-terminal registration, the Codex plugin's local marketplace and the one source of the management skill, which PACK copies into both plugins. |
| `hosts/claude/.claude-plugin/marketplace.json`, `hosts/claude/plugin/.claude-plugin/plugin.json`, `hosts/claude/plugin/hooks/{hooks.json,register.jsx,tools.js}` | HOST owns the installable Claude integration. The host loads its own component against its API; it does not import the React browser bundle. |
| `crates/reviewq-core/tests/fixtures/` | FIXTURE's known output. |
| `tools/package/{assemble,files,hosts}.mjs` | PACK's deterministic release assembly. `hosts.mjs` stages both hosts' plugins, copies the one management skill into each and stamps their versions. |
| `install.sh`, `tools/package/with-tools.sh`, `.github/workflows/release.yml` | PACK's delivery. `install.sh` gets one bundle, from a release or by building a branch, and hands it to that bundle's `reviewq install`. `with-tools.sh` runs a command with the Rust, Node and pnpm this checkout pins, fetching what the machine lacks, for the installer's source build and the release workflow alike. The workflow publishes `make release-assets` on a pushed version tag. |
| `.github/workflows/ci.yml` | Runs `make check` on every push to `main` and every pull request, for the README's CI badge. |
| `README.md`, `docs/guide.md`, `docs/development.md` | What a person reads first: the product page, the beginner guide, and the page for people changing ReviewQ. |
| `LICENSE`, `NOTICE` | ReviewQ's own licence and the notice a copy carries. `make release-assets` puts both in the release archive. |
| `web/tests/browser/`, `crates/reviewq/tests/` | Keep useful journey and service checks around actual entry points. Use disposable profiles and bounded inputs. Browser and release qualification reuse the same data. |
| `docs/specs/`, `docs/plans/` | User behavior, interfaces and ownership, then one implementation brief per roadmap ID. |
| `target/`, `web/dist/` | Compiled binaries and production browser assets. Release bundle includes the matching executable, web assets and host integrations. |

## Installed files

The data root holds `reviewq.sqlite3`, the active bundle under `releases/`, its `current` link and any old-only fingerprinted files for the preceding web build under `previous-assets/`. The XDG config root holds machine-local startup options in `reviewq/runtime.json`, the private `reviewq/bridge.json` descriptor and the managed user unit. Live preferences and credentials are committed through SQLite. The state root holds profile/activation locks, recoverable install journal, verified backups and bounded diagnostics. OS user credentials protect these data. Each host keeps its own transcripts and conversations. An uninstall removes owned installation entries individually and preserves private review data. [Exact paths, defaults and ownership](specs/operations.md) · [SQLite schema](specs/persistence.md)
