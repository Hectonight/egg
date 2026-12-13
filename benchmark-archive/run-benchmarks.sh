#!/usr/bin/env bash
set -euo pipefail

benchmark_cpus=${BENCH_CPUS:-4,6,8,10}
if [[ ${1:-} == --cpus ]]; then
    if [[ -z ${2:-} || $2 == -* ]]; then
        printf 'Usage: --cpus requires a CPU list (e.g. 0,2,4,6) or none.\n' >&2
        exit 2
    fi
    benchmark_cpus=$2
    shift 2
fi

if [[ ${1:-} == --help || ${1:-} == -h ]]; then
    cat <<'EOF'
Usage: ./run-benchmarks.sh [--cpus LIST] [Cargo bench options] [-- Criterion options]
       ./run-benchmarks.sh [--cpus LIST] compare [options]
       ./run-benchmarks.sh [--cpus LIST] rebuild-compare [options]
       ./run-benchmarks.sh [--cpus LIST] profile [options]

  --cpus LIST          Linux CPU list, such as 0,2,4,6 or 0-3. Use none for OS placement.
                       Put this before the subcommand or Cargo options.
  BENCH_CPUS           CPU list if --cpus is omitted (default: 4,6,8,10).
  RAYON_NUM_THREADS    Worker count (default: 4).
  BENCH_CHUNK_SIZE     Candidates per chunk (default: 512).
  BENCH_MANIFEST       Criterion Cargo manifest (default: egg-benchmarks/Cargo.toml).

Example: ./run-benchmarks.sh --cpus 0,2,4,6 compare --case skewed/8192
EOF
    exit 0
fi

project_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
cd -- "$project_dir"

benchmark_manifest=${BENCH_MANIFEST:-egg-benchmarks/Cargo.toml}
export RAYON_NUM_THREADS=${RAYON_NUM_THREADS:-4}

if [[ $benchmark_cpus != none ]]; then
    if ! command -v taskset >/dev/null; then
        printf 'Pinned benchmarks require Linux taskset. Use --cpus none for OS placement.\n' >&2
        exit 1
    fi
    taskset --cpu-list --pid "$benchmark_cpus" "$$" >/dev/null
    active_affinity=$(taskset --cpu-list --pid "$$")
    printf 'Benchmark CPUs: %s | Rayon workers: %s\n' "${active_affinity##*: }" "$RAYON_NUM_THREADS" >&2
else
    printf 'Benchmark CPUs: OS placement | Rayon workers: %s\n' "$RAYON_NUM_THREADS" >&2
fi

if [[ ${1:-} == rebuild-compare ]]; then
    shift
    set -- compare --rebuild "$@"
fi

case ${1:-} in
    compare)
        exec cargo run --locked --release --manifest-path egg-benchmarks/Cargo.toml \
            --bin scheduler-compare -- "$@"
        ;;
    profile)
        exec cargo run --locked --profile profiling --features cpu-profile \
            --manifest-path egg-benchmarks/Cargo.toml --bin scheduler-compare -- "$@"
        ;;
    *) exec cargo bench --locked --manifest-path "$benchmark_manifest" "$@" ;;
esac
