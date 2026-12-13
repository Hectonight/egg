# Benchmarks for local egg

## Paired scheduler comparison

From `final_project`, use `compare` for the scheduler study. The default suite runs all six workload families at **8,192, 16,384, and 32,768 starting matches**, for 18 cases total. The size in each ID counts successful starting matches. `late_rejection` adds three decoys per match, so its largest case has 131,072 initial candidates across its rules. The launcher uses four Rayon workers on logical CPUs `4,6,8,10` and chunks of up to 512 candidates.

```bash
./run-benchmarks.sh compare
./run-benchmarks.sh compare --processes 3
./run-benchmarks.sh compare --list
./run-benchmarks.sh compare --list --all-sizes
./run-benchmarks.sh compare --case skewed/32768 --case deep_patterns/8192 --chunk-size 256
./run-benchmarks.sh compare --sweep-chunks
./run-benchmarks.sh compare --aa --case balanced/8192
./run-benchmarks.sh compare --smoke
```

`--case` selects exact IDs and can be repeated. Use `--all-sizes` to include the smaller cases. `--sweep-chunks` measures 128, 256, 512, and 1,024 alongside the two controls in each round. `--aa` compares two identical serial entries. `--smoke` validates and runs one order cycle in one process. `--output` selects a new output directory. `BENCH_CPUS`, `RAYON_NUM_THREADS`, and `BENCH_CHUNK_SIZE` work with `compare`. An explicit `--chunk-size` takes precedence over the environment.

By default, each workload gets 12 untimed warm-up rounds and 60 timed rounds in one process. Use `--processes 3` for 180 timed rounds per workload across three fresh processes. A round runs all selected variants on fresh graph copies. The runner rotates variant positions and varies workload order between processes. It checks the expected saturation result before sampling. A measured trial that hits an egg limit is recorded and stops the comparison.

Every scheduler uses the same limits within a case. If the starting graph already has at least 500,000 memo entries, the runner uses a node limit of twice that count and a 30-second time limit. This accommodates the larger rejection workloads while preserving the limits for the historical Criterion cases.

The output directory under `benchmark-results/` holds `manifest.json`, one `trials-N.csv` per process, and `summary.csv` on completion. The manifest records the configuration and completed cases, and stays marked `incomplete` if the run stops early. Each trial records graph cloning and runner setup, `Runner::run` wall time, and final graph destruction separately. Search, apply, and rebuild come from the iteration records in that same run. `other_run_ns` is the signed difference between run time and those three phases, including the initial rebuild and runner bookkeeping. The primary full-run number is `run_ns`.

The summary shows paired search and full-run time saved against serial and by-rule, with medians and middle-half ranges. Positive values mean less time. It reports each process separately and flags comparisons whose direction varies. With one process, the direction column reports `single_process`. Use the effect size, spread, and A/A control to judge close results.

## Paired rebuild comparison

Run `./run-benchmarks.sh compare --rebuild` from `final_project` to compare the original, batched serial, and batched parallel rebuild modes on the same 18 cases. This uses the same paired runner, output directory layout, and timing defaults as the scheduler comparison. Rewrite search stays serial. The launcher defaults to four Rayon workers. Set `RAYON_NUM_THREADS=1` for a separate single-worker run.

```bash
./run-benchmarks.sh compare --rebuild --list
./run-benchmarks.sh compare --rebuild --smoke
./run-benchmarks.sh compare --rebuild --processes 3
./run-benchmarks.sh compare --rebuild --case congruence/8192 --case mixed_depth/32768
```

The output still contains `manifest.json`, `trials-N.csv`, and `summary.csv`. The `scheduler` column holds the rebuild variant label. Rebuild trials add `batch_merge_ns`, and their summary adds paired rebuild and batch merge time savings. Batch merge savings require a nonzero batch time in both trials. `rebuild-compare` is an alias for `compare --rebuild`.

Add `--grouped-commit` to include two more rebuild variants in the same paired run:

```bash
./run-benchmarks.sh compare --rebuild --grouped-commit
```

Both grouped variants use the locking union-find to discover groups. `grouped_serial` and `grouped_parallel` then combine the e-class records sequentially or with Rayon, respectively. Their trials include `batch_commit_ns` for the full commit and `class_merge_ns` for the elapsed time combining owned class records. The summary compares both grouped variants with the original and the earlier batched parallel rebuild. It also compares the two grouped variants directly.

