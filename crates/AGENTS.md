# Rust rules

- Follow the [Rust conventions](../docs/rust-conventions.md) for file organization, types and visibility.
- Put each workspace package directly in `crates/<package-name>/`. Name libraries `reviewq-<purpose>` in kebab-case, with hyphens between words. Use snake_case for library imports, such as `reviewq_store` for `reviewq-store`.
- Keep the `reviewq` executable in `crates/reviewq-cli/` (package `reviewq-cli`).
- Put wire types in `reviewq-protocol`, and business rules and shared use cases in `reviewq-core`.
- Put the SQLite engine in `reviewq-store` and feature SQL in `reviewq-core`, agent integrations, the agent tools and the MCP server in `reviewq-agents`, Git hosting and issue tracker integrations in `reviewq-git-hosting` and `reviewq-issue-trackers`, and HTTP adapters in `reviewq-daemon`. Wire adapters in the `reviewq` binary.
- Run network and provider calls outside SQLite write transactions.
- Keep items private until a caller needs access. Add dependencies with their first use. Follow the [dependency bans](../deny.toml) and run `make deny` after manifest changes.
- Run `cargo check --locked -p <package>` for a focused build or `make rust-check` for the workspace. Use `make check-low` to limit Rust to one build job and one test slot during cross-stack checks.
