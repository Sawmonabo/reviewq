# Rust rules

- Follow the [Rust conventions](../docs/rust-conventions.md) for file organization, types and visibility.
- The workspace has ten crates, each directly in `crates/<package-name>/`, named `reviewq-<purpose>` in kebab-case and imported in snake_case (`reviewq_core` for `reviewq-core`). The package `reviewq-cli` builds the program `reviewq`. Every crate's manifest keeps `[lints] workspace = true`.
- A crate's manifest lists only the crates of ours it may use:

  | Crate | May use |
  | --- | --- |
  | `reviewq-utils` | none of ours |
  | `reviewq-platform`, `reviewq-store`, `reviewq-protocol` | `reviewq-utils` |
  | `reviewq-core` | `reviewq-store`, `reviewq-protocol`, `reviewq-platform`, `reviewq-utils` |
  | `reviewq-agents` | `reviewq-core`, `reviewq-protocol`, `reviewq-platform`, `reviewq-utils` |
  | `reviewq-git-hosting`, `reviewq-issue-trackers` | `reviewq-core`, `reviewq-protocol`, `reviewq-utils` |
  | `reviewq-daemon` | every crate except `reviewq-cli` |
  | `reviewq-cli` | every crate |

- Core never uses a provider crate, the daemon or the CLI; it knows only the provider contracts in `reviewq-core/src/providers/`. The three provider crates never use each other, except that the agents crate's tests use the other two. The daemon builds the providers at start-up and hands them to core.
- `deny.toml` limits who uses SQLite (store, core, agents), the MCP library (agents), the HTTP server (daemon, CLI), the HTTP client (core, CLI) and the file watcher (core); run `make deny` after a manifest change.
- Each provider is a private module with its file and folder in its kind's crate: `reviewq-agents/src/providers/<name>`, `reviewq-git-hosting/src/<name>`, `reviewq-issue-trackers/src/<name>`. Outside that file and folder its name appears only on its `mod` line and in its one line of `AGENT_PROVIDERS`, `GIT_HOSTING_PROVIDERS` or `ISSUE_TRACKER_PROVIDERS`. No other file, folder, type, table, column, route, enum variant or branch is named for a provider. `make check` refuses the contents (`make provider-names`); review checks file names.
- The store knows no feature. It opens the database, hands out transactions, runs schema steps and wakes subscribers. It names no feature's table.
- Each feature in `reviewq-core/src/<feature>/`, and each agent provider, owns its tables and writes its own queries, private to it. It never writes another owner's table; it calls that owner's function inside the same transaction. It reads only the tables, views and columns another owner publishes, which that owner's schema step names in a comment at its top.
- Each owner hands the store an ordered list of schema steps. A step that has shipped is never edited; a table change is a new step at the end of that owner's list.
- A state list is one enum named `…State`, beside the record it describes. Its text form is defined once on the enum, and the column and the API both use it. Each move is a named function whose update applies only while the row is still in the state the move starts from, and that checks one row changed. A query takes state names from the enum, never typed into the SQL. Where a move depends on several facts, one function decides the next state.
- A value list or ID that the API, a live-update event or a tool reply carries is defined once in `reviewq-protocol`. One that nothing outside its feature sees is defined in the feature.
- Run network and provider calls outside SQLite write transactions.
- A thing goes in the file that uses it; a file is named for what it holds, never `types.rs`, `utils.rs`, `helpers.rs`, `common.rs` or another kind of thing (one `error.rs` per crate and `tests.rs` are the exceptions).
- Order every file: imports; `mod` lines; constants and statics; each type with its inherent `impl` directly under it; public functions; private helpers; the test module last.
- Declare nothing in the middle of a function body. Keep a `macro_rules!` above its first use.
- Review checks the order: that each `impl` follows its type and public functions sit above private helpers.
- Apply the order to every file you touch, in the same change.
- Keep items private until a caller needs access. Add a dependency with its first use, through `[workspace.dependencies]`.
- Run `cargo check --locked -p <package>` for a focused build or `make rust-check` for the workspace. Use `make check-low` to limit Rust to one build job and one test slot during cross-stack checks.
