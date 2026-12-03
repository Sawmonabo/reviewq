.DEFAULT_GOAL := check
.NOTPARALLEL:
CARGO_DRIVER ?= cargo
BUILD_JOBS ?= 2
TEST_THREADS ?= 2
PACKAGE ?= reviewq
RELEASE_OUT ?= target/release-assets
# The browser's types: the schema and the one text json2ts writes from it stay under target/ and
# are never kept; the modules export-schema splits that text into are kept.
override SCHEMA := target/schema/api.schema.json
override TYPES_TEXT := target/schema/api.ts
override TYPES := web/src/api/generated
# The Claude plugin's tool modules, which export-schema writes.
override CLAUDE_TOOLS := hosts/claude/plugin/hooks/tool-schema
ifeq ($(CARGO_DRIVER),mbx)
# Cached build-script artifacts can be read-only when plain Cargo recompiles them.
RUST_COMMAND = CARGO_TARGET_DIR="$(or $(CARGO_TARGET_DIR),target)/mbx" mbx
else
RUST_COMMAND = $(CARGO_DRIVER)
endif
EXPORT_SCHEMA = $(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --bin export-schema -j $(BUILD_JOBS) --

.PHONY: check deny schema types types-check contracts contracts-check rust-check fmt-check lint test doc-test web-check web-build web-install web-test fmt check-low check-cached test-package package release-assets

check: deny types-check contracts-check rust-check web-check

# Which crates may use SQLite, the MCP library, the HTTP server and client, and the file watcher.
deny:
	cargo deny --log-level error check bans

# The API schema, written from the Rust API types under target/ and never kept, and the browser's
# types as one text written from it.
schema:
	@mkdir -p target/schema
	$(EXPORT_SCHEMA) $(SCHEMA)
	cd web && pnpm run types ../$(SCHEMA) ../$(TYPES_TEXT)

# Rewrite the browser's type modules from the schema; a module the schema no longer needs goes.
types: schema
	rm -rf $(TYPES)
	$(EXPORT_SCHEMA) --browser-modules $(TYPES_TEXT) $(TYPES)

# The same, written beside the schema and compared; the checkout is not touched. A changed,
# missing or extra module fails it.
types-check: schema
	rm -rf target/schema/generated
	$(EXPORT_SCHEMA) --browser-modules $(TYPES_TEXT) target/schema/generated
	diff -ru $(TYPES) target/schema/generated

# Write the Claude plugin's tool modules into a scratch folder and check them; contracts then
# replaces the checked-in modules, and contracts-check compares them.
contracts contracts-check:
	@set -eu; \
		scratch=$$(mktemp -d); trap 'find "$$scratch" -depth -delete' EXIT; \
		export_schema() { $(EXPORT_SCHEMA) "$$1"; }; \
		mkdir "$$scratch/tool-schema"; \
		export_schema --claude-tool-schema > "$$scratch/tool-schema.js"; \
		for part in reads changes; do \
			export_schema "--claude-manage-$$part" > "$$scratch/tool-schema/manage-$$part.js"; \
		done; \
		export_schema --claude-tool-fallback > "$$scratch/tool-fallback.json"; \
		node tools/check-claude-tools.mjs "$$scratch"; \
		if [ "$@" = contracts-check ]; then \
			diff -u $(CLAUDE_TOOLS).js "$$scratch/tool-schema.js"; \
			diff -ru $(CLAUDE_TOOLS) "$$scratch/tool-schema"; \
		else \
			cp "$$scratch/tool-schema.js" $(CLAUDE_TOOLS).js; \
			cp "$$scratch"/tool-schema/manage-*.js $(CLAUDE_TOOLS)/; \
		fi

rust-check: fmt-check lint test doc-test

fmt-check:
	cargo fmt --all -- --check

lint:
	$(RUST_COMMAND) clippy --locked --workspace --all-targets -j $(BUILD_JOBS) -- -D warnings

test:
	$(RUST_COMMAND) nextest run --locked --workspace --build-jobs $(BUILD_JOBS) --test-threads $(TEST_THREADS)

doc-test:
	$(RUST_COMMAND) test --locked --workspace --doc -j $(BUILD_JOBS)

web-check:
	cd web && pnpm run check

web-build:
	cd web && pnpm run build

package: web-build
	cargo build --locked --release -p reviewq -j $(BUILD_JOBS)
	node tools/package/assemble.mjs $(if $(PACKAGE_OUT),"$(PACKAGE_OUT)")

# The files of one GitHub release: the bundle as an archive, install.sh and their checksums.
# LICENSE and NOTICE travel beside the bundle folder, because the bundle check rejects any
# file its manifest does not list.
release-assets:
	@set -eu; \
		if [ -e "$(RELEASE_OUT)" ] && [ -n "$$(ls -A "$(RELEASE_OUT)")" ]; then \
			printf '%s\n' 'The release output folder is not empty' >&2; exit 1; \
		fi
	$(MAKE) package PACKAGE_OUT="$(RELEASE_OUT)/bundle"
	@set -eu; \
		cd "$(RELEASE_OUT)"; \
		set -- bundle/reviewq-*; \
		if [ $$# -ne 1 ] || [ ! -d "$$1" ]; then \
			printf '%s\n' 'Expected exactly one packaged bundle' >&2; exit 1; \
		fi; \
		name=$${1#bundle/}; \
		cp "$(CURDIR)/LICENSE" "$(CURDIR)/NOTICE" bundle/; \
		tar -C bundle --owner=0 --group=0 --numeric-owner -czf "$$name.tar.gz" "$$name" LICENSE NOTICE; \
		cp "$(CURDIR)/install.sh" install.sh; \
		find bundle -depth -delete; \
		sha256sum "$$name.tar.gz" install.sh > checksums.txt; \
		cat checksums.txt

check-low:
	$(MAKE) check BUILD_JOBS=1 TEST_THREADS=1

check-cached:
	$(MAKE) check CARGO_DRIVER=mbx

test-package:
	$(RUST_COMMAND) nextest run --locked -p $(PACKAGE) --no-tests=pass --build-jobs $(BUILD_JOBS) --test-threads $(TEST_THREADS)

fmt:
	cargo fmt --all
	cd web && pnpm exec prettier --write .

web-install:
	cd web && pnpm install --frozen-lockfile

web-test:
	cd web && pnpm run test:browser
