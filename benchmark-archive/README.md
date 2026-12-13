# Locking union-find rebuild benchmark archive

This directory records the changed launcher and benchmark source files from the
project directory that contains this egg checkout. The other harness files come
from revision `87ec4c9` of the `egg-parallel-benchmarks` repository.

To reproduce the experiment in a clean project directory, use this egg branch
for the sibling `egg/` checkout and overlay the four files in this directory at
the project root, retaining their relative paths. The two benchmark commands
are:

```bash
./run-benchmarks.sh compare --rebuild --grouped-commit
./run-benchmarks.sh compare --aa --rebuild-phases --case congruence/32768 --case balanced/32768
```

The original project directory retains the existing benchmark results under
`benchmark-results/`. The grouped commit run is
`1797195051924-rebuild-compare-2206560`, and the phase timing run is
`1797197464171-scheduler-compare-2231921`.
