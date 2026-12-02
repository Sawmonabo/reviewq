.DEFAULT_GOAL := check
.NOTPARALLEL:
CARGO_DRIVER ?= cargo
BUILD_JOBS ?= 2
TEST_THREADS ?= 2
PACKAGE ?= reviewq
RELEASE_OUT ?= target/release-assets
override CONTRACT_SCHEMA := contracts/v1.schema.json
override CONTRACT_OUTPUT := web/src/api/generated
override LEDGER_CONTRACT_SCHEMA := contracts/ledger-tools.schema.json
override LEDGER_CONTRACT_EXAMPLE := fixtures/contracts/ledger-tools.json
override CLAUDE_TOOL_CONTRACT := hosts/claude/plugin/hooks/tool-schema.js
# The Claude plugin's management tool modules, which tool-schema.js imports.
override CLAUDE_TOOL_MODULES := hosts/claude/plugin/hooks/tool-schema
ifeq ($(CARGO_DRIVER),mbx)
# Cached build-script artifacts can be read-only when plain Cargo recompiles them.
RUST_COMMAND = CARGO_TARGET_DIR="$(or $(CARGO_TARGET_DIR),target)/mbx" mbx
else
RUST_COMMAND = $(CARGO_DRIVER)
endif

.PHONY: check deny rust-check fmt-check lint test doc-test web-check web-build web-install web-test fmt check-low check-cached test-package package release-assets
.PHONY: contracts contracts-check contracts-verify contracts-verify-browser

check: deny rust-check web-check contracts-check contracts-verify

contracts contracts-check:
	@set -eu; \
		if [ "$@" = contracts ]; then \
			if [ -L contracts ] || [ -L "$(CONTRACT_SCHEMA)" ] || [ -L "$(CONTRACT_OUTPUT)" ] || [ -L "$(LEDGER_CONTRACT_SCHEMA)" ] || [ -L "$(LEDGER_CONTRACT_EXAMPLE)" ] || [ -L "$(CLAUDE_TOOL_CONTRACT)" ] || [ -L "$(CLAUDE_TOOL_MODULES)" ]; then \
				printf '%s\n' 'Refusing to write symlinked contract outputs' >&2; exit 1; \
			fi; \
			mkdir -p contracts; \
			scratch=$$(mktemp -d contracts/.generate.XXXXXX); \
		else \
			unexpected_schemas=$$(find "$(dir $(CONTRACT_SCHEMA))" -maxdepth 1 -name '*.schema.json' ! -path "$(CONTRACT_SCHEMA)" ! -path "$(LEDGER_CONTRACT_SCHEMA)" -print); \
			if [ -n "$$unexpected_schemas" ]; then \
				printf 'Unexpected contract schemas\n%s\n' "$$unexpected_schemas" >&2; exit 1; \
			fi; \
			scratch=$$(mktemp -d); \
		fi; \
		trap 'find "$$scratch" -depth -delete' EXIT; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema > "$$scratch/v1.schema.json"; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema -- --ledger-tools-schema > "$$scratch/ledger-tools.schema.json"; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema -- --ledger-tools-example > "$$scratch/ledger-tools.json"; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema -- --claude-tool-schema > "$$scratch/tool-schema.js"; \
		mkdir "$$scratch/tool-schema"; \
		for part in reads changes; do \
			$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema -- "--claude-manage-$$part" > "$$scratch/tool-schema/manage-$$part.js"; \
		done; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --features schema --bin export-schema -- --claude-tool-fallback > "$$scratch/tool-fallback.json"; \
		node tools/check-claude-tools.mjs "$$scratch"; \
		node web/tools/generate-contracts.mjs --schema "$$scratch/v1.schema.json" --out "$$scratch/generated"; \
		if [ "$@" = contracts-check ]; then \
			diff -u "$(CONTRACT_SCHEMA)" "$$scratch/v1.schema.json"; \
			diff -u "$(LEDGER_CONTRACT_SCHEMA)" "$$scratch/ledger-tools.schema.json"; \
			diff -u "$(LEDGER_CONTRACT_EXAMPLE)" "$$scratch/ledger-tools.json"; \
			diff -u "$(CLAUDE_TOOL_CONTRACT)" "$$scratch/tool-schema.js"; \
			diff -ru "$(CLAUDE_TOOL_MODULES)" "$$scratch/tool-schema"; \
			diff -ru "$(CONTRACT_OUTPUT)" "$$scratch/generated"; \
		else \
			mkdir -p "$(dir $(CONTRACT_OUTPUT))"; \
			if [ -d "$(CONTRACT_OUTPUT)" ]; then \
				mv -T -- "$(CONTRACT_OUTPUT)" "$$scratch/previous-generated"; \
			fi; \
			if mv -T -- "$$scratch/generated" "$(CONTRACT_OUTPUT)"; then \
				if mv -T -- "$$scratch/v1.schema.json" "$(CONTRACT_SCHEMA)"; then \
					mv -T -- "$$scratch/ledger-tools.schema.json" "$(LEDGER_CONTRACT_SCHEMA)"; \
					mv -T -- "$$scratch/ledger-tools.json" "$(LEDGER_CONTRACT_EXAMPLE)"; \
					mv -T -- "$$scratch/tool-schema.js" "$(CLAUDE_TOOL_CONTRACT)"; \
					mkdir -p "$(CLAUDE_TOOL_MODULES)"; \
					for part in reads changes; do \
						mv -T -- "$$scratch/tool-schema/manage-$$part.js" "$(CLAUDE_TOOL_MODULES)/manage-$$part.js"; \
					done; \
					exit 0; \
				fi; \
				mv -T -- "$(CONTRACT_OUTPUT)" "$$scratch/generated"; \
			fi; \
			if [ -d "$$scratch/previous-generated" ]; then \
				mv -T -- "$$scratch/previous-generated" "$(CONTRACT_OUTPUT)"; \
			fi; \
			exit 1; \
		fi

contracts-verify contracts-verify-browser:
	@set -eu; \
		scratch=$$(mktemp -d); trap 'find "$$scratch" -depth -delete' EXIT; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --example delivery-receipt > "$$scratch/receipt.ndjson"; \
		$(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --example first-review-contracts -- "$$scratch/fixtures"; \
		node web/tools/contracts/verify.mjs "$$scratch" $(if $(filter contracts-verify-browser,$@),--browser)

# Which crates may use SQLite, the MCP library, the HTTP server and client, and the file watcher.
deny:
	cargo deny --log-level error check bans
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
