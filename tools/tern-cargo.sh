#!/usr/bin/env bash
# Canonical host-aware Cargo launcher for Tern (shared primary target dir,
# CDN assets preflight, guarded-run admission + exclusive-key lock, and
# zero-matched-test protection for filtered test runs).
#
# Usage:
#   tools/tern-cargo.sh [--dry-run] test-lib [--allow-empty] [FILTER...] [-- EXTRA...]
#   tools/tern-cargo.sh [--dry-run] test-it  [--allow-empty] [FILTER...] [-- EXTRA...]
#   tools/tern-cargo.sh [--dry-run] test-pkg <PKG> [--allow-empty] [FILTER...] [-- EXTRA...]
#   tools/tern-cargo.sh [--dry-run] check [CARGO_CHECK_ARGS... | all]
#   tools/tern-cargo.sh [--dry-run] build-dev [CARGO_BUILD_ARGS...]
#   tools/tern-cargo.sh [--dry-run] build-ship [--stage PATH] [CARGO_BUILD_ARGS...]
#
# Environment controls:
#   TERN_ISOLATED_TARGET=1  Do not override CARGO_TARGET_DIR / CARGO_BUILD_BUILD_DIR /
#                           RUSTC_WRAPPER (for untrusted or toolchain experiments).
#   TERN_NO_GUARD=1         Run Cargo directly without guarded-run.
set -euo pipefail

usage() {
	cat <<'EOF'
Usage:
  tools/tern-cargo.sh [--dry-run] test-lib [--allow-empty] [FILTER...] [-- EXTRA...]
  tools/tern-cargo.sh [--dry-run] test-it  [--allow-empty] [FILTER...] [-- EXTRA...]
  tools/tern-cargo.sh [--dry-run] test-pkg <PKG> [--allow-empty] [FILTER...] [-- EXTRA...]
  tools/tern-cargo.sh [--dry-run] check [CARGO_CHECK_ARGS... | all]
  tools/tern-cargo.sh [--dry-run] build-dev [CARGO_BUILD_ARGS...]
  tools/tern-cargo.sh [--dry-run] build-ship [--stage PATH] [CARGO_BUILD_ARGS...]

Environment:
  TERN_ISOLATED_TARGET=1  Keep caller/worktree target dir and rustc wrapper.
  TERN_NO_GUARD=1         Skip guarded-run wrapper.
EOF
}

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
WORKTREE_ROOT="$(cd "$SCRIPT_DIR/.." && pwd -P)"
cd "$WORKTREE_ROOT"

DRY_RUN=0
while (($#)); do
	case "$1" in
	--dry-run)
		DRY_RUN=1
		shift
		;;
	-h | --help)
		usage
		exit 0
		;;
	*)
		break
		;;
	esac
done

