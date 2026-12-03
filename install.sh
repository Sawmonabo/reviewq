#!/bin/sh
# ReviewQ installer. Run it again to update.
#
#   curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh -s -- --help
#
# It gets one ReviewQ bundle, from a release or by building a branch, and hands it to that
# bundle's own `reviewq install`. Everything lands in your home folder: it never uses sudo, it
# refuses to run as root, and it deletes its work folder when it ends.
#
# POSIX sh only. The body runs from the last line, so a download cut short runs nothing.

set -eu

rq_releases="${REVIEWQ_INSTALL_BASE_URL:-https://github.com/Sawmonabo/reviewq/releases}"
rq_repository="${REVIEWQ_INSTALL_REPO_URL:-https://github.com/Sawmonabo/reviewq.git}"
rq_version=latest
rq_branch=
rq_dry_run=no
rq_target=
rq_work=
rq_bundle=

usage() {
	cat <<'EOF'
Install or update ReviewQ for your user.

  curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh
  curl -fsSL https://raw.githubusercontent.com/Sawmonabo/reviewq/main/install.sh | sh -s -- --branch main

With no option this installs the newest release: it downloads one archive, checks it
against the release's checksums.txt before unpacking, and runs its `reviewq install`.
While the project has no release yet, it builds the main branch instead and says so.

Options:
  --version <X.Y.Z|latest>  install that release (default: latest)
  --branch <name>           build that branch or tag from source instead; Rust, Node and
                            pnpm are fetched into the work folder when the machine lacks them
  --dry-run                 print what would be done; fetch and change nothing
  -h, --help                print this help

Environment, for mirrors and testing:
  REVIEWQ_INSTALL_BASE_URL  releases address (default: the project's GitHub releases)
  REVIEWQ_INSTALL_REPO_URL  Git address for --branch (default: the project's repository)
EOF
}

log() { printf '%s\n' "reviewq: $1" >&2; }

die() {
	log "$1"
	exit 1
}

have() { command -v "$1" >/dev/null 2>&1; }

sha256() {
	if have sha256sum; then
		sha256sum "$1" | awk '{print $1}'
	else
		shasum -a 256 "$1" | awk '{print $1}'
	fi
}

parse() {
	rq_pinned=no
	while [ $# -gt 0 ]; do
		case "$1" in
		--version | --branch)
			[ $# -ge 2 ] || die "$1 needs a value."
			if [ "$1" = --version ]; then
				rq_version=${2#v}
				rq_pinned=yes
			else
				rq_branch=$2
			fi
			shift 2
			;;
		--dry-run)
			rq_dry_run=yes
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*) die "Unknown option \"$1\"; run with --help." ;;
		esac
	done
	[ "$rq_pinned" = no ] || [ -z "$rq_branch" ] || die "Use --version or --branch, not both."
	case "$rq_version" in
	"" | *[!0-9A-Za-z.+-]*) die "\"$rq_version\" is not a release version." ;;
	esac
	case "$rq_branch" in
	-* | *[!0-9A-Za-z._/-]*) die "\"$rq_branch\" is not a branch or tag name." ;;
	esac
}

preflight() {
	[ "$(uname -s)" = Linux ] ||
		die "ReviewQ runs on Linux, and on Windows through WSL2. This machine reports $(uname -s)."
	[ "$(id -u)" -ne 0 ] ||
		die "Run this as your own user, not root: ReviewQ installs into your home folder and runs as your user service."
	{ [ -n "${HOME:-}" ] && [ -d "$HOME" ]; } || die "HOME does not name a folder."
	for rq_tool in curl tar gzip; do
		have "$rq_tool" || die "\"$rq_tool\" is needed and was not found."
	done
	have sha256sum || have shasum || die "\"sha256sum\" is needed to check the download and was not found."
	# The same two questions `reviewq install` asks before it writes anything, asked here so
	# a source build is not wasted: does the user manager answer, and is it 242 or newer,
	# the oldest systemd that loads ReviewQ's service units.
	if rq_systemd=$(systemctl --user show --property=Version --value 2>/dev/null); then
		rq_systemd=${rq_systemd%%[!0-9]*}
		[ "${rq_systemd:-242}" -ge 242 ] ||
			die "ReviewQ needs systemd 242 or newer, and this machine has $rq_systemd; nothing was installed."
	else
		log "ReviewQ runs as a systemd user service, and \"systemctl --user\" does not answer here."
		if [ -n "${WSL_DISTRO_NAME:-}" ] || grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null; then
			log "On WSL, turn systemd on: add these two lines to /etc/wsl.conf,"
			log "    [boot]"
			log "    systemd=true"
			log "then run \"wsl.exe --shutdown\" from Windows and open this distribution again."
		fi
		die "Nothing was installed."
	fi
	case "$(uname -m)" in
	x86_64 | amd64) rq_target=x86_64-unknown-linux-gnu ;;
	aarch64 | arm64) rq_target=aarch64-unknown-linux-gnu ;;
	esac
}

