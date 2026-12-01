#!/bin/sh
# Runs one command with the build tools this checkout pins: Rust from rust-toolchain.toml,
# Node from the "engines" of web/package.json and pnpm from its "packageManager".
#
#   tools/package/with-tools.sh <tools-dir> <command> [argument...]
#
# A tool already on this machine that fits is used as it is. A missing one is fetched into
# <tools-dir>, and nothing outside that folder changes. The compiler, make, git and binutils
# belong to the system: when one is missing this prints the package line and stops.
#
# POSIX sh only. install.sh runs this from a fresh clone and the release workflow runs it in
# a bare container, so it is the one place that knows how a clean machine builds ReviewQ.

set -eu

log() { printf '%s\n' "reviewq build: $1" >&2; }

die() {
	log "$1"
	exit 1
}

have() { command -v "$1" >/dev/null 2>&1; }

# at_least <wanted> <found> succeeds when the found version is the wanted one or newer.
at_least() {
	[ "$(printf '%s\n%s\n' "$1" "$2" | sort -V | head -n 1)" = "$1" ]
}

sha256() {
	if have sha256sum; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}

system_tools() {
	missing=
	for tool in cc make git readelf curl tar gzip; do
		have "$tool" || missing="$missing $tool"
	done
	have sha256sum || have shasum || missing="$missing sha256sum"
	[ -z "$missing" ] && return 0
	log "missing from this machine:$missing"
	if have apt-get; then
		log "install them with: sudo apt-get install -y build-essential git binutils curl ca-certificates"
	elif have dnf; then
		log "install them with: sudo dnf install -y gcc make git binutils curl tar gzip"
	elif have zypper; then
		log "install them with: sudo zypper install -y gcc make git binutils curl tar gzip"
	elif have pacman; then
		log "install them with: sudo pacman -S --needed base-devel git curl"
	else
		log "install a C compiler, make, git, binutils, curl, tar and gzip with your package manager"
	fi
	die "then run the same command again"
}

need_rust() {
	channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' rust-toolchain.toml)
	[ -n "$channel" ] || die "rust-toolchain.toml names no channel"
	if ! have rustup; then
		log "fetching Rust $channel into $tools"
		RUSTUP_HOME="$tools/rustup"
		CARGO_HOME="$tools/cargo"
		export RUSTUP_HOME CARGO_HOME
		PATH="$CARGO_HOME/bin:$PATH"
		if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
			curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$tools/rustup-init.sh"
			sh "$tools/rustup-init.sh" -y --quiet --no-modify-path --profile minimal --default-toolchain none
			rm -f "$tools/rustup-init.sh"
		fi
	fi
	# The toolchain file's own components, so Cargo never stops to fetch one mid-build.
	components=$(sed -n 's/^components *= *\[\(.*\)\]/\1/p' rust-toolchain.toml | tr -d '" ' | tr ',' ' ')
	set --
	for component in $components; do
		set -- "$@" --component "$component"
	done
	rustup toolchain install "$channel" --profile minimal --no-self-update "$@" >&2
}

need_node() {
	wanted=$(sed -n 's/.*"node": *">=\([0-9][0-9.]*\)".*/\1/p' web/package.json)
	[ -n "$wanted" ] || die "web/package.json names no Node version"
	if have node && at_least "$wanted" "$(node --version | sed 's/^v//')"; then
		return 0
	fi
	case "$(uname -m)" in
	x86_64 | amd64) arch=x64 ;;
	aarch64 | arm64) arch=arm64 ;;
	*) die "no Node download for $(uname -m); install Node $wanted or newer and run this again" ;;
	esac
	PATH="$tools/node/bin:$PATH"
	if [ -x "$tools/node/bin/node" ] && at_least "$wanted" "$("$tools/node/bin/node" --version | sed 's/^v//')"; then
		return 0
	fi
	line="https://nodejs.org/dist/latest-v${wanted%%.*}.x"
	curl -fsSL "$line/SHASUMS256.txt" -o "$tools/node-sums.txt"
	archive=$(awk -v suffix="-linux-$arch.tar.gz" 'substr($2, length($2) - length(suffix) + 1) == suffix { print $2 }' "$tools/node-sums.txt")
	case "$archive" in
	node-v[0-9]*-linux-"$arch".tar.gz) ;;
	*) die "nodejs.org lists no Node ${wanted%%.*} download for linux-$arch" ;;
	esac
	log "fetching ${archive%.tar.gz} into $tools"
	curl -fsSL "$line/$archive" -o "$tools/$archive"
	expected=$(awk -v name="$archive" '$2 == name { print $1 }' "$tools/node-sums.txt")
	[ "$(sha256 "$tools/$archive")" = "$expected" ] || die "the Node download does not match its checksum"
	rm -rf "$tools/node"
	mkdir "$tools/node"
	tar -xzf "$tools/$archive" -C "$tools/node" --strip-components 1
	rm -f "$tools/$archive" "$tools/node-sums.txt"
	at_least "$wanted" "$("$tools/node/bin/node" --version | sed 's/^v//')" ||
		die "nodejs.org's newest Node ${wanted%%.*} is older than $wanted"
}

need_pnpm() {
	wanted=$(sed -n 's/.*"packageManager": *"pnpm@\([0-9][0-9.]*\).*/\1/p' web/package.json)
	[ -n "$wanted" ] || die "web/package.json names no pnpm version"
	if have pnpm && [ "$(pnpm --version 2>/dev/null)" = "$wanted" ]; then
		return 0
	fi
	# A fetched pnpm keeps its downloads in the tools folder too, not in the home folder.
	pnpm_config_store_dir="$tools/pnpm-store"
	pnpm_config_cache_dir="$tools/pnpm-cache"
	export pnpm_config_store_dir pnpm_config_cache_dir
	PATH="$tools/pnpm/bin:$PATH"
	if [ -x "$tools/pnpm/bin/pnpm" ] && [ "$("$tools/pnpm/bin/pnpm" --version 2>/dev/null)" = "$wanted" ]; then
		return 0
	fi
	log "fetching pnpm $wanted into $tools"
	(cd "$tools" && npm_config_cache="$tools/npm-cache" npm install --global --silent --prefix "$tools/pnpm" "pnpm@$wanted") >&2
}

[ $# -ge 2 ] || die "usage: with-tools.sh <tools-dir> <command> [argument...]"
mkdir -p "$1"
tools=$(cd "$1" && pwd -P)
shift
cd "$(dirname "$0")/../.."
system_tools
need_rust
need_node
need_pnpm
export PATH
exec "$@"
