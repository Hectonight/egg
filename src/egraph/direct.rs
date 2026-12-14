use super::classes::LockedClasses;
use super::memo::MemoWriter;
use super::*;
use crate::unionfind::AtomicParents;
use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

pub(super) type DirectRebuild<L, N> = (fn(&mut EGraph<L, N>, NonZeroUsize) -> usize, NonZeroUsize);

impl<L: Language + Send + Sync> EGraph<L, ()> {
    /// Opts into direct concurrent congruence propagation during rebuild.
    /// The current Rayon pool supplies the worker count. Explanations and
    /// deterministic builds use the original rebuild.
    pub fn with_direct_rebuild(self) -> Self {
        self.with_direct_rebuild_worker_limit(NonZeroUsize::MAX)
    }

    /// Opts into direct rebuild with a cap on the number of worklist workers.
    pub fn with_direct_rebuild_worker_limit(self, limit: NonZeroUsize) -> Self {
        let mut graph = self.with_rebuild_mode(RebuildMode::Original);
        graph.class_cleanup = None;
        if !cfg!(feature = "deterministic") {
            graph.memo.enable_shards();
            graph.classes.enable_live();
            graph.unionfind.enable_atomic();
        }
        graph.direct_rebuild = Some((Self::process_direct_unions, limit));
        graph
    }

    fn process_direct_unions(&mut self, limit: NonZeroUsize) -> usize {
        if self.pending.is_empty() {
            return 0;
        }

        let started = self.rebuild_phase_times.is_some().then(Instant::now);
        self.clean = false;
        let Classes::Live(classes) = &mut self.classes else {
            unreachable!("direct rebuild requires live class storage");
        };
        let classes = classes.locked();
        let unionfind = self.unionfind.atomic_parents();
        let work = Worklist::new(core::mem::take(&mut self.pending));
        let memo = self.memo.parallel_writes();
        let nodes = &self.nodes;
        let run = || process_pending(&unionfind, &classes, nodes, memo.worker(), work.pop());
        let workers = if limit.get() == 1 {
            1
        } else {
            limit.get().min(rayon::current_num_threads())
        };
        let merged = if workers == 1 {
            run()
        } else {
            let merged = AtomicUsize::new(0);
            let local = rayon::in_place_scope(|scope| {
                for _ in 1..workers {
                    scope.spawn(|_| {
                        merged.fetch_add(run(), Ordering::Relaxed);
                    });
                }
                run()
            });
            local + merged.into_inner()
        };
        drop(memo);
        self.pending = work.state.into_inner().unwrap().pending;
        debug_assert!(self.pending.is_empty());
        classes.finish(merged);
        if let (Some(times), Some(start)) = (&mut self.rebuild_phase_times, started) {
            times.direct_worklist += start.elapsed();
        }
        merged
    }
}

