.DEFAULT_GOAL := check
.NOTPARALLEL:
CARGO_DRIVER ?= cargo
BUILD_JOBS ?= 2
TEST_THREADS ?= 2
PACKAGE ?= reviewq-cli
RELEASE_OUT ?= target/release-assets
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
EXPORT_SCHEMA = $(RUST_COMMAND) run --locked --quiet -p reviewq-protocol --bin export-schema -j $(BUILD_JOBS) --

.PHONY: check deny schema types types-check rust-check fmt-check lint test doc-test web-check web-build web-install web-test fmt check-low check-cached test-package package release-assets

check: deny types-check rust-check web-check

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
	$(RUST_COMMAND) clippy --locked --workspace --all-targets -j $(BUILD_JOBS) -- -D warnings

test:
	$(RUST_COMMAND) nextest run --locked --workspace --build-jobs $(BUILD_JOBS) --test-threads $(TEST_THREADS)

doc-test:
	$(RUST_COMMAND) test --locked --workspace --doc -j $(BUILD_JOBS)

web-check:
	cd web && pnpm run check

web-build:
	cd web && pnpm run build

# Check that the tree is clean, build the web files and the program, then let the program write
# the release folder: the program, the web files, the files compiled into it at their installed
# paths, and the file list. Git and the ELF loader belong to the build machine, so their checks
# stay here.
package:
	@set -eu; \
		[ -z "$$(git status --porcelain)" ] || { printf '%s\n' 'Package an exact committed source tree.' >&2; exit 1; }; \
		source=$$(git rev-parse HEAD); \
		$(MAKE) --no-print-directory web-build; \
		cargo build --locked --release -p reviewq-cli -j $(BUILD_JOBS); \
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