### Time the original rebuild phases

```bash
./run-benchmarks.sh compare --aa --rebuild-phases --case congruence/32768 --case balanced/32768
```

The A/A mode runs two copies of the original serial configuration. With `--rebuild-phases`, the trial CSV adds `process_unions_ns` for congruence and analysis propagation and `rebuild_classes_ns` for class cleanup and the operator index. These cover rebuilds inside runner iterations, excluding the initial rebuild. The summary adds the median percentage of those two phases spent in class cleanup for each side of a pair. The same flag also works with the rebuild comparisons.

## Profile a scheduler

```bash
./run-benchmarks.sh profile --case skewed/32768 --scheduler rayon-within-rule --seconds 15
```

This builds optimized code with debug symbols, warms the selected workload, and saves a pprof flame graph and profile settings in a separate output directory. The scheduler values are `serial`, `rayon-by-rule`, and `rayon-within-rule`. The flame graph shows sampled CPU stacks. Use the comparison CSV for per-phase wall time.

For external profiling, build the symbolized executable first. Run it directly so `perf` profiles the workload process and its workers.

```bash
cargo build --locked --manifest-path egg-benchmarks/Cargo.toml \
  --profile profiling --bin scheduler-compare
RAYON_NUM_THREADS=4 taskset -c 4,6,8,10 perf stat -- \
  egg-benchmarks/target/profiling/scheduler-compare profile --external \
  --case skewed/32768 --scheduler rayon-within-rule --seconds 15
RAYON_NUM_THREADS=4 taskset -c 4,6,8,10 perf record --call-graph dwarf -- \
  egg-benchmarks/target/profiling/scheduler-compare profile --external \
  --case skewed/32768 --scheduler rayon-within-rule --seconds 15
```

`perf` measures the process, including startup and warm-up. Its event availability depends on the host's permissions. The in-process pprof timer starts after warm-up.

## CPU affinity

From `final_project`, run `./run-benchmarks.sh` to run both original Criterion targets. The launcher restricts the entire benchmark process, including all Rayon workers, to logical CPUs `4,6,8,10` by default. Those CPUs are on four separate physical performance cores on the project laptop. It sets four Rayon workers and prints the effective CPU list and worker count.

Pass `--cpus` before `compare`, `profile`, or the Cargo bench options. Use `lscpu -e=CPU,CORE,SOCKET,MAXMHZ` to find logical CPU IDs on separate physical cores. The `--cpus` option takes precedence over `BENCH_CPUS`. The launcher uses four Rayon workers by default. Set `RAYON_NUM_THREADS` if you want a different worker count.

```bash
./run-benchmarks.sh --cpus 0,2,4,6 compare --case balanced/8192
./run-benchmarks.sh --cpus none compare --smoke --case balanced/8192
```

Replace `0,2,4,6` with CPU IDs from your machine. Use `none` for normal OS thread placement. For same-machine scheduler comparisons, use the same CPU list for serial and parallel. Use distinct Criterion baseline names when changing the CPU list or worker count.

## Rewrite scheduler suite

From `final_project`, run the serial and Rayon comparisons on the default four-core mask:

```bash
./run-benchmarks.sh --bench scheduler_workloads -- --measurement-time 10
```

The built-in workloads use 16 active rules. All three schedulers use the same rules, starting graph, and runner limits.

