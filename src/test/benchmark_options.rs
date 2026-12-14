use super::*;
#[cfg(feature = "parallel")]
use core::num::NonZeroUsize;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Search {
    Serial,
    Chunked,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rebuild {
    Serial,
    Direct,
    DirectOneWorker,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cleanup {
    Serial,
    ChunkedSerial,
    Parallel,
}

struct Options {
    search: Option<Search>,
    rebuild: Option<Rebuild>,
    cleanup: Option<Cleanup>,
}

fn option<T: Copy>(name: &str, choices: &[(&str, T)]) -> Option<T> {
    env_var::<String>(name).map(|value| {
        choices
            .iter()
            .find_map(|&(key, choice)| (key == value).then_some(choice))
            .unwrap_or_else(|| {
                let allowed: Vec<_> = choices.iter().map(|&(key, _)| key).collect();
                panic!(
                    "Invalid {name}={value:?}. Expected one of {}",
                    allowed.join(", ")
                )
            })
    })
}

impl Options {
    fn from_env() -> Self {
        let options = Self {
            search: option(
                "EGG_SEARCH",
                &[("serial", Search::Serial), ("chunked", Search::Chunked)],
            ),
            rebuild: option(
                "EGG_REBUILD",
                &[
                    ("serial", Rebuild::Serial),
                    ("direct", Rebuild::Direct),
                    ("direct-one-worker", Rebuild::DirectOneWorker),
                ],
            ),
            cleanup: option(
                "EGG_CLEANUP",
                &[
                    ("serial", Cleanup::Serial),
                    ("chunked-serial", Cleanup::ChunkedSerial),
                    ("parallel", Cleanup::Parallel),
                ],
            ),
        };
        if !cfg!(feature = "parallel") {
            assert!(
                options.search != Some(Search::Chunked)
                    && !options.requests_direct()
                    && matches!(options.cleanup, None | Some(Cleanup::Serial)),
                "The requested egg benchmark options require --features parallel"
            );
        }
        options
    }

    fn requests_direct(&self) -> bool {
        matches!(
            self.rebuild,
            Some(Rebuild::Direct | Rebuild::DirectOneWorker)
        )
    }

    fn configure<L, A>(&self, mut runner: Runner<L, A>) -> Runner<L, A>
    where
        L: Language + Send + Sync,
        L::Discriminant: Send + Sync,
        A: Analysis<L> + Default + Send + Sync,
        A::Data: Send + Sync,
    {
        if self.search == Some(Search::Serial) {
            runner = runner.with_scheduler(SimpleScheduler);
        }
        #[cfg(feature = "parallel")]
        {
            if self.search == Some(Search::Chunked) {
                runner = runner.with_scheduler(ChunkedSearchScheduler::new(
                    env_var("EGG_SEARCH_MIN_CANDIDATES").unwrap_or(NonZeroUsize::new(256).unwrap()),
                    env_var("EGG_SEARCH_CHUNK_SIZE").unwrap_or(NonZeroUsize::new(512).unwrap()),
                ));
            }
            if let Some(mode) = self.cleanup {
                let mode = match mode {
                    Cleanup::Serial => ClassCleanupMode::Original,
                    Cleanup::ChunkedSerial => ClassCleanupMode::ChunkedSerial,
                    Cleanup::Parallel => ClassCleanupMode::ChunkedParallel,
                };
                runner.egraph = core::mem::take(&mut runner.egraph).with_class_cleanup_mode(mode);
            }
        }
        runner
    }
}

/// Apply the benchmark environment options to a runner with a custom analysis.
pub fn configure_benchmark<L, A>(runner: Runner<L, A>) -> Runner<L, A>
where
    L: Language + Send + Sync,
    L::Discriminant: Send + Sync,
    A: Analysis<L> + Default + Send + Sync,
    A::Data: Send + Sync,
{
    let options = Options::from_env();
    if options.requests_direct() {
        eprintln!(
            "egg benchmark: direct rebuild requires unit analysis. Using serial propagation."
        );
    }
    options.configure(runner)
}

/// Apply the benchmark environment options, including direct rebuild for unit analysis.
pub fn configure_unit_benchmark<L>(runner: Runner<L, ()>) -> Runner<L, ()>
where
    L: Language + Send + Sync,
    L::Discriminant: Send + Sync,
{
    let options = Options::from_env();
    #[cfg(feature = "parallel")]
    let runner = {
        let mut runner = runner;
        if options.requests_direct()
            && (cfg!(any(
                feature = "deterministic",
                feature = "test-explanations"
            )) || runner.egraph.are_explanations_enabled())
        {
            eprintln!(
                "egg benchmark: direct rebuild is unavailable with explanations or deterministic ordering. Using serial propagation."
            );
            runner.egraph =
                core::mem::take(&mut runner.egraph).with_rebuild_mode(RebuildMode::Original);
        } else if let Some(mode) = options.rebuild {
            let graph = core::mem::take(&mut runner.egraph);
            runner.egraph = match mode {
                Rebuild::Serial => graph.with_rebuild_mode(RebuildMode::Original),
                Rebuild::Direct => graph.with_direct_rebuild(),
                Rebuild::DirectOneWorker => {
                    graph.with_direct_rebuild_worker_limit(NonZeroUsize::MIN)
                }
            };
        }
        runner
    };
    options.configure(runner)
}
