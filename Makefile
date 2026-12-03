.DEFAULT_GOAL := check
.NOTPARALLEL:
CARGO_DRIVER ?= cargo
# Empty means Cargo's job count from .cargo/config.toml and nextest's thread count from
# .config/nextest.toml. Set either one to override it for a run.
BUILD_JOBS ?=
TEST_THREADS ?=
PACKAGE ?= reviewq-core
RELEASE_OUT ?= target/release-assets
# dev-backend: the development data directory (an absolute path), the port, and VALIDATION=1.
DATA_DIR ?=
PORT ?= 8790
VALIDATION ?=
# The browser's types: the schema and the one text json2ts writes from it stay under target/ and
# are never kept; the modules export-schema splits that text into are kept.
override SCHEMA := target/schema/api.schema.json
override TYPES_TEXT := target/schema/api.ts
override TYPES := web/src/api/generated
ifeq ($(CARGO_DRIVER),mbx)
# Cached build-script artifacts can be read-only when plain Cargo recompiles them.
RUST_COMMAND = CARGO_TARGET_DIR="$(or $(CARGO_TARGET_DIR),target)/mbx" mbx
else
RUST_COMMAND = $(CARGO_DRIVER)
endif
EXPORT_SCHEMA = $(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --bin export-schema $(if $(BUILD_JOBS),-j $(BUILD_JOBS)) --

.PHONY: check provider-names file-names deny schema types types-check rust-check fmt-check lint test doc-test
.PHONY: web-check web-build web-install web-test dev-backend fmt check-low check-cached test-package package release-assets
.PHONY: markdown-cuts

check: file-names provider-names deny types-check rust-check web-check

# A provider's name under crates/ appears only in its own folder, on its `mod` line in its kind's
# list file and in that file's one line of the list. rg's 2 is an error; grep exits 1 when no
# other line is left, which is the pass, and 0 (a hit) and 2 (an error) fail.
provider-names:
	@lists='^crates/(reviewq-agents/src/providers|reviewq-git-hosting/src/lib|reviewq-issue-trackers/src/lib)\.rs:[0-9]+:'; \
	hits=$$(rg --ignore-case --line-number 'codex|claude|gitlab|jira' crates \
		--glob '!crates/reviewq-agents/src/providers/{codex,claude}{.rs,/**}' \
		--glob '!crates/reviewq-git-hosting/src/{gitlab.rs,gitlab/**}' \
		--glob '!crates/reviewq-issue-trackers/src/{jira.rs,jira/**}'); \
	[ $$? -le 1 ] || { printf '%s\n' 'rg failed.' >&2; exit 1; }; \
	printf '%s\n' "$$hits" | grep --extended-regexp --invert-match -e '^$$' \
		-e "$${lists}mod [a-z_]+;$$" \
		-e "$${lists}pub const [A-Z_]+_PROVIDERS: &\[[A-Za-z]+\] = &\[[a-z_]+::REGISTRATION(, [a-z_]+::REGISTRATION)*\];$$" \
		-e "$${lists} +[a-z_]+::REGISTRATION,$$"; \
	[ $$? -eq 1 ] || { printf '%s\n' 'A provider name appears outside its own folder, or grep failed.' >&2; exit 1; }

# No Rust file or folder is named for a kind of thing (AGENTS.md).
file-names:
	@rg --files crates \
		--glob '**/{types,values,consts,constants,enums,models,util,utils,helper,helpers,common,misc}.rs' \
		--glob '**/{types,values,consts,constants,enums,models,util,utils,helper,helpers,common,misc}/**'; \
	[ $$? -eq 1 ] || { printf '%s\n' 'Name the file or folder listed above for what it holds, or rg failed.' >&2; exit 1; }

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

rust-check: fmt-check lint test doc-test

fmt-check:
	cargo fmt --all -- --check

lint:
	$(RUST_COMMAND) clippy --locked --workspace --all-targets $(if $(BUILD_JOBS),-j $(BUILD_JOBS)) -- -D warnings

test:
	$(RUST_COMMAND) nextest run --locked --workspace $(if $(BUILD_JOBS),--build-jobs $(BUILD_JOBS)) $(if $(TEST_THREADS),--test-threads $(TEST_THREADS))

doc-test:
	$(RUST_COMMAND) test --locked --workspace --doc $(if $(BUILD_JOBS),-j $(BUILD_JOBS))

# The browser checks, then the Claude Code plugin's scripts under the same ESLint, run from the
# repository root because ESLint reads only files under the folder it runs from.
web-check:
	cd web && pnpm run check
	web/node_modules/.bin/eslint --config web/eslint.plugins.config.mjs crates/reviewq-agents/src/providers/claude/plugin

web-build:
	cd web && pnpm run build

# This checkout's own service on a development data directory, for the Vite dev server to reach.
# It refuses any folder that is or could be the installed ReviewQ's. VALIDATION=1 starts the
# validation service instead.
dev-backend: web-build
	@set -eu; \
		case "$(DATA_DIR)" in /*) ;; *) printf '%s\n' 'Use an absolute path for the development data directory.' >&2; exit 1 ;; esac; \
		dir=$$(realpath -m -- "$(DATA_DIR)"); \
		web=$$(realpath -- web); \
		data=$${XDG_DATA_HOME:-}; case "$$data" in /*) ;; *) data="$$HOME/.local/share" ;; esac; \
		installed=$$(realpath -m -- "$$data/reviewq"); \
		case "$$dir/" in "$$web"/*) printf '%s\n' 'Put the development data directory outside the web source directory.' >&2; exit 1 ;; esac; \
		case "$$dir/" in "$$installed"/*) printf '%s\n' 'Use a data directory separate from the installed ReviewQ data directory.' >&2; exit 1 ;; esac; \
		if [ -e "$$dir/current" ] || [ -e "$$dir/releases" ]; then \
			printf '%s\n' 'Use a separate data directory for development, outside the installed release.' >&2; exit 1; \
		fi; \
		if [ -e "$$dir/service.json" ]; then \
			printf '%s\n' 'The data directory already has a service descriptor. Stop its existing service first.' >&2; exit 1; \
		fi; \
		if [ -n "$(VALIDATION)" ]; then \
			$(RUST_COMMAND) run --locked -p reviewq-cli -- serve --validation --runtime-root "$$dir" --web web/dist --port $(PORT); \
		else \
			$(RUST_COMMAND) run --locked -p reviewq-cli -- --data-dir "$$dir" serve --web web/dist --port $(PORT); \
		fi

# Check that the tree is clean, build the web files and the program, then let the program write
# the release folder: the program, the web files, the files compiled into it at their installed
# paths, and the file list. Git and the ELF loader belong to the build machine, so their checks
# stay here.
package:
	@set -eu; \
		[ -z "$$(git status --porcelain)" ] || { printf '%s\n' 'Package an exact committed source tree.' >&2; exit 1; }; \
		source=$$(git rev-parse HEAD); \
		$(MAKE) --no-print-directory web-build; \
		cargo build --locked --release -p reviewq-cli $(if $(BUILD_JOBS),-j $(BUILD_JOBS)); \
		metadata=$$(cargo metadata --locked --format-version 1 --no-deps); \
		target=$$(printf '%s\n' "$$metadata" | sed -n 's/.*"target_directory":"\([^"]*\)".*/\1/p'); \
		[ -n "$$target" ] || { printf '%s\n' 'Cargo did not report its target folder.' >&2; exit 1; }; \
		out="$(or $(PACKAGE_OUT),$$target/package)"; \
		before=$$(ls -A "$$out" 2>/dev/null || :); \
		elf=$$(readelf --wide --program-headers "$$target/release/reviewq"); \
		loader=$$(printf '%s\n' "$$elf" | sed -n 's/.*Requesting program interpreter: \([^]][^]]*\)\].*/\1/p'); \
		if [ -n "$$loader" ]; then platform="Platform loader $$loader"; \
		else platform='Static executable (no ELF interpreter)'; fi; \
		"$$target/release/reviewq" internal build-release --web web/dist --source "$$source" "$$out" | { \
			held=; finished=; \
			while IFS= read -r line; do \
				case "$$line" in \
				'Bundle SHA-256 '*) \
					if [ -n "$$(git status --porcelain)" ] || [ "$$source" != "$$(git rev-parse HEAD)" ]; then \
						parent=$$(realpath -- "$$out"); \
						case "$$held" in "$$parent"/reviewq-?*) \
							printf '%s\n' "$$before" | grep -qxF -- "$${held##*/}" || rm -rf -- "$$held" ;; \
						esac; \
						printf '%s\n' 'Source changed while packaging.' >&2; exit 1; \
					fi; \
					printf '%s\n' "$$platform" "$$held" "$$line"; held=; finished=1 ;; \
				/*) [ -z "$$held" ] || printf '%s\n' "$$held"; held=$$line ;; \
				*) [ -z "$$held" ] || printf '%s\n' "$$held"; held=; printf '%s\n' "$$line" ;; \
				esac; \
			done; \
			[ -z "$$held" ] || printf '%s\n' "$$held"; \
			[ -n "$$finished" ]; \
		}