if (($# == 0)); then
	usage >&2
	exit 2
fi

SUBCMD="$1"
shift

# Resolve primary repository root cleanly across linked Worktrunk worktrees.
GIT_COMMON_DIR="$(git -C "$WORKTREE_ROOT" rev-parse --path-format=absolute --git-common-dir)"
if [[ "$(basename "$GIT_COMMON_DIR")" == ".git" ]]; then
	PRIMARY_ROOT="$(dirname "$GIT_COMMON_DIR")"
else
	PRIMARY_ROOT="$WORKTREE_ROOT"
fi
PRIMARY_TARGET="$PRIMARY_ROOT/target"

ISOLATED_TARGET=0
if [[ "${TERN_ISOLATED_TARGET:-0}" == "1" ]]; then
	ISOLATED_TARGET=1
	EFFECTIVE_TARGET="${CARGO_TARGET_DIR:-$WORKTREE_ROOT/target}"
else
	EFFECTIVE_TARGET="$PRIMARY_TARGET"
fi

# Detect guarded-run explicitly. Never skip based on CI=true (agent shells set it).
GUARDED_RUN=""
if [[ -n "${HOME:-}" && -x "${HOME}/.config/worktrunk/projects/guarded-run" ]]; then
	GUARDED_RUN="${HOME}/.config/worktrunk/projects/guarded-run"
elif [[ -x /home/q/.config/worktrunk/projects/guarded-run ]]; then
	GUARDED_RUN="/home/q/.config/worktrunk/projects/guarded-run"
elif command -v guarded-run >/dev/null 2>&1; then
	GUARDED_RUN="$(command -v guarded-run)"
fi

USE_GUARD=1
GUARD_SKIP_REASON=""
if [[ -n "${OMP_HEAVY_JOB_UNIT:-}" ]]; then
	USE_GUARD=0
	GUARD_SKIP_REASON="OMP_HEAVY_JOB_UNIT"
elif [[ -r /proc/self/cgroup ]] && grep -q 'omp-heavy-job-' /proc/self/cgroup; then
	USE_GUARD=0
	GUARD_SKIP_REASON="omp-heavy-job-cgroup"
elif [[ "${TERN_NO_GUARD:-0}" == "1" ]]; then
	USE_GUARD=0
	GUARD_SKIP_REASON="TERN_NO_GUARD=1"
elif [[ -z "$GUARDED_RUN" ]]; then
	USE_GUARD=0
	GUARD_SKIP_REASON="guarded-run-not-found"
fi

# Subcommand configuration variables.
JOB_LABEL=""
NEED_MEM=""
CEILING_MEM=""
CARGO_JOBS=""
CARGO_INC=""
ASSETS_PREFIXES=()
CARGO_CMD=()
REQUIRE_NON_EMPTY=0
FILTER_LABEL=""
IS_BUILD_SHIP=0
STAGE_PATH=""

parse_test_args() {
	local mode="$1"
	local pkg="$2"
	shift 2

	local allow_empty=0
	local no_run=0
	local is_list=0
	local seen_dashdash=0
	local post_dash_positional_only=0
	local skip_next_test_val=0
	local cargo_extra=()
	local filter_args=()
	local post_dash_filters=()
	local test_bin_args=()

	while (($#)); do
		if ((seen_dashdash)); then
			test_bin_args+=("$1")
			if ((skip_next_test_val)); then
				skip_next_test_val=0
			elif ((post_dash_positional_only)); then
				post_dash_filters+=("$1")
			else
				case "$1" in
				--)
					post_dash_positional_only=1
					;;
				--list)
					is_list=1
					;;
				--skip | --test-threads | --color | --format | --logfile | --shuffle-seed | -Z)
					skip_next_test_val=1
					;;
				-*) ;;
				*)
					post_dash_filters+=("$1")
					;;
				esac
			fi
			shift
			continue
		fi
		case "$1" in
		--)
			seen_dashdash=1
			shift
			;;
		--dry-run)
			DRY_RUN=1
			shift
			;;
		--allow-empty)
			allow_empty=1
			shift
			;;
		--all-targets)
			echo "tern-cargo: --all-targets is not supported on ${mode}; use 'test-it' for integration tests or 'check --all-targets'" >&2
			exit 2
			;;
		--no-run)
			no_run=1
			cargo_extra+=("$1")
			shift
			;;
		-F | --features | --target | --profile | --manifest-path | --message-format | --color)
			if (($# < 2)); then
				echo "tern-cargo: $1 requires a value" >&2
				exit 2
			fi
			cargo_extra+=("$1" "$2")
			shift 2
			;;
		-h | --help)
			usage
			exit 0
			;;
		-*)
			cargo_extra+=("$1")
			shift
			;;
		*)
			filter_args+=("$1")
			shift
			;;
		esac
	done

	case "$mode" in
	test-lib)
		JOB_LABEL="tern.test.lib"
		NEED_MEM="16G"
		CEILING_MEM="20G"
		CARGO_JOBS="1"
		CARGO_INC="1"
		ASSETS_PREFIXES=(app/tern/tests/fixtures/update)
		CARGO_CMD=(cargo test --locked -p tern --lib "${cargo_extra[@]}" -- --test-threads=1 "${filter_args[@]}" "${test_bin_args[@]}")
		;;
	test-it)
		JOB_LABEL="tern.test.it"
		NEED_MEM="16G"
		CEILING_MEM="20G"
		CARGO_JOBS="1"
		CARGO_INC="1"
		ASSETS_PREFIXES=(lib app)
		CARGO_CMD=(cargo test --locked -p tern --test it "${cargo_extra[@]}" -- --test-threads=1 "${filter_args[@]}" "${test_bin_args[@]}")
		;;
	test-pkg)
		JOB_LABEL="tern.test.pkg"
		NEED_MEM="8G"
		CEILING_MEM="16G"
		CARGO_JOBS="2"
		CARGO_INC="1"
		case "$pkg" in
		stencil-hpatch) ASSETS_PREFIXES=(lib/hpatch) ;;
		stencil-image) ASSETS_PREFIXES=(lib/image) ;;
		stencil-svg-gfx) ASSETS_PREFIXES=(lib/svg-gfx tools/oracle/native) ;;
		stencil-term) ASSETS_PREFIXES=(lib/term) ;;
		stencil-text) ASSETS_PREFIXES=(lib/text) ;;
		*) ASSETS_PREFIXES=() ;;
		esac
		CARGO_CMD=(cargo test --locked -p "$pkg" --lib "${cargo_extra[@]}" -- --test-threads=1 "${filter_args[@]}" "${test_bin_args[@]}")
		;;
	esac

	local all_filters=("${filter_args[@]}" "${post_dash_filters[@]}")
	if ((${#all_filters[@]} > 0 && allow_empty == 0 && no_run == 0 && is_list == 0)); then
		REQUIRE_NON_EMPTY=1
		FILTER_LABEL="${all_filters[*]}"
	fi
}

case "$SUBCMD" in
test-lib)
	parse_test_args test-lib tern "$@"
	;;
test-it)
	parse_test_args test-it tern "$@"
	;;
