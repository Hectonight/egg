use core::num::NonZeroUsize;
use core::ops::Range;

use rayon::prelude::*;

use super::*;

/// A [`RewriteScheduler`] that distributes whole pattern searches and chunks
/// of large pattern searches across Rayon workers.
///
/// With at least 256 candidate e-classes across eligible rules and multiple
/// jobs, the default scheduler runs a parallel batch. Rules with at least
/// 256 candidates are split into chunks of up to 128. Other concrete-root
/// patterns join the batch as whole-rule jobs. Searchers without a concrete
/// [`Pattern`] root run serially. Rewrite application and rebuilding are serial.
/// Select this scheduler with [`Runner::with_scheduler`].
#[derive(Debug)]
pub struct ChunkedSearchScheduler {
    min_candidates: NonZeroUsize,
    chunk_size: NonZeroUsize,
}

impl ChunkedSearchScheduler {
    /// Set the minimum candidate count for a parallel batch or a split rule,
    /// and the maximum candidates per chunk of a split rule. A batch must have
    /// at least two jobs to run in parallel.
    pub fn new(min_candidates: NonZeroUsize, chunk_size: NonZeroUsize) -> Self {
        Self {
            min_candidates,
            chunk_size,
        }
    }

    /// Return whether one rule has enough candidates to create multiple chunks.
    fn should_split(&self, candidates: usize) -> bool {
        candidates >= self.min_candidates.get() && candidates > self.chunk_size.get()
    }

    /// Return whether the candidate count justifies dispatching at least two jobs.
    /// Two rules can supply one job each. A single rule must split to supply two.
    fn should_dispatch(&self, total: usize, nonempty_rules: usize, largest: usize) -> bool {
        total >= self.min_candidates.get() && (nonempty_rules >= 2 || self.should_split(largest))
    }
}

impl Default for ChunkedSearchScheduler {
    /// Use a minimum of 256 candidates and a maximum of 128 candidates per chunk.
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(256).unwrap(),
            NonZeroUsize::new(128).unwrap(),
        )
    }
}

enum JobCandidates<I> {
    // Whole-rule jobs can read directly from the operator index iterator.
    Whole(I),
    // Chunk jobs point into the shared vector of candidate IDs.
    Chunk(Range<usize>),
}