# fetch <address> <file> succeeds on 200 and returns 44 on 404. Anything else ends the
# install, so a network fault is never taken for "there is no such release".
fetch() {
	rq_code=$(curl -sSL --retry 2 -o "$2" -w '%{http_code}' "$1") || die "Could not download $1."
	case "$rq_code" in
	200) return 0 ;;
	404) return 44 ;;
	*) die "Downloading $1 answered HTTP $rq_code." ;;
	esac
}

# The name checksums.txt lists for this machine's archive, or nothing.
listed_archive() {
	awk -v suffix="-$rq_target.tar.gz" '{
		name = $2; sub(/^\*/, "", name); sub(/\r$/, "", name)
		if (index(name, "reviewq-") == 1 && substr(name, length(name) - length(suffix) + 1) == suffix) print name
	}' "$rq_work/checksums.txt"
}

from_release() {
	if [ "$rq_version" = latest ]; then
		rq_from="$rq_releases/latest/download"
	else
		rq_from="$rq_releases/download/v$rq_version"
	fi
	[ -n "$rq_target" ] ||
		die "There is no ready-made build for $(uname -m). Build from source instead: add --branch main."
	if [ "$rq_dry_run" = yes ]; then
		log "would download $rq_from/checksums.txt and the reviewq-*-$rq_target.tar.gz it names,"
		log "check the archive against it, unpack it and run its \"reviewq install\""
		[ "$rq_version" != latest ] || log "with no release published yet, would build the main branch instead"
		return 0
	fi
	rq_status=0
	fetch "$rq_from/checksums.txt" "$rq_work/checksums.txt" || rq_status=$?
	if [ "$rq_status" -ne 0 ]; then
		[ "$rq_version" = latest ] || die "Release $rq_version was not found at $rq_releases."
		log "no release is published yet, so this builds the main branch from source instead"
		rq_branch=main
		from_source
		return 0
	fi
	rq_archive=$(listed_archive)
	case "$rq_archive" in
	"" | *[!0-9A-Za-z._+-]*)
		die "This release has no single build for $rq_target. Build from source instead: add --branch main."
		;;
	esac
	rq_expected=$(awk -v name="$rq_archive" '{
		listed = $2; sub(/^\*/, "", listed); sub(/\r$/, "", listed)
		if (listed == name) print $1
	}' "$rq_work/checksums.txt")
	log "downloading $rq_archive"
	fetch "$rq_from/$rq_archive" "$rq_work/$rq_archive" ||
		die "The release lists $rq_archive but does not hold it."
	[ "$(sha256 "$rq_work/$rq_archive")" = "$rq_expected" ] ||
		die "$rq_archive does not match the release's checksum; nothing was installed."
	mkdir "$rq_work/unpacked"
	# -p keeps each file's mode, which the bundle check compares with its manifest.
	tar -xpzf "$rq_work/$rq_archive" -C "$rq_work/unpacked"
	rq_bundle="$rq_work/unpacked/${rq_archive%.tar.gz}"
	[ -x "$rq_bundle/bin/reviewq" ] || die "$rq_archive holds no ReviewQ bundle."
	"$rq_bundle/bin/reviewq" --version >/dev/null 2>&1 ||
		die "This ready-made build does not run on this Linux. Build from source instead: add --branch main."
	hand_off
}

