#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"
RUST_TARGET_DIR="${RUST_TARGET_DIR:-${CARGO_TARGET_DIR:-${REPO_ROOT}/target}}"

ROUNDS="${ROUNDS:-6}"
if ! [[ "${ROUNDS}" =~ ^[0-9]+$ ]] || [[ "${ROUNDS}" -lt 1 ]]; then
  echo "ROUNDS must be a positive integer" >&2
  exit 1
fi

WORKLOADS="${WORKLOADS:-point wide_rows large_rows many_params aggregate}"
MODES="${MODES:-single pipeline pool10 latency}"
STMT_MODES="${STMT_MODES:-prepared unprepared}"
RUNNERS="${RUNNERS:-pgx qail_rs qail_zig}"

ZIG_REPO_ROOT="${ZIG_REPO_ROOT:-$(cd "${REPO_ROOT}/.." && pwd)/qail-zig}"
ZIG_BIN="${ZIG_BIN:-/tmp/qail_zig_modes_once}"
ZIG_CACHE_DIR="${ZIG_CACHE_DIR:-/tmp/qail-zig-bench-cache}"
ZIG_GLOBAL_CACHE_DIR="${ZIG_GLOBAL_CACHE_DIR:-/tmp/qail-zig-global-cache}"
ZIG_LOCAL_CACHE_DIR="${ZIG_LOCAL_CACHE_DIR:-${ZIG_CACHE_DIR}}"
case "$(uname -s):$(uname -m)" in
  Darwin:arm64) DEFAULT_ZIG_TARGET="aarch64-macos.15.0" ;;
  Darwin:x86_64) DEFAULT_ZIG_TARGET="x86_64-macos.15.0" ;;
  *) DEFAULT_ZIG_TARGET="" ;;
esac
ZIG_TARGET="${ZIG_TARGET:-${DEFAULT_ZIG_TARGET}}"

runner_enabled() {
  local needle="$1"
  for runner in ${RUNNERS}; do
    if [[ "${runner}" == "${needle}" ]]; then
      return 0
    fi
  done
  return 1
}

calc_median() {
  printf '%s\n' "$@" | LC_ALL=C sort -n | awk '
    {a[NR]=$1}
    END {
      if (NR == 0) { printf "0"; exit }
      mid = int((NR + 1) / 2)
      if (NR % 2 == 1) {
        printf "%.6f", a[mid]
      } else {
        printf "%.6f", (a[mid] + a[mid + 1]) / 2
      }
    }
  '
}

calc_percentile() {
  local pct="$1"
  shift
  printf '%s\n' "$@" | LC_ALL=C sort -n | awk -v p="${pct}" '
    {a[NR]=$1}
    END {
      if (NR == 0) { printf "0"; exit }
      rank = int((p * NR) + 0.999999999)
      if (rank < 1) rank = 1
      if (rank > NR) rank = NR
      printf "%.6f", a[rank]
    }
  '
}

calc_delta() {
  local lhs="$1"
  local rhs="$2"
  awk -v l="${lhs}" -v r="${rhs}" '
    BEGIN {
      if (r == 0) {
        print "nan"
        exit
      }
      printf "%.2f", ((l / r) - 1) * 100
    }
  '
}

run_qail_rust_once() {
  local mode="$1"
  local workload="$2"
  local _stmt_mode="$3"
  "${RUST_TARGET_DIR}/release/examples/qail_native_pgx_once" \
    "${mode}" \
    --workload "${workload}" \
    --plain
}

run_pgx_once() {
  local mode="$1"
  local workload="$2"
  local stmt_mode="$3"
  /tmp/pgx_modes_once -mode "${mode}" -workload "${workload}" -stmt-mode "${stmt_mode}" -plain
}

run_qail_zig_once() {
  local mode="$1"
  local workload="$2"
  local stmt_mode="$3"
  if [[ "${stmt_mode}" != "prepared" ]]; then
    echo "qail-zig only supports prepared mode in this repo layout" >&2
    return 1
  fi
  if [[ "${mode}" == "latency" ]]; then
    echo "qail-zig latency mode is not implemented in this repo layout" >&2
    return 1
  fi
  "${ZIG_BIN}" "${mode}" --workload "${workload}" --plain
}

run_once() {
  local runner="$1"
  local mode="$2"
  local workload="$3"
  local stmt_mode="$4"
  case "${runner}" in
    pgx) run_pgx_once "${mode}" "${workload}" "${stmt_mode}" ;;
    qail_rs) run_qail_rust_once "${mode}" "${workload}" "${stmt_mode}" ;;
    qail_zig) run_qail_zig_once "${mode}" "${workload}" "${stmt_mode}" ;;
    *)
      echo "unknown runner: ${runner}" >&2
      return 1
      ;;
  esac
}

print_runner_summary() {
  local label="$1"
  local array_name="$2"
  local runs=()
  if ! declare -p "${array_name}" >/dev/null 2>&1; then
    printf "    %-9s median/p95: %8s / %8s q/s\n" "${label}" "n/a" "n/a"
    return
  fi
  local run_count
  eval "run_count=\${#${array_name}[@]}"
  if [[ "${run_count}" -eq 0 ]]; then
    printf "    %-9s median/p95: %8s / %8s q/s\n" "${label}" "n/a" "n/a"
    return
  fi
  eval "runs=(\"\${${array_name}[@]}\")"

  local median p95
  median="$(calc_median "${runs[@]}")"
  p95="$(calc_percentile 0.95 "${runs[@]}")"
  printf "    %-9s median/p95: %8.0f / %8.0f q/s\n" "${label}" "${median}" "${p95}"
}

print_delta_summary() {
  local label="$1"
  local lhs="${2:-}"
  local rhs="${3:-}"
  if [[ -z "${lhs}" || -z "${rhs}" ]]; then
    printf "    %s: n/a\n" "${label}"
    return
  fi
  local delta
  delta="$(calc_delta "${lhs}" "${rhs}")"
  printf "    %s: %+0.2f%%\n" "${label}" "${delta}"
}

print_latency_summary() {
  local label="$1"
  local p50_name="$2"
  local p95_name="$3"
  local p99_name="$4"

  local p50_count p95_count p99_count
  eval "p50_count=\${#${p50_name}[@]}"
  eval "p95_count=\${#${p95_name}[@]}"
  eval "p99_count=\${#${p99_name}[@]}"
  if [[ "${p50_count}" -eq 0 || "${p95_count}" -eq 0 || "${p99_count}" -eq 0 ]]; then
    printf "    %-9s p50/p95/p99: %8s / %8s / %8s ms\n" "${label}" "n/a" "n/a" "n/a"
    return
  fi

  local p50_runs=() p95_runs=() p99_runs=()
  eval "p50_runs=(\"\${${p50_name}[@]}\")"
  eval "p95_runs=(\"\${${p95_name}[@]}\")"