impl<L, N> RewriteScheduler<L, N> for ChunkedSearchScheduler
where
    L: Language + Send + Sync,
    L::Discriminant: Send + Sync,
    N: Analysis<L> + Send + Sync,
    N::Data: Send + Sync,
{
    /// Search the current e-graph and return left-hand-side matches in rewrite order.
    ///
    /// Use the root operator index to plan whole-rule and chunk jobs. Each job
    /// delegates exact matching to `Pattern::search_eclasses_with_limit`.
    /// Propagate runner limit errors so the runner can skip applying the rules.
    fn search_rewrites<'a>(
        &mut self,
        iteration: usize,
        egraph: &EGraph<L, N>,
        rewrites: &[&'a Rewrite<L, N>],
        limits: &RunnerLimits,
    ) -> RunnerResult<Vec<Vec<SearchMatches<'a, L>>>> {
        if rayon::current_num_threads() == 1 {
            // With one worker, skip the overhead of planning a batch.
            return SimpleScheduler.search_rewrites(iteration, egraph, rewrites, limits);
        }

        let mut total = 0usize;
        let mut largest = 0;
        let mut nonempty_rules = 0;
        // Count IDs to reserve space for the rules that will be split.
        let mut split_candidates = 0;
        // Plan from candidate counts before running any pattern searches.
        let indexed: Vec<_> = rewrites
            .iter()
            .map(|rewrite| {
                let pattern = rewrite.searcher.as_pattern()?;
                let op = pattern.root_operator()?;
                let ids = egraph.classes_for_op(&op);
                if let Some(ids) = &ids {
                    let count = ids.len();
                    total = total.saturating_add(count);
                    largest = largest.max(count);
                    nonempty_rules += usize::from(count > 0);
                    if self.should_split(count) {
                        split_candidates += count;
                    }
                }
                Some((pattern, ids))
            })
            .collect();
        let parallel = self.should_dispatch(total, nonempty_rules, largest);

        let mut matches = Vec::with_capacity(rewrites.len());
        let mut jobs = Vec::new();
        let mut chunk_ids = Vec::with_capacity(split_candidates);
        // Keep one match slot per rewrite. Queued jobs fill their slots after Rayon joins.
        for (rule_index, (rewrite, plan)) in rewrites.iter().zip(indexed).enumerate() {
            let rule_matches = match plan {
                Some((pattern, Some(ids))) if parallel && self.should_split(ids.len()) => {
                    // Ranges let all chunks share one backing allocation.
                    let start = chunk_ids.len();
                    chunk_ids.extend(ids);
                    let end = chunk_ids.len();
                    let chunk_size = self.chunk_size.get();
                    jobs.extend((start..end).step_by(chunk_size).map(|start| {
                        let range = start..start.saturating_add(chunk_size).min(end);
                        (rule_index, pattern, JobCandidates::Chunk(range))
                    }));
                    matches.push(Vec::new());
                    continue;
                }
                Some((pattern, Some(ids))) if parallel && ids.len() > 0 => {
                    jobs.push((rule_index, pattern, JobCandidates::Whole(ids)));
                    matches.push(Vec::new());
                    continue;
                }
                Some((pattern, Some(ids))) => {
                    pattern.search_eclasses_with_limit(egraph, ids, usize::MAX)
                }
                // A concrete root with no index entry has no candidates.
                Some((_, None)) => Vec::new(),
                // Variable roots and custom searchers use their own search path.
                None => rewrite.search(egraph),
            };

            matches.push(rule_matches);
            limits.check_limits(iteration, egraph)?;
        }

        if jobs.is_empty() {
            return Ok(matches);
        }

        // Collection preserves the job list's order even when jobs finish out of order.
        let results = jobs
            .into_par_iter()
            .map(|(rule_index, pattern, candidates)| {
                // Check runner limits at job boundaries. The matcher runs to completion.
                limits.check_limits(iteration, egraph)?;
                let found = match candidates {
                    JobCandidates::Whole(ids) => {
                        pattern.search_eclasses_with_limit(egraph, ids, usize::MAX)
                    }
                    JobCandidates::Chunk(range) => pattern.search_eclasses_with_limit(
                        egraph,
                        chunk_ids[range].iter().copied(),
                        usize::MAX,
                    ),
                };
                limits.check_limits(iteration, egraph)?;
                Ok((rule_index, found))
            })
            .collect::<RunnerResult<Vec<_>>>()?;

        for (rule_index, found) in results {
            let rule_matches = &mut matches[rule_index];
            if rule_matches.is_empty() {
                // Reuse the first nonempty job's vector when the rule slot is empty.
                *rule_matches = found;
            } else {
                rule_matches.extend(found);
            }
        }
        Ok(matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Graph = EGraph<SymbolLang, ()>;
    type Rule = Rewrite<SymbolLang, ()>;

    fn pool(threads: usize) -> rayon::ThreadPool {
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .unwrap()
    }

    #[test]
    fn split_requires_minimum_and_multiple_chunks() {
        let scheduler = ChunkedSearchScheduler::default();
        assert!(!scheduler.should_split(255));
        assert!(scheduler.should_split(256));
        assert!(scheduler.should_split(257));

        let scheduler = ChunkedSearchScheduler::new(2.try_into().unwrap(), 3.try_into().unwrap());
        assert!(!scheduler.should_split(3));
        assert!(scheduler.should_split(4));
    }

    #[test]
    fn dispatch_counts_whole_rules_and_chunks() {
        let scheduler = ChunkedSearchScheduler::default();
        assert!(!scheduler.should_dispatch(255, 2, 128));
        assert!(scheduler.should_dispatch(256, 2, 128));
        assert!(scheduler.should_dispatch(256, 1, 256));

        let wide_chunks =
            ChunkedSearchScheduler::new(256.try_into().unwrap(), 512.try_into().unwrap());
        assert!(!wide_chunks.should_dispatch(256, 1, 256));
        assert!(wide_chunks.should_dispatch(257, 2, 256));
    }

    // Exposing a PatternAst for printing or proofs does not opt into Pattern's search.
    struct SkipPattern(Pattern<SymbolLang>);

    impl Searcher<SymbolLang, ()> for SkipPattern {
        fn search_eclass_with_limit(
            &self,
            _: &Graph,
            _: Id,
            _: usize,
        ) -> Option<SearchMatches<'_, SymbolLang>> {
            panic!("custom whole-graph search should not be replaced")
        }

        fn search_with_limit(&self, _: &Graph, _: usize) -> Vec<SearchMatches<'_, SymbolLang>> {
            Vec::new()
        }

        fn get_pattern_ast(&self) -> Option<&PatternAst<SymbolLang>> {
            Some(&self.0.ast)
        }

        fn vars(&self) -> Vec<Var> {
            self.0.vars()
        }
    }

    #[test]
    fn ordered_matches_agree_with_serial() {
        let mut graph = Graph::default();
        for index in 0..=256 {
            graph.add_expr(&format!("(f x{index})").parse().unwrap());
            graph.add_expr(&format!("(g x{index})").parse().unwrap());
        }
        // Put two matching f nodes in one e-class to exercise multiple substitutions.
        let first = graph.add_expr(&"(f x0)".parse().unwrap());
        let other = graph.add_expr(&"(f other)".parse().unwrap());
        graph.union(first, other);
        graph.add_expr(&"(small x0)".parse().unwrap());
        graph.rebuild();
        let rules: [Rule; 6] = [
            rewrite!("f"; "(f ?x)" => "(f-out ?x)"),
            rewrite!("small"; "(small ?x)" => "?x"),
            rewrite!("missing"; "(missing ?x)" => "?x"),
            rewrite!("g"; "(g ?x)" => "(g-out ?x)"),
            rewrite!("variable"; "?x" => "?x"),
            Rewrite::new(
                "custom",
                SkipPattern("(f ?x)".parse().unwrap()),
                "?x".parse::<Pattern<SymbolLang>>().unwrap(),
            )
            .unwrap(),
        ];
        let rules = rules.iter().collect::<Vec<_>>();
        let mut runner = Runner::<SymbolLang, ()>::default();
        runner.try_start();
        let limits = &runner.limits;
        let expected = SimpleScheduler
            .search_rewrites(0, &graph, &rules, limits)
            .unwrap();
        assert_eq!(expected[0].len(), 257);
        assert!(expected[0].iter().any(|found| found.substs.len() == 2));
        assert_eq!(expected[1].len(), 1);
        assert!(expected[2].is_empty());
        assert_eq!(expected[3].len(), 257);
        assert_eq!(expected[4].len(), graph.number_of_classes());
        assert!(expected[5].is_empty());

        // Wide chunks keep these rules whole while still allowing a parallel batch.
        let whole_rules =
            ChunkedSearchScheduler::new(256.try_into().unwrap(), 512.try_into().unwrap());
        for (threads, mut scheduler) in [
            (1, ChunkedSearchScheduler::default()),
            (2, ChunkedSearchScheduler::default()),
            (2, whole_rules),
        ] {
            let actual = pool(threads).install(|| {
                scheduler
                    .search_rewrites(0, &graph, &rules, limits)
                    .unwrap()
            });
            assert_eq!(actual.len(), expected.len());
            for (actual, expected) in actual.iter().zip(&expected) {
                assert_eq!(actual.len(), expected.len());
                for (actual, expected) in actual.iter().zip(expected) {
                    assert_eq!(actual.eclass, expected.eclass);
                    assert_eq!(actual.substs, expected.substs);
                    assert_eq!(actual.ast, expected.ast);
                }
            }
        }
    }

    #[test]
    fn saturation_and_explanation_agree_with_serial() {
        let rules: [Rule; 2] = [
            rewrite!("f-to-g"; "(f ?x)" => "(g ?x)"),
            rewrite!("g-to-value"; "(g ?x)" => "?x"),
        ];
        let roots = ["(f a)", "(f b)", "(f c)"].map(|expr| expr.parse().unwrap());
        let value = "a".parse().unwrap();
        let make_runner = || {
            let runner = Runner::<SymbolLang, ()>::default().with_explanations_enabled();
            roots
                .iter()
                .fold(runner, |runner, expr| runner.with_expr(expr))
        };
        let result = |mut runner: Runner<SymbolLang, ()>| {
            assert!(matches!(runner.stop_reason, Some(StopReason::Saturated)));
            let mut proof = runner.explain_equivalence(&roots[0], &value);
            proof.check_proof(&rules);
            (
                runner.iterations.len(),
                runner.egraph.number_of_classes(),
                runner.egraph.total_size(),
                proof.get_flat_string(),
            )
        };
        let serial = result(make_runner().with_scheduler(SimpleScheduler).run(&rules));
        let parallel = pool(2).install(|| {
            let scheduler =
                ChunkedSearchScheduler::new(2.try_into().unwrap(), 2.try_into().unwrap());
            result(make_runner().with_scheduler(scheduler).run(&rules))
        });
        assert_eq!(parallel, serial);
    }

    #[test]
    fn limit_during_search_prevents_application() {
        let rules: [Rule; 1] = [rewrite!("f-to-g"; "(f ?x)" => "(g ?x)")];
        pool(2).install(|| {
            let runner = Runner::<SymbolLang, ()>::default()
                .with_expr(&"(f a)".parse().unwrap())
                .with_expr(&"(f b)".parse().unwrap())
                .with_scheduler(ChunkedSearchScheduler::new(
                    2.try_into().unwrap(),
                    1.try_into().unwrap(),
                ))
                .with_hook(|runner| {
                    // Lower the limit after the runner's initial check so the
                    // scheduler encounters it during search.
                    runner.limits.node_limit = 0;
                    Ok(())
                })
                .run(&rules);
            assert!(matches!(runner.stop_reason, Some(StopReason::NodeLimit(4))));
            assert!(runner.iterations[0].applied.is_empty());
            assert!(
                runner
                    .egraph
                    .lookup_expr(&"(g a)".parse().unwrap())
                    .is_none()
            );
        });
    }
}
