# Direct rebuild benchmark archive

This directory records the changed launcher and benchmark source files from the
project directory that contains this egg checkout. The other harness files come
from revision `87ec4c9` of the `egg-parallel-benchmarks` repository.

To reproduce the current experiment in a clean project directory, use this egg
revision for the sibling `egg/` checkout and overlay the launcher and
`egg-benchmarks/` files from this directory at the project root, retaining their
relative paths. From the project root, run:

```bash
./run-benchmarks.sh compare --direct-rebuild --case congruence/32768
```

Omit the case flag to run the 18-case sweep. The timed comparisons exclude
graph cloning and initial conversion into persistent direct rebuild storage,
which are recorded separately as setup. The local sweep is in
`benchmark-results/1797203026355-direct-rebuild-compare-2308198`.

Commit `872c1ab` contains the paired harness and commands for the earlier
batched and grouped commit experiments.

To compare class cleanup modes with serial congruence propagation, use:

```bash
./run-benchmarks.sh compare --rebuild-cleanup --case congruence/32768 --case balanced/32768
```

The saved cleanup run is under
`benchmark-results/1797198319607-rebuild-cleanup-compare-2244937/` in this
archive. Its manifest records the base revision and a dirty working tree
because the cleanup implementation was uncommitted when that run was recorded.
