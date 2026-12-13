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