from_source() {
	have git ||
		die "A source build needs git, a C compiler and make, and git was not found. Install them with your package manager, then run this again."
	if [ "$rq_dry_run" = yes ]; then
		log "would clone the \"$rq_branch\" branch of $rq_repository, build it with its own"
		log "scripts/with-tools.sh and run the built \"reviewq install\""
		return 0
	fi
	# A measured build filled 2.9 GB of the work folder at its peak.
	rq_free=$(df -Pk "$rq_work" 2>/dev/null | awk 'NR == 2 { print $4 }')
	case "$rq_free" in
	"" | *[!0-9]*) ;;
	*)
		[ "$rq_free" -ge 4000000 ] ||
			die "A source build needs about 4 GB free under $rq_cache, and $((rq_free / 1024)) MB is free."
		;;
	esac
	log "building the \"$rq_branch\" branch from source; this takes several minutes"
	git clone --quiet --depth 1 --branch "$rq_branch" "$rq_repository" "$rq_work/source" ||
		die "Could not fetch the \"$rq_branch\" branch of $rq_repository."
	[ -f "$rq_work/source/scripts/with-tools.sh" ] ||
		die "That branch has no scripts/with-tools.sh, so this installer cannot build it."
	rq_jobs=$(getconf _NPROCESSORS_ONLN 2>/dev/null) || rq_jobs=2
	# The person's own Claude Code, whatever its version, must not decide whether this builds.
	REVIEWQ_PACKAGE_CLAUDE=skip sh "$rq_work/source/scripts/with-tools.sh" "$rq_work/tools" \
		make web-install package BUILD_JOBS="$rq_jobs" PACKAGE_OUT="$rq_work/built" ||
		die "The build failed; nothing was installed."
	set -- "$rq_work"/built/reviewq-*
	{ [ $# -eq 1 ] && [ -x "$1/bin/reviewq" ]; } || die "The build produced no ReviewQ bundle."
	rq_bundle=$1
	hand_off
}

hand_off() {
	rq_status=0
	"$rq_bundle/bin/reviewq" install --from "$rq_bundle" >"$rq_work/install.log" 2>&1 || rq_status=$?
	cat "$rq_work/install.log" >&2
	[ "$rq_status" -eq 0 ] || die "\"reviewq install\" failed; fix what it reports above and run this again."
	agents
	case ":$PATH:" in
	*":$HOME/.local/bin:"*) log "done. Open the dashboard with: reviewq" ;;
	*) log "done. Open the dashboard with: $HOME/.local/bin/reviewq" ;;
	esac
}

# ReviewQ's own install says which agent it could not find; this adds what to do about it.
agents() {
	rq_absent=0
	for rq_agent in "Claude Code:claude:claudeCommand" "Codex:codex:codexCommand"; do
		rq_name=${rq_agent%%:*}
		rq_key=${rq_agent##*:}
		rq_program=${rq_agent#*:}
		rq_program=${rq_program%%:*}
		grep -q "^$rq_name unavailable" "$rq_work/install.log" || continue
		if rq_found=$(command -v "$rq_program" 2>/dev/null); then
			log "$rq_name is at $rq_found, outside ~/.local/bin. Put that path in \"$rq_key\" in the"
			log "runtime configuration named above, then run this installer again."
		else
			rq_absent=$((rq_absent + 1))
		fi
	done
	[ "$rq_absent" -eq 2 ] || return 0
	log "no agent was found. ReviewQ runs its reviews through Claude Code or Codex."
	log "Install one, sign in to it, then run this installer again:"
	log "    Claude Code  https://code.claude.com/docs/en/setup"
	log "    Codex        https://developers.openai.com/codex/cli"
}

cleanup() {
	[ -z "$rq_work" ] || rm -rf "$rq_work"
}

main() {
	parse "$@"
	preflight
	if [ "$rq_dry_run" = no ]; then
		rq_cache="${XDG_CACHE_HOME:-}"
		case "$rq_cache" in
		/*) ;;
		*) rq_cache="$HOME/.cache" ;;
		esac
		mkdir -p "$rq_cache"
		# On disk, never /tmp: a source build needs several gigabytes and /tmp is often memory.
		rq_work=$(mktemp -d "$rq_cache/reviewq-install.XXXXXX")
		trap cleanup EXIT
		trap 'exit 130' INT
		trap 'exit 143' TERM
	fi
	if [ -n "$rq_branch" ]; then
		from_source
	else
		from_release
	fi
}

main "$@"
