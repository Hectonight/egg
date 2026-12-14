# <img src="doc/egg.svg" alt="egg logo" height="40" align="left"> egg: egraphs good

[![Crates.io](https://img.shields.io/crates/v/egg.svg)](https://crates.io/crates/egg)
[![Released Docs.rs](https://img.shields.io/crates/v/egg?color=blue&label=docs)](https://docs.rs/egg/)
[![Main branch docs](https://img.shields.io/badge/docs-main-blue)](https://egraphs-good.github.io/egg/egg/)
[![Zulip](https://img.shields.io/badge/zulip-join%20chat-blue)](https://egraphs.zulipchat.com)

egg is a library for e-graphs and equality saturation.
It can be used to build program optimizers, synthesizers, verifiers, and more.
For more information, see these resources:

- [website](https://egraphs-good.github.io/)
- [tutorial](https://docs.rs/egg/latest/egg/tutorials/)
- [API docs](https://docs.rs/egg/)
- [POPL 2021 paper](https://doi.org/10.1145/3434304)

> Also check out the [egglog](https://github.com/egraphs-good/egglog) 
 system that provides an alternative approach to 
 equality saturation based on Datalog.
 It features a language-based design, incremental execution, and composable analyses.
 See also the [paper](//mwillsey.com/papers/egglog) and the [egglog web demo](https://egraphs-good.github.io/egglog).

Are you using egg?
Please cite using this [BibTeX citation](./CITATION.bib) and
 add your project to the 
 ["Awesome E-graphs" page](https://github.com/philzook58/awesome-egraphs)!

<!-- Check out the [egg web demo](https://egraphs-good.github.io/egg-web-demo) for some quick e-graph action! -->

## Using egg

Add `egg` to your `Cargo.toml` like this:
```toml
[dependencies]
egg = "0.11.0"
```

Make sure to compile with `--release` if you are measuring performance!

### Clock selection

By default, egg uses [Quanta](https://docs.rs/quanta/) for timing.
Quanta can make clock reads cheaper, but may take up to 200 ms to initialize.
For faster startup with `std::time::Instant`, set these options on your existing
`egg` dependency:

```toml
[dependencies.egg]
# Keep your existing dependency source here.
default-features = false
features = ["std"]
```

## Developing

It's written in [Rust](https://www.rust-lang.org/).
Typically, you install Rust using [`rustup`](https://www.rust-lang.org/tools/install).

Run `cargo doc --open` to build and open the documentation in a browser.

Before committing/pushing, make sure to run `make`, 
 which runs all the tests and lints that CI will (including those under feature flags).
This requires the [`cbc`](https://projects.coin-or.org/Cbc) solver
 due to the `lp` feature.

### Tests

Running `cargo test` will run the tests.
Some tests may time out; try `cargo test --release` if that happens.

There are a couple interesting tests in the `tests` directory:

- `prop.rs` implements propositional logic and proves some simple
  theorems.
- `math.rs` implements real arithmetic, with a little bit of symbolic differentiation.
- `lambda.rs` implements a small lambda calculus, using `egg` as a partial evaluator.


### Benchmarking

To get a simple csv of the runtime of each test, you set the environment variable
`EGG_BENCH_CSV` to something to append a row per test to a csv.

Example:
```bash
EGG_BENCH_CSV=math.csv cargo test --test math --release -- --nocapture --test --test-threads=1
```

The math and lambda suites accept independent benchmark options with
`--features parallel`. When an option is unset, the test keeps its usual mode.

| Variable | Values |
| --- | --- |
| `EGG_SEARCH` | `serial`, `chunked` |
| `EGG_REBUILD` | `serial`, `direct`, `direct-one-worker` |
| `EGG_CLEANUP` | `serial`, `chunked-serial`, `parallel` |

For example, run the unit-analysis association test with all three enabled:

```bash
RAYON_NUM_THREADS=4 EGG_SEARCH=chunked EGG_REBUILD=direct EGG_CLEANUP=parallel \
  EGG_SEARCH_MIN_CANDIDATES=32 EGG_SEARCH_CHUNK_SIZE=16 \
  EGG_BENCH_CSV=math-parallel.csv cargo test --release --features parallel \
  --test math math_associate_adds -- --nocapture --test-threads=1
```

Direct rebuild requires unit analysis. Tests with custom analyses, such as
constant folding in the math suite, report a fallback to serial propagation
while still honoring the search and cleanup settings. Explanations and
deterministic builds also use serial propagation. For an equivalent serial
search comparison, set `EGG_SEARCH=serial` to use `SimpleScheduler`.
Chunked search defaults to a minimum of 256 candidates and chunks of 512.
The example lowers both values for the small association test. Parallel class
cleanup uses the original cleanup below 2,048 classes. The
standalone `ematching_bench` tests apply these options to graph construction.
Their per-pattern timing loop still uses serial matching.