fn process_pending<L: Language>(
    unionfind: &AtomicParents<'_>,
    classes: &LockedClasses<'_, EClass<L, ()>>,
    nodes: &[L],
    mut memo: MemoWriter<'_, L>,
    mut next: Option<(Id, ActiveJob<'_>)>,
) -> usize {
    let mut parents = Vec::new();
    let mut merged = 0;
    while let Some((id, job)) = next {
        let mut node = nodes[usize::from(id)].clone();
        // If a child root retires during this lookup, its merge requeues the
        // parent. The old root ID cannot overwrite the key for the new root.
        // Collisions on the old key still represent a valid equivalence.
        node.update_children(|child| unionfind.find(child));
        let previous = memo.insert(node, id);
        if let Some(previous) = previous {
            let (_, result) = unionfind.merge_with(
                previous,
                id,
                |id| classes.lock(id),
                |left, right| {
                    let keep_left = left.as_ref().unwrap().parents.len()
                        >= right.as_ref().unwrap().parents.len();
                    let (winner, loser) = if keep_left {
                        (left, right)
                    } else {
                        (right, left)
                    };
                    let winner = winner.as_mut().unwrap();
                    let loser = loser.take().unwrap();
                    parents.extend_from_slice(&loser.parents);
                    concat_vecs(&mut winner.nodes, loser.nodes);
                    concat_vecs(&mut winner.parents, loser.parents);
                    (keep_left, ())
                },
            );
            merged += usize::from(result.is_some());
        }
        next = job.finish_and_pop(&mut parents);
    }
    merged
}

struct Worklist {
    state: Mutex<WorklistState>,
    ready: Condvar,
}

struct WorklistState {
    pending: Vec<Id>,
    active: usize,
    waiting: usize,
    cancelled: bool,
}

impl Worklist {
    fn new(pending: Vec<Id>) -> Self {
        Self {
            state: Mutex::new(WorklistState {
                pending,
                active: 0,
                waiting: 0,
                cancelled: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn pop(&self) -> Option<(Id, ActiveJob<'_>)> {
        self.pop_locked(self.state.lock().unwrap())
    }

    fn pop_locked(&self, mut state: MutexGuard<'_, WorklistState>) -> Option<(Id, ActiveJob<'_>)> {
        while !state.cancelled {
            if let Some(id) = state.pending.pop() {
                state.active += 1;
                // The caller took one item. An awakened worker can take another
                // and continue waking workers while there is work to share.
                if state.waiting > 0 && !state.pending.is_empty() {
                    self.ready.notify_one();
                }
                return Some((
                    id,
                    ActiveJob {
                        work: self,
                        finished: false,
                    },
                ));
            }
            if state.active == 0 {
                break;
            }
            state.waiting += 1;
            state = self.ready.wait(state).unwrap();
            state.waiting -= 1;
        }
        None
    }
}

struct ActiveJob<'a> {
    work: &'a Worklist,
    finished: bool,
}

impl<'a> ActiveJob<'a> {
    fn finish_and_pop(mut self, parents: &mut Vec<Id>) -> Option<(Id, ActiveJob<'a>)> {
        let work = self.work;
        let mut state = work.state.lock().unwrap();
        state.pending.append(parents);
        state.active -= 1;
        self.finished = true;
        if state.waiting > 0 && state.active == 0 && state.pending.is_empty() {
            work.ready.notify_all();
        }
        work.pop_locked(state)
    }
}

impl Drop for ActiveJob<'_> {
    fn drop(&mut self) {
        if !self.finished {
            // A panic during processing must release workers waiting for work.
            let mut state = self
                .work
                .state
                .lock()
                .unwrap_or_else(|err| err.into_inner());
            state.cancelled = true;
            if state.waiting > 0 {
                self.work.ready.notify_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, sync::mpsc, thread};

    #[test]
    fn finishing_a_job_takes_the_newest_parent_and_wakes_a_waiter() {
        let first = Id::from(0);
        let older = Id::from(1);
        let newer = Id::from(2);
        let work = Worklist::new(vec![first]);
        let wait_for_idle_worker = || {
            let start = std::time::Instant::now();
            while work.state.lock().unwrap().waiting == 0 {
                assert!(
                    start.elapsed() < Duration::from_secs(2),
                    "worker did not park"
                );
                thread::yield_now();
            }
        };

        thread::scope(|scope| {
            let (id, job) = work.pop().unwrap();
            assert_eq!(id, first);
            let (took, taken) = mpsc::channel();
            let worker = &work;
            let waiter = scope.spawn(move || {
                let (id, job) = worker.pop().unwrap();
                took.send(id).unwrap();
                assert!(job.finish_and_pop(&mut Vec::new()).is_none());
            });
            wait_for_idle_worker();

            let (id, job) = job.finish_and_pop(&mut vec![older, newer]).unwrap();
            assert_eq!(id, newer);
            assert_eq!(taken.recv_timeout(Duration::from_secs(2)).unwrap(), older);
            wait_for_idle_worker();
            assert!(job.finish_and_pop(&mut Vec::new()).is_none());
            waiter.join().unwrap();
        });
    }

    thread_local! {
        static AFTER_CANONICALIZE: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    struct GatedNode(SymbolLang);

    impl Language for GatedNode {
        type Discriminant = <SymbolLang as Language>::Discriminant;

        fn discriminant(&self) -> Self::Discriminant {
            self.0.discriminant()
        }

        fn matches(&self, other: &Self) -> bool {
            self.0.matches(&other.0)
        }

        fn children(&self) -> &[Id] {
            self.0.children()
        }

        fn children_mut(&mut self) -> &mut [Id] {
            self.0.children_mut()
        }

        fn update_children<F: FnMut(Id) -> Id>(&mut self, f: F) {
            self.0.update_children(f);
            if let Some(pause) = AFTER_CANONICALIZE.take() {
                pause();
            }
        }
    }

    #[test]
    fn parent_is_revisited_if_child_loses_root_during_memo_insertion() {
        let mut graph = EGraph::<GatedNode, ()>::default();
        let a = graph.add(GatedNode(SymbolLang::leaf("a")));
        let b = graph.add(GatedNode(SymbolLang::leaf("b")));
        let parent = graph.add(GatedNode(SymbolLang::new("f", vec![a])));
        let other_parent = graph.add(GatedNode(SymbolLang::new("f", vec![b])));
        graph.classes.enable_live();
        let Classes::Live(classes) = &mut graph.classes else {
            unreachable!()
        };
        let classes = classes.locked();
        graph.unionfind.enable_atomic();
        let uf = graph.unionfind.atomic_parents();
        let work = Worklist::new(vec![parent, a]);
        let (_, merging_child) = work.pop().unwrap();
        graph.memo.enable_shards();
        let memo = graph.memo.parallel_writes();
        let (canonicalized, read) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let propagated = thread::scope(|scope| {
            let (uf, classes, work, memo, nodes) = (&uf, &classes, &work, &memo, &graph.nodes);
            let worker = scope.spawn(move || {
                AFTER_CANONICALIZE.set(Some(Box::new(move || {
                    canonicalized.send(()).unwrap();
                    wait.recv().unwrap();
                })));
                process_pending(uf, classes, nodes, memo.worker(), work.pop())
            });
            read.recv().unwrap();
            let (_, parents) = uf.merge_with(
                b,
                a,
                |id| classes.lock(id),
                |winner, loser| {
                    let mut loser = loser.take().unwrap();
                    let winner = winner.as_mut().unwrap();
                    let queued = loser.parents.clone();
                    winner.parents.append(&mut loser.parents);
                    winner.nodes.append(&mut loser.nodes);
                    (true, queued)
                },
            );
            let next = merging_child.finish_and_pop(&mut parents.unwrap());
            resume.send(()).unwrap();
            process_pending(uf, classes, nodes, memo.worker(), next) + worker.join().unwrap()
        });
        drop(memo);
        assert_eq!(graph.memo.len(), graph.memo.actual_len());
        assert_eq!(uf.find(parent), uf.find(other_parent));
        classes.finish(propagated + 1);
        assert_eq!(graph.classes.len(), 2);
    }

    #[cfg(all(
        feature = "serde-1",
        feature = "serde_json",
        not(feature = "deterministic")
    ))]
    #[test]
    fn live_storage_round_trips_with_the_original_format() {
        let mut graph = EGraph::<SymbolLang, ()>::default().with_direct_rebuild();
        let expr = "(f (g a) b)".parse().unwrap();
        let root = graph.add_expr(&expr);
        graph.rebuild();
        assert!(matches!(graph.memo, Memo::Sharded { .. }));
        assert!(matches!(graph.classes, Classes::Live(_)));
        assert_eq!(graph.clone().lookup_expr(&expr), Some(root));

        let saved = serde_json::to_value(&graph).unwrap();
        assert!(saved["memo"].is_array());
        assert!(saved["classes"].is_object());
        assert!(saved["unionfind"]["parents"].is_array());
        let mut restored: EGraph<SymbolLang, ()> = serde_json::from_value(saved).unwrap();
        assert!(matches!(restored.memo, Memo::Flat(_)));
        assert!(matches!(restored.classes, Classes::Flat(_)));
        assert_eq!(restored.rebuild(), 0);
        assert_eq!(restored.lookup_expr(&expr), Some(root));

        let graph = graph.with_rebuild_mode(RebuildMode::Original);
        assert!(matches!(graph.memo, Memo::Flat(_)));
        assert!(matches!(graph.classes, Classes::Flat(_)));
        assert_eq!(graph.lookup_expr(&expr), Some(root));
    }

    #[test]
    fn direct_worklist_matches_serial_for_shared_and_independent_parents() {
        let mut pending = EGraph::<SymbolLang, ()>::default();
        let groups: Vec<_> = (0..32)
            .map(|group| {
                let leaves =
                    [0, 1, 2].map(|i| pending.add(SymbolLang::leaf(format!("x{group}-{i}"))));
                let mut layer = leaves;
                for op in ["f", "g", "h", "k"] {
                    layer = layer.map(|child| pending.add(SymbolLang::new(op, vec![child])));
                }
                (leaves, layer)
            })
            .collect();
        for pair in groups.windows(2) {
            let [a, b, c] = pair[0].1;
            let [x, y, z] = pair[1].1;
            for children in [[a, x], [a, y], [b, z], [c, y]] {
                pending.add(SymbolLang::new("bridge", children.to_vec()));
            }
        }
        pending.rebuild();
        for &([a, b, c], _) in &groups {
            pending.union(a, b);
            pending.union(b, c);
        }
        let mut original = pending.clone();
        let expected = original.rebuild();
        assert_eq!(expected, 32 * 4 * 2 + 31 * 3);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        pool.install(|| {
            for limit in [NonZeroUsize::MIN, NonZeroUsize::MAX] {
                for _ in 0..6 {
                    let mut direct = pending.clone().with_direct_rebuild_worker_limit(limit);
                    assert_eq!(direct.rebuild(), expected);
                    assert_eq!(direct.total_size(), direct.memo.actual_len());
                    assert_eq!(direct.number_of_classes(), original.number_of_classes());
                    assert!(direct.check_memo());
                    let mut roots = HashMap::default();
                    for i in 0..direct.nodes.len() {
                        let id = Id::from(i);
                        assert_eq!(
                            *roots
                                .entry(original.find(id))
                                .or_insert_with(|| direct.find(id)),
                            direct.find(id)
                        );
                    }
                    assert_eq!(direct.rebuild(), 0);
                    let new_node = direct.add(SymbolLang::leaf("after rebuild"));
                    let other = direct.add(SymbolLang::leaf("also after rebuild"));
                    let f =
                        [new_node, other].map(|id| direct.add(SymbolLang::new("fresh", vec![id])));
                    assert_eq!(direct.rebuild(), 0);
                    assert_eq!(direct.find(new_node), new_node);
                    direct.union(new_node, other);
                    assert_eq!(direct.rebuild(), 1);
                    assert_eq!(direct.find(f[0]), direct.find(f[1]));
                    let class_count = direct.number_of_classes();
                    assert_eq!(direct.classes().count(), class_count);
                    assert_eq!(direct.classes_mut().len(), class_count);
                    if !cfg!(feature = "deterministic") {
                        assert!(matches!(direct.classes, Classes::Live(_)));
                    }
                }
            }
        });
    }

    #[test]
    fn direct_worklist_falls_back_for_explanations_and_deterministic_builds() {
        let graph = EGraph::<SymbolLang, ()>::default().with_direct_rebuild();
        let mut graph = if cfg!(feature = "deterministic") {
            graph
        } else {
            graph.with_explanations_enabled()
        };
        let a = graph.add(SymbolLang::leaf("a"));
        let b = graph.add(SymbolLang::leaf("b"));
        let fa = graph.add(SymbolLang::new("f", vec![a]));
        let fb = graph.add(SymbolLang::new("f", vec![b]));
        graph.union_trusted(a, b, "a equals b");
        graph.direct_rebuild = Some((
            |_, _| panic!("direct rebuild ran instead of serial fallback"),
            NonZeroUsize::MAX,
        ));
        assert_eq!(graph.rebuild(), 1);
        assert_eq!(graph.find(fa), graph.find(fb));
        assert!(
            graph
                .with_rebuild_mode(RebuildMode::Original)
                .direct_rebuild
                .is_none()
        );
    }
}
