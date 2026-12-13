# Parallel rebuild cleanup benchmark

Use revision `87ec4c9` of `egg-parallel-benchmarks` as the benchmark harness.
Use this branch for its sibling `egg/` checkout and overlay the three
`egg-benchmarks/` files in this directory at the benchmark project root.

```bash
./run-benchmarks.sh compare --rebuild-cleanup --case congruence/32768 --case balanced/32768
```

The saved run in `benchmark-results/` contains its original manifest, raw
trials, and paired summary. Its manifest records the base revision and a dirty
working tree because the cleanup implementation was uncommitted at run time.