# The files of one GitHub release: the bundle as an archive, install.sh and their checksums.
# LICENSE and NOTICE travel beside the bundle folder, because the bundle check rejects any
# file its manifest does not list.
release-assets:
	@set -eu; \
		if [ -e "$(RELEASE_OUT)" ] && [ -n "$$(ls -A "$(RELEASE_OUT)")" ]; then \
			printf '%s\n' 'The release output folder is not empty.' >&2; exit 1; \
		fi
	$(MAKE) package PACKAGE_OUT="$(RELEASE_OUT)/bundle"
	@set -eu; \
		cd "$(RELEASE_OUT)"; \
		set -- bundle/reviewq-*; \
		if [ $$# -ne 1 ] || [ ! -d "$$1" ]; then \
			printf '%s\n' 'Expected exactly one packaged bundle.' >&2; exit 1; \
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
	$(RUST_COMMAND) nextest run --locked -p $(PACKAGE) --no-tests=pass $(if $(BUILD_JOBS),--build-jobs $(BUILD_JOBS)) $(if $(TEST_THREADS),--test-threads $(TEST_THREADS))

fmt:
	cargo fmt --all
	cd web && pnpm exec prettier --write .

web-install:
	cd web && pnpm install --frozen-lockfile

web-test:
	cd web && pnpm run test:browser

# The two build gates of the windows a long text is cut into: the project's fragments, cut by the
# service's cutter and read by the page's parser and the reader's check. Needs `make web-install`.
markdown-cuts:
	node scripts/markdown-cuts-cases.mjs crates/reviewq-core/tests/fixtures/markdown-cuts/fragments.md target/markdown-cuts/cases.jsonl
	$(RUST_COMMAND) run --locked --quiet -p reviewq-core --example markdown_cuts -- target/markdown-cuts/cases.jsonl target/markdown-cuts/cuts.jsonl
	cd web && MARKDOWN_CUTS=$(CURDIR)/target/markdown-cuts pnpm exec playwright test tests/browser/markdown-cuts.spec.ts