test-pkg)
	PKG=""
	REST_ARGS=()
	while (($#)); do
		case "$1" in
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			if [[ -z "$PKG" && "$1" != -* ]]; then
				PKG="$1"
				shift
				REST_ARGS=("$@")
				break
			fi
			echo "tern-cargo: test-pkg requires <PKG> as its first argument" >&2
			exit 2
			;;
		esac
	done
	if [[ -z "$PKG" ]]; then
		echo "tern-cargo: test-pkg requires <PKG>" >&2
		exit 2
	fi
	if [[ "$PKG" == "tern" ]]; then
		parse_test_args test-lib tern "${REST_ARGS[@]}"
	else
		parse_test_args test-pkg "$PKG" "${REST_ARGS[@]}"
	fi
	;;
check)
	JOB_LABEL="tern.check.all"
	NEED_MEM="12G"
	CEILING_MEM="18G"
	CARGO_JOBS="1"
	CARGO_INC="1"
	CHECK_ARGS=()
	ALL_ASSETS=0
	while (($#)); do
		case "$1" in
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			if [[ "$1" == "--all-targets" || "$1" == "--workspace" || "$1" == "all" ]]; then
				ALL_ASSETS=1
			fi
			CHECK_ARGS+=("$1")
			shift
			;;
		esac
	done
	if ((${#CHECK_ARGS[@]} == 0)); then
		CHECK_ARGS=(--locked -p tern)
	elif ((${#CHECK_ARGS[@]} == 1)) && [[ "${CHECK_ARGS[0]}" == "all" ]]; then
		CHECK_ARGS=(--workspace --all-targets --locked)
		ALL_ASSETS=1
	fi
	if ((ALL_ASSETS)); then
		ASSETS_PREFIXES=(lib app tools/oracle/native)
	else
		ASSETS_PREFIXES=(app/tern/tests/fixtures/update)
	fi
	CARGO_CMD=(cargo check "${CHECK_ARGS[@]}")
	;;
build-dev)
	JOB_LABEL="tern.build.dev"
	NEED_MEM="14G"
	CEILING_MEM="20G"
	CARGO_JOBS="1"
	CARGO_INC="1"
	BUILD_ARGS=()
	while (($#)); do
		case "$1" in
		--dry-run)
			DRY_RUN=1
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			BUILD_ARGS+=("$1")
			shift
			;;
		esac
	done
	CARGO_CMD=(cargo build --locked -p tern --bin tern "${BUILD_ARGS[@]}")
	;;
build-ship)
	JOB_LABEL="tern.ship.build"
	NEED_MEM="14G"
	CEILING_MEM="20G"
	CARGO_JOBS="2"
	CARGO_INC="0"
	IS_BUILD_SHIP=1
	BUILD_ARGS=()
	while (($#)); do
		case "$1" in
		--dry-run)
			DRY_RUN=1
			shift
			;;
		--stage)
			if (($# < 2)); then
				echo "tern-cargo: --stage requires a path" >&2
				exit 2
			fi
			STAGE_PATH="$2"
			shift 2
			;;
		--stage=*)
			STAGE_PATH="${1#--stage=}"
			shift
			;;
		-h | --help)
			usage
			exit 0
			;;
		*)
			BUILD_ARGS+=("$1")
			shift
			;;
		esac
	done
	if [[ -z "$STAGE_PATH" ]]; then
		STAGE_PATH="${EFFECTIVE_TARGET}/local-release/tern.staged"
	fi
	CARGO_CMD=(cargo build --locked --profile local-release -p tern --bin tern "${BUILD_ARGS[@]}")
	;;
*)
	echo "tern-cargo: unknown subcommand: $SUBCMD" >&2
	usage >&2
	exit 2
	;;
esac

# Ensure target directory exists before realpath so guarded-run --exclusive-key
# Path.resolve(strict=True) never fails on a fresh checkout.
if ((DRY_RUN)); then
	if [[ -d "$EFFECTIVE_TARGET" ]]; then
		EXCLUSIVE_KEY="$(realpath "$EFFECTIVE_TARGET")"
	else
		EXCLUSIVE_KEY="$(realpath -m "$EFFECTIVE_TARGET")"
	fi
else
	mkdir -p "$EFFECTIVE_TARGET"
	EXCLUSIVE_KEY="$(realpath "$EFFECTIVE_TARGET")"
fi

# Build exact environment passed to Cargo.
ENV_ASSIGNMENTS=()
if ((ISOLATED_TARGET == 0)); then
	ENV_ASSIGNMENTS+=(
		"CARGO_TARGET_DIR=${PRIMARY_TARGET}"
		"CARGO_BUILD_BUILD_DIR=${PRIMARY_TARGET}"
		"RUSTC_WRAPPER="
		"CARGO_BUILD_RUSTC_WRAPPER="
	)
fi
ENV_ASSIGNMENTS+=(
	"CARGO_BUILD_JOBS=${CARGO_JOBS}"
	"CARGO_INCREMENTAL=${CARGO_INC}"
)

# Inner bash script for filtered test runs (checks libtest output for 0 passed; 0 failed).
TEST_CHECK_SCRIPT='
set -euo pipefail
filter_label="$1"
shift
log="$(mktemp "${TMPDIR:-/tmp}/tern-cargo-test.XXXXXX")"
trap '\''rm -f "$log"'\'' EXIT
set +e
"$@" | tee "$log"
rc=${PIPESTATUS[0]}
set -e
if (( rc != 0 )); then
	exit "$rc"
fi
read -r suites passed failed ignored < <(
	awk '\''
		{
			gsub(/\033\[[0-9;]*[A-Za-z]/, "")
		}
		/^test result: / {
			suites++
			for (i = 2; i <= NF; i++) {
				if ($i == "passed;") passed += $(i - 1)
				else if ($i == "failed;") failed += $(i - 1)
				else if ($i == "ignored;") ignored += $(i - 1)
			}
		}
		END {
			printf "%d %d %d %d\n", suites + 0, passed + 0, failed + 0, ignored + 0
		}
	'\'' "$log"
)
if (( passed == 0 && failed == 0 )); then
	if (( suites == 0 )); then
		echo "tern-cargo: filter '\''${filter_label}'\'' produced no test result summary (0 suites ran). Check the filter or pass --allow-empty." >&2
	elif (( ignored > 0 )); then
		echo "tern-cargo: filter '\''${filter_label}'\'' ran 0 tests (0 passed; 0 failed; ${ignored} ignored across ${suites} suite(s)). Pass -- --ignored or --allow-empty." >&2
	else
		echo "tern-cargo: filter '\''${filter_label}'\'' matched 0 tests (0 passed; 0 failed across ${suites} suite(s)). Check the filter spelling or pass --allow-empty." >&2
	fi
	exit 2
fi
'

# Inner bash script for build-ship: build local-release binary and atomically stage inside the same lock.
BUILD_SHIP_SCRIPT='
set -euo pipefail
src_bin="$1"
stage_path="$2"
shift 2
"$@"
if [[ ! -x "$src_bin" ]]; then
	echo "tern-cargo: expected built binary missing or not executable: $src_bin" >&2
	exit 1
fi
stage_dir="$(dirname "$stage_path")"
mkdir -p "$stage_dir"
tmp_stage="${stage_path}.tmp.$$"
trap '\''rm -f "$tmp_stage"'\'' EXIT
install -Dm755 "$src_bin" "$tmp_stage"
mv -f "$tmp_stage" "$stage_path"
'

INNER_CMD=()
if ((IS_BUILD_SHIP)); then
	SRC_BIN="${EFFECTIVE_TARGET}/local-release/tern"
	INNER_CMD=(env "${ENV_ASSIGNMENTS[@]}" bash -c "$BUILD_SHIP_SCRIPT" _ "$SRC_BIN" "$STAGE_PATH" "${CARGO_CMD[@]}")
elif ((REQUIRE_NON_EMPTY)); then
	INNER_CMD=(env "${ENV_ASSIGNMENTS[@]}" bash -c "$TEST_CHECK_SCRIPT" _ "$FILTER_LABEL" "${CARGO_CMD[@]}")
else
	INNER_CMD=(env "${ENV_ASSIGNMENTS[@]}" "${CARGO_CMD[@]}")
fi

EXEC_CMD=()
if ((USE_GUARD)); then
	EXEC_CMD=(
		"$GUARDED_RUN"
		--job "$JOB_LABEL"
		--need "$NEED_MEM"
		--elastic
		--ceiling "$CEILING_MEM"
		--tasks 512
		--wait 60
		--admission-windows 2
		--runtime 1800
		--exclusive-key "$EXCLUSIVE_KEY"
		--
		"${INNER_CMD[@]}"
	)
else
	EXEC_CMD=("${INNER_CMD[@]}")
fi

quote_cmd() {
	local out=""
	local arg
	for arg in "$@"; do
		printf -v arg '%q' "$arg"
		out+="${out:+ }${arg}"
	done
	printf '%s\n' "$out"
}

if ((DRY_RUN)); then
	printf 'subcommand=%s\n' "$SUBCMD"
	printf 'worktree_root=%s\n' "$WORKTREE_ROOT"
	printf 'primary_target=%s\n' "$PRIMARY_TARGET"
	printf 'effective_target=%s\n' "$EFFECTIVE_TARGET"
	printf 'exclusive_key=%s\n' "$EXCLUSIVE_KEY"
	printf 'isolated_target=%s\n' "$ISOLATED_TARGET"
	if ((USE_GUARD)); then
		printf 'guard_mode=guarded-run (%s)\n' "$GUARDED_RUN"
	else
		printf 'guard_mode=direct (%s)\n' "$GUARD_SKIP_REASON"
	fi
	printf 'job=%s need=%s ceiling=%s tasks=512 wait=60 admission_windows=2 runtime=1800\n' \
		"$JOB_LABEL" "$NEED_MEM" "$CEILING_MEM"
	printf 'env=%s\n' "$(quote_cmd "${ENV_ASSIGNMENTS[@]}")"
	if ((${#ASSETS_PREFIXES[@]} > 0)); then
		printf 'assets_preflight=%s\n' "$(quote_cmd python3 tools/assets/assets.py fetch "${ASSETS_PREFIXES[@]}")"
	else
		printf 'assets_preflight=none\n'
	fi
	if ((REQUIRE_NON_EMPTY)); then
		printf 'require_non_empty_filter=%s\n' "$FILTER_LABEL"
	fi
	if ((IS_BUILD_SHIP)); then
		printf 'stage_src=%s\n' "${EFFECTIVE_TARGET}/local-release/tern"
		printf 'stage_path=%s\n' "$STAGE_PATH"
	fi
	printf 'cargo_cmd=%s\n' "$(quote_cmd "${CARGO_CMD[@]}")"
	if ((USE_GUARD)); then
		printf 'guard_argv=%s\n' "$(quote_cmd "$GUARDED_RUN" --job "$JOB_LABEL" --need "$NEED_MEM" --elastic --ceiling "$CEILING_MEM" --tasks 512 --wait 60 --admission-windows 2 --runtime 1800 --exclusive-key "$EXCLUSIVE_KEY")"
	fi
	exit 0
fi

# Run CDN assets preflight BEFORE entering guarded-run so missing assets or
# unreachable CDN fail fast instead of wasting minutes compiling.
if ((${#ASSETS_PREFIXES[@]} > 0)); then
	if ! python3 tools/assets/assets.py fetch "${ASSETS_PREFIXES[@]}"; then
		echo "tern-cargo: CDN assets preflight failed (prefixes: ${ASSETS_PREFIXES[*]}). Aborting before cargo to avoid late include_bytes! failure." >&2
		exit 1
	fi
fi

exec "${EXEC_CMD[@]}"
