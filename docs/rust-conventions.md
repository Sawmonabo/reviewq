# Rust conventions

Use the workspace's pinned Rust 1.100.0 toolchain, Edition 2024, resolver 3 and checked-in Cargo.lock. Each package inherits the workspace package settings and lints. Add a dependency in the package that first uses it. The full product ships one executable. [Workspace](../Cargo.toml) · [Rust rules](../crates/AGENTS.md) · [Dependency decisions](dependency-decisions.md)

## Workspace package names

Put each package directly in `crates/<package-name>/`. Use kebab-case for library package names, with the `reviewq-` prefix and hyphens between words. For example, `crates/reviewq-store/` contains package `reviewq-store`, which Rust imports as `reviewq_store`. `reviewq-cli` builds the program `reviewq`: its binary target is named `reviewq`.

Matching names makes it easy to find a package's source from a command like `cargo check -p reviewq-store`. Cargo lists workspace members by path and defaults a new package's name to its directory name. It replaces hyphens with underscores for default library target names and uses the package name for the binary defined by `src/main.rs`. [Cargo workspaces](https://doc.rust-lang.org/cargo/reference/workspaces.html#the-members-and-exclude-fields) · [Cargo new](https://doc.rust-lang.org/cargo/commands/cargo-new.html) · [Cargo targets](https://doc.rust-lang.org/cargo/reference/cargo-targets.html)

## Put code with its owner

What each crate holds is in the [project layout](project-layout.md#crates), and which crates may use which is in the [crate table](../crates/AGENTS.md), the one copy of that rule.

Start in the file that owns the behavior. A single operation may need only a new function. Keep field mapping at the boundary where meanings differ. A SQL row, an agent's JSON payload and a public HTTP response can each change independently. For a shared rule or identity, use one definition. Trace the route, provider, use case and all callers before changing its meaning.

## Names and visibility

- Use `snake_case` files, modules, functions, fields and variables, `UpperCamelCase` types, traits and enum variants, and `SCREAMING_SNAKE_CASE` constants. Examples include `session_state.rs`, `RunId`, `AgentProvider` and `MAX_PAGE_BYTES`. For a module with children, use `transcripts.rs` and `transcripts/page.rs`.
- Keep definitions and fields private. Widen to `pub(super)`, `pub(crate)` or a deliberate public operation as its callers require. Re-export the stable entry from the owning library when it avoids exposing private layout. Give public behavior a short description of preconditions, outcomes and relevant failures.
- Put a type beside the operation that enforces it. A newtype distinguishes otherwise interchangeable values. A private-field struct and checked constructor enforce an invariant. An enum gives closed states and outcomes exhaustive matches. `reviewq-utils` holds small helpers that know nothing of reviews. Nothing in it knows a feature or a provider, and a helper moves there only once two or more identical copies of it exist. Its files are named for what they hold. No file in any crate is named for a kind of thing (see "File order").
- Return concrete types by default. Put a small trait with the consumer when real providers need to satisfy it. Core owns the transcript contract; agent providers implement it. Use a bounded result or stream for large data. Borrow for immediate reads and pass owned values into retained work. A runtime-selected provider may use a trait object with a compatible interface.
- Delete what a change makes unused in the same change. No `#[allow(dead_code)]`; an item that waits for its caller in a later change carries `#[expect(dead_code, reason = "…")]`, which the compiler rejects once the caller exists.

These naming conventions follow the [Rust API guidelines](https://rust-lang.github.io/api-guidelines/naming.html). Visibility and re-exports follow [Rust module privacy](https://doc.rust-lang.org/reference/visibility-and-privacy.html).

## File order

**Where a thing goes.** A thing goes in the file that uses it. When a second file needs it, it moves to the file that owns the concept; when two features need it, it moves down a crate. No file is named for a kind of thing: not `types.rs`, `values.rs`, `consts.rs`, `enums.rs`, `models.rs`, `utils.rs`, `helpers.rs`, `common.rs` or `misc.rs`. The exceptions are one `error.rs` per crate and a `tests.rs` beside a file whose test module is long. A search index is named for what it indexes, not `index.rs`.

**File order.** Every file uses the same order: imports; `mod` lines; constants and statics; each type with its inherent `impl` directly under it; public functions; private helpers (a helper may sit directly under its only caller); the test module last. A file's main type comes first among its types. Nothing is declared in the middle of a function body. A type derived from a constant sits below that constant.

**Checked by.** `make check` refuses a file or folder named for a kind of thing (`make file-names`). Review checks the order. `clippy.toml` holds the item groupings for Clippy's `arbitrary_source_item_ordering` lint.

**Watch for.** A `macro_rules!` stays above its first use, because a macro exists only below its definition. Import sorting stays as `rustfmt` leaves it.

**When.** Apply the order to a file whenever a change touches it, moved or rebuilt.

For a report submission, core accepts a checked run and typed request, asks the store to commit or return the previous receipt, and calls the provider after commit. An uncertain external outcome keeps its original submission ID. Callers can reconcile that receipt after restart. Keep raw provider errors inside their provider and expose the actionable cause and captured identity without leaking private content. The daemon's route maps the typed outcome to each client's documented status. [Data contracts](specs/data-contracts.md)

## Checks

From the repository root, run `cargo check --locked -p <package>` while editing, `make test-package PACKAGE=<package>` for its tests, and `make deny` after a manifest change. `make rust-check` runs rustfmt, Clippy on all targets with warnings denied, nextest and separate doctests. `make check` runs `make deny`, `make types-check`, `make rust-check` and `make web-check`. `make check-low` uses one Rust compiler job and one nextest slot. `make check-cached` uses mbx for supported build steps in its separate target directory. [Make targets](../Makefile) · [nextest settings](../.config/nextest.toml)

All workspace packages forbid unsafe first-party Rust and warn on unreachable public items. `deny.toml` keeps the SQLite driver in store, core and agents. Public APIs can still be unused across the product. Review their real consumers, transaction boundaries, cancellation, error contracts and declaration order. Reuse existing checks and test data. Each parameterized case counts toward the [repository's test ceiling](../AGENTS.md).
