#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/../.." && pwd)"

ROUNDS="${ROUNDS:-6}"
if ! [[ "${ROUNDS}" =~ ^[0-9]+$ ]] || [[ "${ROUNDS}" -lt 1 ]]; then
  echo "ROUNDS must be a positive integer" >&2
  exit 1
fi

WORKLOADS="${WORKLOADS:-point wide_rows large_rows many_params aggregate}"
MODES="${MODES:-single pipeline pool10 latency}"
RUNNERS="${RUNNERS:-pgx qail_rs}"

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
  "${REPO_ROOT}/target/release/examples/qail_native_pgx_once" \
    "${mode}" \
    --workload "${workload}" \
    --plain
}

run_pgx_once() {
  local mode="$1"
  local workload="$2"
  /tmp/pgx_native_once -mode "${mode}" -workload "${workload}" -plain
}

run_once() {
  local runner="$1"
  local mode="$2"
  local workload="$3"
  case "${runner}" in
    pgx) run_pgx_once "${mode}" "${workload}" ;;
    qail_rs) run_qail_rust_once "${mode}" "${workload}" ;;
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