- `serial` uses egg's `SimpleScheduler`.
- `rayon_by_rule` gives Rayon one search job per rule. [Goodman's Listing 2](https://edmundgoodman.co.uk/files/posts/parallelism_in_egg/R244_edjg2_project.pdf#page=8)
- `rayon_within_rule_chunk_512` uses egg's `ChunkedSearchScheduler` with up to 512 candidates per chunk. With at least 256 candidates across eligible rules and at least two jobs, whole rules run alongside chunks of larger rules. A rule needs at least 256 candidates and enough candidates for multiple chunks to split. Small batches, variable-root patterns, and custom searchers without a built-in pattern run serially.

| Workload | Starting matches | What changes |
| --- | ---: | --- |
| `balanced` | 1,024, 8,192, 16,384, and 32,768 | Matches are distributed evenly across all 16 rules. |
| `skewed` | 1,024, 8,192, 16,384, and 32,768 | One rule gets 15/16 of the matches. The rest are split among the other rules. |
| `congruence` | 1,024 and 8,192 | Matches are evenly distributed, and each rewrite can trigger merges through four layers of parent expressions. |
| `deep_patterns` | 1,024 and 8,192 | Every candidate requires following eight nested operators and checking a repeated variable. |
| `late_rejection` | 1,024 and 4,096 | Uses the same deep patterns with three additional candidates per match. Each extra candidate passes the structural checks and fails the repeated-variable check. |
| `mixed_depth` | 8,192 | A single graph contains patterns with 2, 4, 8, and 16 nested operators. Four rules use each depth, and every rule starts with 512 matches. |

The suite checks that all three schedulers saturate, produce the expected merges, and finish with the same iteration and graph counts. The `scheduler_workloads` group measures `Runner::run` with graph setup outside the timed loop. The `scheduler_search` group measures the time egg reports for search across all iterations of each fresh run. Use the first group for end-to-end comparisons and the second to compare search directly.

Use a Criterion filter such as `'deep_patterns|late_rejection'` after `--` to select workloads. The harness only builds and verifies selected workloads. Append `--test` after `--` for a smoke check. To retain a separate measurement for each CPU and worker configuration, use a baseline name such as `--save-baseline pinned-4-6-8-10-rayon-4`.

Use `BENCH_CHUNK_SIZE` to change the chunk size for a run. A size of 128 keeps the original Criterion ID `rayon_within_rule`. Other sizes include the chunk size in their ID. The library's `ChunkedSearchScheduler::default()` still uses 128.

```bash
BENCH_CHUNK_SIZE=512 ./run-benchmarks.sh --bench scheduler_workloads -- \
  'skewed/(8192|16384|32768)' --save-baseline pinned-4-6-8-10-rayon-4-chunk-512
```

Use the same workload and a different `BENCH_CHUNK_SIZE` to isolate the effect of chunk size. Use the same chunk size across the three workload sizes to isolate the effect of candidate count.

### Add a workload

Add a builder to [`benches/support/workloads.rs`](benches/support/workloads.rs) that returns a `Workload`. Provide its starting e-graph, rewrite rules, expected starting matches per rule, expected pairs of equivalent e-classes, and expected reduction in class count after saturation. Register the builder and its sizes in `WORKLOADS`. For example, `build: |entries| nested_patterns(entries, 1, |_| 8)` adds a variant with one rejected candidate per match and eight nested operators per rule. The harness registers all three schedulers and handles timing and correctness checks automatically.

## Nested-sum benchmark

From `final_project`, run the benchmark with Cargo. Cargo downloads Criterion and builds the sibling `egg/` checkout as a path dependency.

```bash
./run-benchmarks.sh --bench equality_saturation
```

`associate_adds` is a starter scaling case based on Goodman’s Appendix A.2. It times `Runner::run` on nested sums of 4, 6, and 8 distinct variables with associativity and commutativity rules. The harness prepares a fresh runner for each measurement. It parses expressions and checks saturation and equivalence outside the timed loop. This is a synthetic serial benchmark using egg’s default scheduler. [Goodman’s Appendix A](https://edmundgoodman.co.uk/files/posts/parallelism_in_egg/R244_edjg2_project.pdf#page=14)

Use the same target and inputs to save and compare a baseline:

```bash
./run-benchmarks.sh --bench equality_saturation -- --save-baseline stock-serial-pinned-4-6-8-10
# Make or check out the change to egg/, then compare against the saved baseline.
./run-benchmarks.sh --bench equality_saturation -- --baseline stock-serial-pinned-4-6-8-10
```

Open `target/criterion/report/index.html` for the timing report. To measure a single input size, append `-- associate_adds/8` to the first command. Add `--quick` after `--` for a short check of the setup.

## Restore Herbie

The Herbie checkout, guide, runner, and saved reports are in `herbie-backup/`. Move them back to their original paths before running Herbie, so its Cargo dependency and installed Racket package links resolve.

```bash
# From final_project
mv -- herbie-backup/herbie herbie-backup/HERBIE.md herbie-backup/run-herbie.sh .
```
