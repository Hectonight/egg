use crate::no_std_prelude::*;
use crate::*;
use core::{
    borrow::BorrowMut,
    fmt::{self, Debug, Display},
    marker::PhantomData,
};

#[cfg(feature = "serde-1")]
use serde::{Deserialize, Serialize};

use log::*;

mod classes;
#[cfg(feature = "parallel")]
mod direct;
mod memo;

pub(crate) use classes::Classes;
use memo::Memo;

/// Selects how rebuild cleans up e-classes after processing pending unions.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ClassCleanupMode {
    /// Use the original serial cleanup.
    #[default]
    Original,
    /// Clean up chunks of e-classes sequentially.
    ChunkedSerial,
    /// Clean up independent chunks of e-classes with Rayon.
    ChunkedParallel,
}

#[cfg(feature = "parallel")]
type ClassCleanup<L, N> = fn(&mut EGraph<L, N>) -> usize;

#[cfg(feature = "parallel")]
const CLASS_CLEANUP_CHUNK_SIZE: usize = 1024;

/// Selects how rebuild discovers and merges congruent e-classes.
///
/// The batched modes are experimental and apply to graphs with unit analysis
/// and explanations disabled.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RebuildMode {
    /// Process pending nodes and commit congruences one at a time.
    #[default]
    Original,
    /// Collect congruences in rounds and merge each batch with a serial union-find.
    BatchedSerial,
    /// Collect congruences in rounds and merge each batch with a parallel union-find.
    BatchedParallel,
}

/// Selects how disjoint groups of e-classes combine their records during rebuild.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GroupedCommit {
    /// Combine the groups sequentially.
    Serial,
    /// Combine independent groups with Rayon.
    Parallel,
}

/// Cumulative time in the two main phases of rebuild.
#[cfg(feature = "parallel")]
#[derive(Clone, Copy, Debug, Default)]
pub struct RebuildPhaseTimes {
    /// Time processing pending congruences and analysis updates.
    pub process_unions: Duration,
    /// Time canonicalizing and deduplicating e-classes and refreshing the operator index.
    pub rebuild_classes: Duration,
    /// Time converting into direct rebuild storage. Persistent storage leaves this at zero.
    pub direct_prepare: Duration,
    /// Time running the direct rebuild worklist, including worker startup and join.
    pub direct_worklist: Duration,
    /// Time converting out of direct rebuild storage. Persistent storage leaves this at zero.
    pub direct_restore: Duration,
}

#[cfg(feature = "parallel")]
struct MergeGroup {
    winner: Id,
    losers: Vec<Id>,
}

#[cfg(feature = "parallel")]
type CommitGroups<L, N> = fn(&mut EGraph<L, N>, Vec<MergeGroup>) -> usize;

#[cfg(feature = "parallel")]
struct ClassMerge<L> {
    group: MergeGroup,
    nodes: Vec<L>,
    parents: Vec<Id>,
    first_new_parent: usize,
    losing_classes: Vec<EClass<L, ()>>,
}

#[cfg(feature = "parallel")]
impl<L> ClassMerge<L> {
    fn combine(&mut self) {
        for class in self.losing_classes.drain(..) {
            concat_vecs(&mut self.nodes, class.nodes);
            self.parents.extend(class.parents);
        }
    }
}

/** A data structure to keep track of equalities between expressions.

Check out the [background tutorial](crate::tutorials::_01_background)
for more information on e-graphs in general.

# E-graphs in `egg`

In `egg`, the main types associated with e-graphs are
[`EGraph`], [`EClass`], [`Language`], and [`Id`].

[`EGraph`] and [`EClass`] are all generic over a
[`Language`], meaning that types actually floating around in the
egraph are all user-defined.
In particular, the e-nodes are elements of your [`Language`].
[`EGraph`]s and [`EClass`]es are additionally parameterized by some
[`Analysis`], abritrary data associated with each e-class.

Many methods of [`EGraph`] deal with [`Id`]s, which represent e-classes.
Because eclasses are frequently merged, many [`Id`]s will refer to the
same e-class.

You can use the `egraph[id]` syntax to get an [`EClass`] from an [`Id`], because
[`EGraph`] implements
`Index` and `IndexMut`.

Enabling the `serde-1` feature on this crate will allow you to
de/serialize [`EGraph`]s using [`serde`](https://serde.rs/).
You must call [`EGraph::rebuild`] after deserializing an e-graph!

[`add`]: EGraph::add()
[`union`]: EGraph::union()
[`rebuild`]: EGraph::rebuild()
[equivalence relation]: https://en.wikipedia.org/wiki/Equivalence_relation
[congruence relation]: https://en.wikipedia.org/wiki/Congruence_relation
[dot]: Dot
[extract]: Extractor
[sound]: https://itinerarium.github.io/phoneme-synthesis/?w=/'igraf/
**/
#[derive(Clone)]
#[cfg_attr(feature = "serde-1", derive(Serialize, Deserialize))]
pub struct EGraph<L: Language, N: Analysis<L>> {
    /// The `Analysis` given when creating this `EGraph`.
    pub analysis: N,
    /// The `Explain` used to explain equivalences in this `EGraph`.
    pub(crate) explain: Option<Explain<L>>,
    unionfind: UnionFind,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip))]
    rebuild_mode: RebuildMode,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip))]
    rebuild_batch_merge_time: Duration,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip, default = "Option::default"))]
    commit_groups: Option<CommitGroups<L, N>>,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip, default = "Option::default"))]
    direct_rebuild: Option<direct::DirectRebuild<L, N>>,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip, default = "Option::default"))]
    class_cleanup: Option<ClassCleanup<L, N>>,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip))]
    rebuild_batch_commit_time: Duration,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip))]
    rebuild_class_merge_time: Duration,
    #[cfg(feature = "parallel")]
    #[cfg_attr(feature = "serde-1", serde(skip))]
    rebuild_phase_times: Option<RebuildPhaseTimes>,
    /// Stores the original node represented by each non-canonical id
    nodes: Vec<L>,
    /// Stores each enode's `Id`, not the `Id` of the eclass.
    /// Enodes in the memo are canonicalized at each rebuild, but after rebuilding new
    /// unions can cause them to become out of date.
    memo: Memo<L>,
    /// Nodes which need to be processed for rebuilding. The `Id` is the `Id` of the enode,
    /// not the canonical id of the eclass.
    pending: Vec<Id>,
    analysis_pending: UniqueQueue<Id>,
    #[cfg_attr(
        feature = "serde-1",
        serde(bound(
            serialize = "N::Data: Serialize",
            deserialize = "N::Data: for<'a> Deserialize<'a>",
        ))
    )]
    pub(crate) classes: Classes<EClass<L, N::Data>>,
    #[cfg_attr(feature = "serde-1", serde(skip))]
    #[cfg_attr(feature = "serde-1", serde(default = "default_classes_by_op"))]
    classes_by_op: HashMap<L::Discriminant, HashSet<Id>>,
    /// Whether or not reading operation are allowed on this e-graph.
    /// Mutating operations will set this to `false`, and
    /// [`EGraph::rebuild`] will set it to true.
    /// Reading operations require this to be `true`.
    /// Only manually set it if you know what you're doing.
    #[cfg_attr(feature = "serde-1", serde(skip))]
    pub clean: bool,
}

#[cfg(feature = "serde-1")]
fn default_classes_by_op<K>() -> HashMap<K, HashSet<Id>> {
    HashMap::default()
}

impl<L: Language, N: Analysis<L> + Default> Default for EGraph<L, N> {
    fn default() -> Self {
        Self::new(N::default())
    }
}

#[cfg(feature = "parallel")]
impl<L: Language> EGraph<L, ()> {
    /// Selects the rebuild mode and resets the cumulative rebuild timers.
    ///
    /// This also clears any grouped commit strategy.
    /// Graphs with explanations enabled always use the original rebuild.
    pub fn with_rebuild_mode(mut self, mode: RebuildMode) -> Self {
        if self.direct_rebuild.is_some() {
            self.memo = Memo::Flat(core::mem::take(&mut self.memo).into_flat());
            self.classes = Classes::Flat(core::mem::take(&mut self.classes).into_flat());
            self.unionfind = core::mem::take(&mut self.unionfind).into_serial();
        }
        self.rebuild_mode = mode;
        self.rebuild_batch_merge_time = Duration::ZERO;
        self.commit_groups = None;
        self.direct_rebuild = None;
        self.rebuild_batch_commit_time = Duration::ZERO;
        self.rebuild_class_merge_time = Duration::ZERO;
        self
    }

    /// Returns the cumulative time spent merging pairs in the temporary union-find.
    ///
    /// This excludes union-find allocation, grouping, and e-graph commits.
    pub fn rebuild_batch_merge_time(&self) -> Duration {
        self.rebuild_batch_merge_time
    }

    /// Returns the cumulative time committing batches to the live e-graph.
    ///
    /// For grouped commits, this includes taking the class records, combining
    /// them, and publishing the results.
    pub fn rebuild_batch_commit_time(&self) -> Duration {
        self.rebuild_batch_commit_time
    }

    /// Returns the cumulative time combining owned class records in grouped commits.
    pub fn rebuild_class_merge_time(&self) -> Duration {
        self.rebuild_class_merge_time
    }
}

#[cfg(feature = "parallel")]
impl<L: Language + Send> EGraph<L, ()> {
    /// Opts into batched rebuild with the locking union-find and grouped commits.
    ///
    /// Graphs with explanations enabled always use the original rebuild.
    pub fn with_grouped_rebuild(self, commit: GroupedCommit) -> Self {
        let mut graph = self.with_rebuild_mode(RebuildMode::BatchedParallel);
        graph.commit_groups = Some(match commit {
            GroupedCommit::Serial => Self::commit_owned_groups::<false>,
            GroupedCommit::Parallel => Self::commit_owned_groups::<true>,
        });
        graph
    }

    fn commit_owned_groups<const PARALLEL: bool>(&mut self, groups: Vec<MergeGroup>) -> usize {
        use rayon::prelude::*;

        self.clean = false;
        let mut work = Vec::with_capacity(groups.len());
        for group in groups {
            let winner = self.classes.get_mut(&group.winner).unwrap();
            let nodes = core::mem::take(&mut winner.nodes);
            let parents = core::mem::take(&mut winner.parents);
            let first_new_parent = parents.len();
            let losing_classes = group
                .losers
                .iter()
                .map(|loser| {
                    #[allow(deprecated)]
                    self.classes.remove(loser).unwrap()
                })
                .collect();
            work.push(ClassMerge {
                group,
                nodes,
                parents,
                first_new_parent,
                losing_classes,
            });
        }

        let start = Instant::now();
        if PARALLEL && work.len() > 1 {
            work.par_iter_mut().for_each(ClassMerge::combine);
        } else {
            work.iter_mut().for_each(ClassMerge::combine);
        }
        self.rebuild_class_merge_time += start.elapsed();

        let mut n_unions = 0;
        for job in work {
            let winner = self.classes.get_mut(&job.group.winner).unwrap();
            winner.nodes = job.nodes;
            self.pending
                .extend_from_slice(&job.parents[job.first_new_parent..]);
            winner.parents = job.parents;
            for loser in job.group.losers {
                self.unionfind.union(job.group.winner, loser);
                n_unions += 1;
            }
        }
        n_unions
    }
}

// manual debug impl to avoid L: Language bound on EGraph defn
impl<L: Language, N: Analysis<L>> Debug for EGraph<L, N> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("EGraph")
            .field("memo", &self.memo)
            .field("classes", &self.classes)
            .finish()
    }
}

impl<L: Language, N: Analysis<L>> EGraph<L, N> {
    /// Creates a new, empty `EGraph` with the given `Analysis`
    pub fn new(analysis: N) -> Self {
        Self {
            analysis,
            classes: Default::default(),
            unionfind: Default::default(),
            #[cfg(feature = "parallel")]
            rebuild_mode: RebuildMode::Original,
            #[cfg(feature = "parallel")]
            rebuild_batch_merge_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            commit_groups: None,
            #[cfg(feature = "parallel")]
            direct_rebuild: None,
            #[cfg(feature = "parallel")]
            class_cleanup: None,
            #[cfg(feature = "parallel")]
            rebuild_batch_commit_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            rebuild_class_merge_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            rebuild_phase_times: None,
            nodes: Default::default(),
            clean: false,
            explain: None,
            pending: Default::default(),
            memo: Default::default(),
            analysis_pending: Default::default(),
            classes_by_op: Default::default(),
        }
    }

    /// Enables timing of the two rebuild phases and resets the accumulated times.
    #[cfg(feature = "parallel")]
    pub fn enable_rebuild_phase_timing(&mut self) {
        self.rebuild_phase_times = Some(RebuildPhaseTimes::default());
    }

    /// Returns the accumulated rebuild phase timings if timing is enabled.
    #[cfg(feature = "parallel")]
    pub fn rebuild_phase_times(&self) -> Option<RebuildPhaseTimes> {
        self.rebuild_phase_times
    }

    /// Returns an iterator over the eclasses in the egraph.
    pub fn classes(&self) -> impl ExactSizeIterator<Item = &EClass<L, N::Data>> {
        self.classes.values()
    }

    /// Returns an mutating iterator over the eclasses in the egraph.
    pub fn classes_mut(&mut self) -> impl ExactSizeIterator<Item = &mut EClass<L, N::Data>> {
        self.classes.values_mut()
    }

    /// Returns an iterator over the eclasses that contain a given op.
    /// Its `len()` gives the candidate count without visiting the IDs.
    pub fn classes_for_op(
        &self,
        op: &L::Discriminant,
    ) -> Option<impl ExactSizeIterator<Item = Id> + '_ + use<'_, L, N>> {
        self.classes_by_op.get(op).map(|s| s.iter().copied())
    }

    /// Exposes the actual nodes in the egraph.
    ///
    /// Un-canonical id's can be used to index into this.
    /// In normal circumstances, you should not need to use this.
    pub fn nodes(&self) -> &[L] {
        &self.nodes
    }

    /// Returns `true` if the egraph is empty
    /// # Example
    /// ```
    /// use egg::{*, SymbolLang as S};
    /// let mut egraph = EGraph::<S, ()>::default();
    /// assert!(egraph.is_empty());
    /// egraph.add(S::leaf("foo"));
    /// assert!(!egraph.is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.memo.len() == 0
    }

    /// Returns the number of enodes in the `EGraph`.
    ///
    /// Actually returns the size of the hashcons index.
    /// # Example
    /// ```
    /// use egg::{*, SymbolLang as S};
    /// let mut egraph = EGraph::<S, ()>::default();
    /// let x = egraph.add(S::leaf("x"));
    /// let y = egraph.add(S::leaf("y"));
    /// // only one eclass
    /// egraph.union(x, y);
    /// egraph.rebuild();
    ///
    /// assert_eq!(egraph.total_size(), 2);
    /// assert_eq!(egraph.number_of_classes(), 1);
    /// ```
    pub fn total_size(&self) -> usize {
        self.memo.len()
    }

    /// Iterates over the classes, returning the total number of nodes.
    pub fn total_number_of_nodes(&self) -> usize {
        self.classes().map(|c| c.len()).sum()
    }

    /// Returns the number of eclasses in the egraph.
    pub fn number_of_classes(&self) -> usize {
        self.classes.len()
    }

    /// Enable explanations for this `EGraph`.
    /// This allows the egraph to explain why two expressions are
    /// equivalent with the [`explain_equivalence`](EGraph::explain_equivalence) function.
    pub fn with_explanations_enabled(mut self) -> Self {
        if self.explain.is_some() {
            return self;
        }
        if self.total_size() > 0 {
            panic!("Need to set explanations enabled before adding any expressions to the egraph.");
        }
        self.explain = Some(Explain::new());
        self
    }

    /// By default, egg runs a greedy algorithm to reduce the size of resulting explanations (without complexity overhead).
    /// Use this function to turn this algorithm off.
    pub fn without_explanation_length_optimization(mut self) -> Self {
        if let Some(explain) = &mut self.explain {
            explain.optimize_explanation_lengths = false;
            self
        } else {
            panic!("Need to set explanations enabled before setting length optimization.");
        }
    }

    /// By default, egg runs a greedy algorithm to reduce the size of resulting explanations (without complexity overhead).
    /// Use this function to turn this algorithm on again if you have turned it off.
    pub fn with_explanation_length_optimization(mut self) -> Self {
        if let Some(explain) = &mut self.explain {
            explain.optimize_explanation_lengths = true;
            self
        } else {
            panic!("Need to set explanations enabled before setting length optimization.");
        }
    }

    /// Make a copy of the egraph with the same nodes, but no unions between them.
    pub fn copy_without_unions(&self, analysis: N) -> Self {
        if self.explain.is_none() {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get a copied egraph without unions"
            );
        }
        let mut egraph = Self::new(analysis);
        for node in &self.nodes {
            egraph.add(node.clone());
        }
        egraph
    }

    /// Performs the union between two egraphs.
    pub fn egraph_union(&mut self, other: &EGraph<L, N>) {
        let right_unions = other.get_union_equalities();
        for (left, right, why) in right_unions {
            self.union_instantiations(
                &other.id_to_pattern(left, &Default::default()).0.ast,
                &other.id_to_pattern(right, &Default::default()).0.ast,
                &Default::default(),
                why,
            );
        }
        self.rebuild();
    }

    fn from_enodes(enodes: Vec<(L, Id)>, analysis: N) -> Self {
        let mut egraph = Self::new(analysis);
        let mut ids: HashMap<Id, Id> = Default::default();

        loop {
            let mut did_something = false;

            for (enode, id) in &enodes {
                let valid = enode.children().iter().all(|c| ids.contains_key(c));
                if !valid {
                    continue;
                }

                let mut enode = enode.clone().map_children(|c| ids[&c]);

                if egraph.lookup(&mut enode).is_some() {
                    continue;
                }

                let added = egraph.add(enode);
                if let Some(existing) = ids.get(id) {
                    egraph.union(*existing, added);
                } else {
                    ids.insert(*id, added);
                }

                did_something = true;
            }

            if !did_something {
                break;
            }
        }

        egraph
    }

    /// A intersection algorithm between two egraphs.
    /// The intersection is correct for all terms that are equal in both egraphs.
    /// Be wary, though, because terms which are not represented in both egraphs
    /// are not captured in the intersection.
    /// The runtime of this algorithm is O(|E1| * |E2|), where |E1| and |E2| are the number of enodes in each egraph.
    pub fn egraph_intersect(&self, other: &EGraph<L, N>, analysis: N) -> EGraph<L, N> {
        let mut product_map: HashMap<(Id, Id), Id> = Default::default();
        let mut enodes = vec![];

        for class1 in self.classes() {
            for class2 in other.classes() {
                self.intersect_classes(other, &mut enodes, class1.id, class2.id, &mut product_map);
            }
        }

        Self::from_enodes(enodes, analysis)
    }

    fn get_product_id(class1: Id, class2: Id, product_map: &mut HashMap<(Id, Id), Id>) -> Id {
        if let Some(id) = product_map.get(&(class1, class2)) {
            *id
        } else {
            let id = Id::from(product_map.len());
            product_map.insert((class1, class2), id);
            id
        }
    }

    fn intersect_classes(
        &self,
        other: &EGraph<L, N>,
        res: &mut Vec<(L, Id)>,
        class1: Id,
        class2: Id,
        product_map: &mut HashMap<(Id, Id), Id>,
    ) {
        let res_id = Self::get_product_id(class1, class2, product_map);
        for node1 in &self.classes[&class1].nodes {
            for node2 in &other.classes[&class2].nodes {
                if node1.matches(node2) {
                    let children1 = node1.children();
                    let children2 = node2.children();
                    let mut new_node = node1.clone();
                    let children = new_node.children_mut();
                    for (i, (child1, child2)) in children1.iter().zip(children2.iter()).enumerate()
                    {
                        let prod = Self::get_product_id(
                            self.find(*child1),
                            other.find(*child2),
                            product_map,
                        );
                        children[i] = prod;
                    }

                    res.push((new_node, res_id));
                }
            }
        }
    }

    /// Pick a representative term for a given Id.
    ///
    /// Calling this function on an uncanonical `Id` returns a representative based on the how it
    /// was obtained (see [`add_uncanoncial`](EGraph::add_uncanonical),
    /// [`add_expr_uncanonical`](EGraph::add_expr_uncanonical))
    pub fn id_to_expr(&self, id: Id) -> RecExpr<L> {
        let mut res = Default::default();
        let mut cache = Default::default();
        self.id_to_expr_internal(&mut res, id, &mut cache);
        res
    }

    fn id_to_expr_internal(
        &self,
        res: &mut RecExpr<L>,
        node_id: Id,
        cache: &mut HashMap<Id, Id>,
    ) -> Id {
        if let Some(existing) = cache.get(&node_id) {
            return *existing;
        }
        let new_node = self
            .id_to_node(node_id)
            .clone()
            .map_children(|child| self.id_to_expr_internal(res, child, cache));
        let res_id = res.add(new_node);
        cache.insert(node_id, res_id);
        res_id
    }

    /// Like [`id_to_expr`](EGraph::id_to_expr) but only goes one layer deep
    pub fn id_to_node(&self, id: Id) -> &L {
        &self.nodes[usize::from(id)]
    }

    /// Like [`id_to_expr`](EGraph::id_to_expr), but creates a pattern instead of a term.
    /// When an eclass listed in the given substitutions is found, it creates a variable.
    /// It also adds this variable and the corresponding Id value to the resulting [`Subst`]
    /// Otherwise it behaves like [`id_to_expr`](EGraph::id_to_expr).
    pub fn id_to_pattern(&self, id: Id, substitutions: &HashMap<Id, Id>) -> (Pattern<L>, Subst) {
        let mut res = Default::default();
        let mut subst = Default::default();
        let mut cache = Default::default();
        self.id_to_pattern_internal(&mut res, id, substitutions, &mut subst, &mut cache);
        (Pattern::new(res), subst)
    }

    fn id_to_pattern_internal(
        &self,
        res: &mut PatternAst<L>,
        node_id: Id,
        var_substitutions: &HashMap<Id, Id>,
        subst: &mut Subst,
        cache: &mut HashMap<Id, Id>,
    ) -> Id {
        if let Some(existing) = cache.get(&node_id) {
            return *existing;
        }
        let res_id = if let Some(existing) = var_substitutions.get(&node_id) {
            let var = format!("?{}", node_id).parse().unwrap();
            subst.insert(var, *existing);
            res.add(ENodeOrVar::Var(var))
        } else {
            let new_node = self.id_to_node(node_id).clone().map_children(|child| {
                self.id_to_pattern_internal(res, child, var_substitutions, subst, cache)
            });
            res.add(ENodeOrVar::ENode(new_node))
        };
        cache.insert(node_id, res_id);
        res_id
    }

    /// Get all the unions ever found in the egraph in terms of enode ids.
    pub fn get_union_equalities(&self) -> UnionEqualities {
        if let Some(explain) = &self.explain {
            explain.get_union_equalities()
        } else {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get union equalities"
            );
        }
    }

    /// Disable explanations for this `EGraph`.
    pub fn with_explanations_disabled(mut self) -> Self {
        self.explain = None;
        self
    }

    /// Check if explanations are enabled.
    pub fn are_explanations_enabled(&self) -> bool {
        self.explain.is_some()
    }

    /// Get the number of congruences between nodes in the egraph.
    /// Only available when explanations are enabled.
    pub fn get_num_congr(&mut self) -> usize {
        if let Some(explain) = &mut self.explain {
            explain
                .with_nodes(&self.nodes)
                .get_num_congr::<N>(&self.classes, &self.unionfind)
        } else {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get explanations."
            )
        }
    }

    /// Get the number of nodes in the egraph used for explanations.
    pub fn get_explanation_num_nodes(&mut self) -> usize {
        if let Some(explain) = &mut self.explain {
            explain.with_nodes(&self.nodes).get_num_nodes()
        } else {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get explanations."
            )
        }
    }

    /// When explanations are enabled, this function
    /// produces an [`Explanation`] describing why two expressions are equivalent.
    ///
    /// The [`Explanation`] can be used in it's default tree form or in a less compact
    /// flattened form. Each of these also has a s-expression string representation,
    /// given by [`get_flat_string`](Explanation::get_flat_string) and [`get_string`](Explanation::get_string).
    pub fn explain_equivalence(
        &mut self,
        left_expr: &RecExpr<L>,
        right_expr: &RecExpr<L>,
    ) -> Explanation<L> {
        let left = self.add_expr_uncanonical(left_expr);
        let right = self.add_expr_uncanonical(right_expr);

        self.explain_id_equivalence(left, right)
    }

    /// Equivalent to calling [`explain_equivalence`](EGraph::explain_equivalence)`(`[`id_to_expr`](EGraph::id_to_expr)`(left),`
    /// [`id_to_expr`](EGraph::id_to_expr)`(right))` but more efficient
    ///
    /// This function picks representatives using [`id_to_expr`](EGraph::id_to_expr) so choosing
    /// `Id`s returned by functions like [`add_uncanonical`](EGraph::add_uncanonical) is important
    /// to control explanations
    pub fn explain_id_equivalence(&mut self, left: Id, right: Id) -> Explanation<L> {
        if self.find(left) != self.find(right) {
            panic!(
                "Tried to explain equivalence between non-equal terms {:?} and {:?}",
                self.id_to_expr(left),
                self.id_to_expr(right)
            );
        }
        if let Some(explain) = &mut self.explain {
            explain.with_nodes(&self.nodes).explain_equivalence::<N>(
                left,
                right,
                &mut self.unionfind,
                &self.classes,
            )
        } else {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get explanations."
            )
        }
    }

    /// Get an explanation for why an expression matches a pattern.
    pub fn explain_matches(
        &mut self,
        left_expr: &RecExpr<L>,
        right_pattern: &PatternAst<L>,
        subst: &Subst,
    ) -> Explanation<L> {
        let left = self.add_expr_uncanonical(left_expr);
        let right = self.add_instantiation_noncanonical(right_pattern, subst);

        if self.find(left) != self.find(right) {
            panic!(
                "Tried to explain equivalence between non-equal terms {:?} and {:?}",
                left_expr, right_pattern
            );
        }
        if let Some(explain) = &mut self.explain {
            explain.with_nodes(&self.nodes).explain_equivalence::<N>(
                left,
                right,
                &mut self.unionfind,
                &self.classes,
            )
        } else {
            panic!(
                "Use runner.with_explanations_enabled() or egraph.with_explanations_enabled() before running to get explanations."
            );
        }
    }

    /// Canonicalizes an eclass id.
    ///
    /// This corresponds to the `find` operation on the egraph's
    /// underlying unionfind data structure.
    ///
    /// # Example
    /// ```
    /// use egg::{*, SymbolLang as S};
    /// let mut egraph = EGraph::<S, ()>::default();
    /// let x = egraph.add(S::leaf("x"));
    /// let y = egraph.add(S::leaf("y"));
    /// assert_ne!(egraph.find(x), egraph.find(y));
    ///
    /// egraph.union(x, y);
    /// egraph.rebuild();
    /// assert_eq!(egraph.find(x), egraph.find(y));
    /// ```
    pub fn find(&self, id: Id) -> Id {
        self.unionfind.find(id)
    }

    /// This is private, but internals should use this whenever
    /// possible because it does path compression.
    fn find_mut(&mut self, id: Id) -> Id {
        self.unionfind.find_mut(id)
    }

    /// Creates a [`Dot`] to visualize this egraph. See [`Dot`].
    #[cfg(feature = "std")]
    pub fn dot(&self) -> Dot<'_, L, N> {
        Dot {
            egraph: self,
            config: vec![],
            use_anchors: true,
        }
    }
}

/// Translates `EGraph<L, A>` into `EGraph<L2, A2>`. For common cases, you don't
/// need to implement this manually. See the provided [`SimpleLanguageMapper`].
pub trait LanguageMapper<L, A>
where
    L: Language,
    A: Analysis<L>,
{
    /// The target language to translate into.
    type L2: Language;

    /// The target analysis to transate into.
    type A2: Analysis<Self::L2>;

    /// Translate a node of `L` into a node of `L2`.
    fn map_node(&self, node: L) -> Self::L2;

    /// Translate `L::Discriminant` into `L2::Discriminant`
    fn map_discriminant(
        &self,
        discriminant: L::Discriminant,
    ) -> <Self::L2 as Language>::Discriminant;

    /// Translate an analysis of type `A` into an analysis of `A2`.
    fn map_analysis(&self, analysis: A) -> Self::A2;

    /// Translate `A::Data` into `A2::Data`.
    fn map_data(&self, data: A::Data) -> <Self::A2 as Analysis<Self::L2>>::Data;

    /// Translate an [`EClass`] over `L` into an [`EClass`] over `L2`.
    fn map_eclass(
        &self,
        src_eclass: EClass<L, A::Data>,
    ) -> EClass<Self::L2, <Self::A2 as Analysis<Self::L2>>::Data> {
        EClass {
            id: src_eclass.id,
            nodes: src_eclass
                .nodes
                .into_iter()
                .map(|l| self.map_node(l))
                .collect(),
            data: self.map_data(src_eclass.data),
            parents: src_eclass.parents,
        }
    }

    /// Map an `EGraph` over `L` into an `EGraph` over `L2`.
    fn map_egraph(&self, src_egraph: EGraph<L, A>) -> EGraph<Self::L2, Self::A2> {
        let kv_map = |(k, v): (L, Id)| (self.map_node(k), v);
        EGraph {
            analysis: self.map_analysis(src_egraph.analysis),
            explain: None,
            #[cfg(feature = "parallel")]
            unionfind: src_egraph.unionfind.into_serial(),
            #[cfg(not(feature = "parallel"))]
            unionfind: src_egraph.unionfind,
            #[cfg(feature = "parallel")]
            rebuild_mode: RebuildMode::Original,
            #[cfg(feature = "parallel")]
            rebuild_batch_merge_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            commit_groups: None,
            #[cfg(feature = "parallel")]
            direct_rebuild: None,
            #[cfg(feature = "parallel")]
            class_cleanup: None,
            #[cfg(feature = "parallel")]
            rebuild_batch_commit_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            rebuild_class_merge_time: Duration::ZERO,
            #[cfg(feature = "parallel")]
            rebuild_phase_times: None,
            memo: Memo::Flat(
                src_egraph
                    .memo
                    .into_flat()
                    .into_iter()
                    .map(kv_map)
                    .collect(),
            ),
            pending: src_egraph.pending,
            nodes: src_egraph
                .nodes
                .into_iter()
                .map(|x| self.map_node(x))
                .collect(),
            analysis_pending: src_egraph.analysis_pending,
            classes: Classes::Flat(
                src_egraph
                    .classes
                    .into_flat()
                    .into_iter()
                    .map(|(id, eclass)| (id, self.map_eclass(eclass)))
                    .collect(),
            ),
            classes_by_op: src_egraph
                .classes_by_op
                .into_iter()
                .map(|(k, v)| (self.map_discriminant(k), v))
                .collect(),
            clean: src_egraph.clean,
        }
    }
}

/// An implementation of [`LanguageMapper`] that can convert an [`EGraph`] over one
/// language into an [`EGraph`] over a different language in common cases.
///
/// Specifically, you can use this if have
/// [`conversion`](https://doc.rust-lang.org/1.76.0/core/convert/index.html)
/// implemented between your source and target language, as well as your source and
/// target analysis.
///
/// Here is an example of how to use this. Consider a case where you have a newtype
/// wrapper over an existing language type:
///
/// ```rust
/// use egg::*;
///
/// #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// struct MyLang(SymbolLang);
/// # impl Language for MyLang {
/// #     type Discriminant = <SymbolLang as Language>::Discriminant;
/// #
/// #     fn matches(&self, other: &Self) -> bool {
/// #         self.0.matches(&other.0)
/// #     }
/// #
/// #     fn children(&self) -> &[Id] {
/// #         self.0.children()
/// #     }
/// #
/// #     fn children_mut(&mut self) -> &mut [Id] {
/// #         self.0.children_mut()
/// #     }
/// #
/// #     fn discriminant(&self) -> Self::Discriminant {
/// #         self.0.discriminant()
/// #     }
/// # }
///
/// // some external library function
/// pub fn external(egraph: EGraph<SymbolLang, ()>) { }
///
/// fn do_thing(egraph: EGraph<MyLang, ()>) {
///   // how do I call external?
///   external(todo!())
/// }
/// ```
///
/// By providing an implementation of `From<MyLang> for SymbolLang`, we can
/// construct `SimpleLanguageMapper` and use it to translate our [`EGraph`] into the
/// right type.
///
/// ```rust
/// # use egg::*;
/// # #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
/// # struct MyLang(SymbolLang);
/// # impl Language for MyLang {
/// #     type Discriminant = <SymbolLang as Language>::Discriminant;
/// #
/// #     fn matches(&self, other: &Self) -> bool {
/// #         self.0.matches(&other.0)
/// #     }
/// #
/// #     fn children(&self) -> &[Id] {
/// #         self.0.children()
/// #     }
/// #
/// #     fn children_mut(&mut self) -> &mut [Id] {
/// #         self.0.children_mut()
/// #     }
/// #
/// #     fn discriminant(&self) -> Self::Discriminant {
/// #         self.0.discriminant()
/// #     }
/// # }
/// # pub fn external(egraph: EGraph<SymbolLang, ()>) { }
/// impl From<MyLang> for SymbolLang {
///     fn from(value: MyLang) -> Self {
///         value.0
///     }
/// }
///
/// fn do_thing(egraph: EGraph<MyLang, ()>) {
///     external(SimpleLanguageMapper::default().map_egraph(egraph))
/// }
/// ```
///
/// Note that we do not need to provide any conversion for the analysis, because it
/// is the same in both source and target e-graphs.
pub struct SimpleLanguageMapper<L2, A2> {
    _phantom: PhantomData<(L2, A2)>,
}

impl<L, A> Default for SimpleLanguageMapper<L, A> {
    fn default() -> Self {
        SimpleLanguageMapper {
            _phantom: PhantomData,
        }
    }
}

impl<L, A, L2, A2> LanguageMapper<L, A> for SimpleLanguageMapper<L2, A2>
where
    L: Language,
    A: Analysis<L>,
    L2: Language + From<L>,
    A2: Analysis<L2> + From<A>,
    <L2 as Language>::Discriminant: From<<L as Language>::Discriminant>,
    <A2 as Analysis<L2>>::Data: From<<A as Analysis<L>>::Data>,
{
    type L2 = L2;
    type A2 = A2;

    fn map_node(&self, node: L) -> Self::L2 {
        node.into()
    }

    fn map_discriminant(
        &self,
        discriminant: <L as Language>::Discriminant,
    ) -> <Self::L2 as Language>::Discriminant {
        discriminant.into()
    }

    fn map_analysis(&self, analysis: A) -> Self::A2 {
        analysis.into()
    }

    fn map_data(&self, data: <A as Analysis<L>>::Data) -> <Self::A2 as Analysis<Self::L2>>::Data {
        data.into()
    }
}

/// Given an `Id` using the `egraph[id]` syntax, retrieve the e-class.
impl<L: Language, N: Analysis<L>> core::ops::Index<Id> for EGraph<L, N> {
    type Output = EClass<L, N::Data>;
    fn index(&self, id: Id) -> &Self::Output {
        let id = self.find(id);
        self.classes
            .get(&id)
            .unwrap_or_else(|| panic!("Invalid id {}", id))
    }
}

/// Given an `Id` using the `&mut egraph[id]` syntax, retrieve a mutable
/// reference to the e-class.
impl<L: Language, N: Analysis<L>> core::ops::IndexMut<Id> for EGraph<L, N> {
    fn index_mut(&mut self, id: Id) -> &mut Self::Output {
        let id = self.find_mut(id);
        self.classes
            .get_mut(&id)
            .unwrap_or_else(|| panic!("Invalid id {}", id))
    }
}

impl<L: Language, N: Analysis<L>> EGraph<L, N> {
    /// Adds a [`RecExpr`] to the [`EGraph`], returning the id of the RecExpr's eclass.
    ///
    /// # Example
    /// ```
    /// use egg::{*, SymbolLang as S};
    /// let mut egraph = EGraph::<S, ()>::default();
    /// let x = egraph.add(S::leaf("x"));
    /// let y = egraph.add(S::leaf("y"));
    /// let plus = egraph.add(S::new("+", vec![x, y]));
    /// let plus_recexpr = "(+ x y)".parse().unwrap();
    /// assert_eq!(plus, egraph.add_expr(&plus_recexpr));
    /// ```
    ///
    /// [`add_expr`]: EGraph::add_expr()
    pub fn add_expr(&mut self, expr: &RecExpr<L>) -> Id {
        let id = self.add_expr_uncanonical(expr);
        self.find(id)
    }

    /// Similar to [`add_expr`](EGraph::add_expr) but the `Id` returned may not be canonical
    ///
    /// Calling [`id_to_expr`](EGraph::id_to_expr) on this `Id` return a copy of `expr` when explanations are enabled
    pub fn add_expr_uncanonical(&mut self, expr: &RecExpr<L>) -> Id {
        let mut new_ids = Vec::with_capacity(expr.len());
        let mut new_node_q = Vec::with_capacity(expr.len());
        for node in expr {
            let new_node = node.clone().map_children(|i| new_ids[usize::from(i)]);
            let size_before = self.unionfind.size();
            let next_id = self.add_uncanonical(new_node);
            if self.unionfind.size() > size_before {
                new_node_q.push(true);
            } else {
                new_node_q.push(false);
            }
            new_ids.push(next_id);
        }
        *new_ids.last().unwrap()
    }

    /// Adds a [`Pattern`] and a substitution to the [`EGraph`], returning
    /// the eclass of the instantiated pattern.
    pub fn add_instantiation(&mut self, pat: &PatternAst<L>, subst: &Subst) -> Id {
        let id = self.add_instantiation_noncanonical(pat, subst);
        self.find(id)
    }

    /// Similar to [`add_instantiation`](EGraph::add_instantiation) but the `Id` returned may not be
    /// canonical
    ///
    /// Like [`add_uncanonical`](EGraph::add_uncanonical), when explanations are enabled calling
    /// Calling [`id_to_expr`](EGraph::id_to_expr) on this `Id` return an correspond to the
    /// instantiation of the pattern
    fn add_instantiation_noncanonical(&mut self, pat: &PatternAst<L>, subst: &Subst) -> Id {
        let mut new_ids = Vec::with_capacity(pat.len());
        let mut new_node_q = Vec::with_capacity(pat.len());
        for node in pat {
            match node {
                ENodeOrVar::Var(var) => {
                    let id = self.find(subst[*var]);
                    new_ids.push(id);
                    new_node_q.push(false);
                }
                ENodeOrVar::ENode(node) => {
                    let new_node = node.clone().map_children(|i| new_ids[usize::from(i)]);
                    let size_before = self.unionfind.size();
                    let next_id = self.add_uncanonical(new_node);
                    if self.unionfind.size() > size_before {
                        new_node_q.push(true);
                    } else {
                        new_node_q.push(false);
                    }

                    new_ids.push(next_id);
                }
            }
        }
        *new_ids.last().unwrap()
    }

    /// Lookup the eclass of the given enode.
    ///
    /// You can pass in either an owned enode or a `&mut` enode,
    /// in which case the enode's children will be canonicalized.
    ///
    /// # Example
    /// ```
    /// # use egg::*;
    /// let mut egraph: EGraph<SymbolLang, ()> = Default::default();
    /// let a = egraph.add(SymbolLang::leaf("a"));
    /// let b = egraph.add(SymbolLang::leaf("b"));
    ///
    /// // lookup will find this node if its in the egraph
    /// let mut node_f_ab = SymbolLang::new("f", vec![a, b]);
    /// assert_eq!(egraph.lookup(node_f_ab.clone()), None);
    /// let id = egraph.add(node_f_ab.clone());
    /// assert_eq!(egraph.lookup(node_f_ab.clone()), Some(id));
    ///
    /// // if the query node isn't canonical, and its passed in by &mut instead of owned,
    /// // its children will be canonicalized
    /// egraph.union(a, b);
    /// egraph.rebuild();
    /// assert_eq!(egraph.lookup(&mut node_f_ab), Some(id));
    /// assert_eq!(node_f_ab, SymbolLang::new("f", vec![a, a]));
    /// ```
    pub fn lookup<B>(&self, enode: B) -> Option<Id>
    where
        B: BorrowMut<L>,
    {
        self.lookup_internal(enode).map(|id| self.find(id))
    }

    fn lookup_internal<B>(&self, mut enode: B) -> Option<Id>
    where
        B: BorrowMut<L>,
    {
        let enode = enode.borrow_mut();
        enode.update_children(|id| self.find(id));
        self.memo.get(enode)
    }

    /// Lookup the eclass of the given [`RecExpr`].
    ///
    /// Equivalent to the last value in [`EGraph::lookup_expr_ids`].
    pub fn lookup_expr(&self, expr: &RecExpr<L>) -> Option<Id> {
        self.lookup_expr_ids(expr)
            .and_then(|ids| ids.last().copied())
    }

    /// Lookup the eclasses of all the nodes in the given [`RecExpr`].
    pub fn lookup_expr_ids(&self, expr: &RecExpr<L>) -> Option<Vec<Id>> {
        let mut new_ids = Vec::with_capacity(expr.len());
        for node in expr {
            let node = node.clone().map_children(|i| new_ids[usize::from(i)]);
            let id = self.lookup(node)?;
            new_ids.push(id)
        }
        Some(new_ids)
    }

    /// Adds an enode to the [`EGraph`].
    ///
    /// When adding an enode, to the egraph, [`add`] it performs
    /// _hashconsing_ (sometimes called interning in other contexts).
    ///
    /// Hashconsing ensures that only one copy of that enode is in the egraph.
    /// If a copy is in the egraph, then [`add`] simply returns the id of the
    /// eclass in which the enode was found.
    ///
    /// Like [`union`](EGraph::union), this modifies the e-graph.
    ///
    /// [`add`]: EGraph::add()
    pub fn add(&mut self, enode: L) -> Id {
        let id = self.add_uncanonical(enode);
        self.find(id)
    }

    /// Similar to [`add`](EGraph::add) but the `Id` returned may not be canonical
    ///
    /// When explanations are enabled calling [`id_to_expr`](EGraph::id_to_expr) on this `Id` will
    /// correspond to the parameter `enode`
    ///
    /// ## Example
    /// ```
    /// # use egg::*;
    /// let mut egraph: EGraph<SymbolLang, ()> = EGraph::default().with_explanations_enabled();
    /// let a = egraph.add_uncanonical(SymbolLang::leaf("a"));
    /// let b = egraph.add_uncanonical(SymbolLang::leaf("b"));
    /// egraph.union(a, b);
    /// egraph.rebuild();
    ///
    /// let fa = egraph.add_uncanonical(SymbolLang::new("f", vec![a]));
    /// let fb = egraph.add_uncanonical(SymbolLang::new("f", vec![b]));
    ///
    /// assert_eq!(egraph.id_to_expr(fa), "(f a)".parse().unwrap());
    /// assert_eq!(egraph.id_to_expr(fb), "(f b)".parse().unwrap());
    /// ```
    ///
    /// When explanations are not enabled calling [`id_to_expr`](EGraph::id_to_expr) on this `Id` will
    /// produce an expression with equivalent but not necessarily identical children
    ///
    /// # Example
    /// ```
    /// # use egg::*;
    /// let mut egraph: EGraph<SymbolLang, ()> = EGraph::default().with_explanations_disabled();
    /// let a = egraph.add_uncanonical(SymbolLang::leaf("a"));
    /// let b = egraph.add_uncanonical(SymbolLang::leaf("b"));
    /// egraph.union(a, b);
    /// egraph.rebuild();
    ///
    /// let fa = egraph.add_uncanonical(SymbolLang::new("f", vec![a]));
    /// let fb = egraph.add_uncanonical(SymbolLang::new("f", vec![b]));
    ///
    /// assert_eq!(egraph.id_to_expr(fa), "(f a)".parse().unwrap());
    /// assert_eq!(egraph.id_to_expr(fb), "(f a)".parse().unwrap());
    /// ```
    pub fn add_uncanonical(&mut self, mut enode: L) -> Id {
        let original = enode.clone();
        if let Some(existing_id) = self.lookup_internal(&mut enode) {
            let id = self.find(existing_id);
            // when explanations are enabled, we need a new representative for this expr
            if let Some(explain) = self.explain.as_mut() {
                if let Some(existing_explain) = explain.uncanon_memo.get(&original) {
                    *existing_explain
                } else {
                    let new_id = self.unionfind.make_set();
                    explain.add(original.clone(), new_id);
                    debug_assert_eq!(Id::from(self.nodes.len()), new_id);
                    self.nodes.push(original);
                    self.unionfind.union(id, new_id);
                    explain.union(existing_id, new_id, Justification::Congruence);
                    new_id
                }
            } else {
                existing_id
            }
        } else {
            let id = self.make_new_eclass(enode, original.clone());
            if let Some(explain) = self.explain.as_mut() {
                explain.add(original, id);
            }

            // now that we updated explanations, run the analysis for the new eclass
            N::modify(self, id);
            self.clean = false;
            id
        }
    }

    /// This function makes a new eclass in the egraph (but doesn't touch explanations)
    fn make_new_eclass(&mut self, enode: L, original: L) -> Id {
        let id = self.unionfind.make_set();
        log::trace!("  ...adding to {}", id);
        let class = EClass {
            id,
            nodes: vec![enode.clone()],
            data: N::make(self, &original, id),
            parents: Default::default(),
        };

        debug_assert_eq!(Id::from(self.nodes.len()), id);
        self.nodes.push(original);

        // add this enode to the parent lists of its children
        enode.for_each(|child| {
            self[child].parents.push(id);
        });

        // TODO is this needed?
        self.pending.push(id);

        self.classes.insert(id, class);
        assert!(self.memo.insert(enode, id).is_none());

        id
    }

    /// Checks whether two [`RecExpr`]s are equivalent.
    /// Returns a list of id where both expression are represented.
    /// In most cases, there will none or exactly one id.
    ///
    pub fn equivs(&self, expr1: &RecExpr<L>, expr2: &RecExpr<L>) -> Vec<Id> {
        let pat1 = Pattern::from(expr1);
        let pat2 = Pattern::from(expr2);
        let matches1 = pat1.search(self);
        trace!("Matches1: {:?}", matches1);

        let matches2 = pat2.search(self);
        trace!("Matches2: {:?}", matches2);

        let mut equiv_eclasses = Vec::new();

        for m1 in &matches1 {
            for m2 in &matches2 {
                if self.find(m1.eclass) == self.find(m2.eclass) {
                    equiv_eclasses.push(m1.eclass)
                }
            }
        }

        equiv_eclasses
    }

    /// Given two patterns and a substitution, add the patterns
    /// and union them.
    ///
    /// When explanations are enabled [`with_explanations_enabled`](Runner::with_explanations_enabled), use
    /// this function instead of [`union`](EGraph::union).
    ///
    /// Returns the id of the new eclass, along with
    /// a `bool` indicating whether a union occured.
    pub fn union_instantiations(
        &mut self,
        from_pat: &PatternAst<L>,
        to_pat: &PatternAst<L>,
        subst: &Subst,
        rule_name: impl Into<Symbol>,
    ) -> (Id, bool) {
        let id1 = self.add_instantiation_noncanonical(from_pat, subst);
        let id2 = self.add_instantiation_noncanonical(to_pat, subst);

        let did_union = self.perform_union(id1, id2, Some(Justification::Rule(rule_name.into())));
        (self.find(id1), did_union)
    }

    /// Unions two e-classes, using a given reason to justify it.
    ///
    /// This function picks representatives using [`id_to_expr`](EGraph::id_to_expr) so choosing
    /// `Id`s returned by functions like [`add_uncanonical`](EGraph::add_uncanonical) is important
    /// to control explanations
    pub fn union_trusted(&mut self, from: Id, to: Id, reason: impl Into<Symbol>) -> bool {
        self.perform_union(from, to, Some(Justification::Rule(reason.into())))
    }

    /// Unions two eclasses given their ids.
    ///
    /// The given ids need not be canonical.
    /// The returned `bool` indicates whether a union is necessary,
    /// so it's `false` if they were already equivalent.
    ///
    /// When explanations are enabled, this function behaves like [`EGraph::union_trusted`],
    ///  and it lists the call site as the proof reason.
    /// You should prefer [`union_instantiations`](EGraph::union_instantiations) when
    ///  you want the proofs to always be meaningful.
    /// Alternatively you can use [`EGraph::union_trusted`] using uncanonical `Id`s obtained from
    ///  functions like [`EGraph::add_uncanonical`]
    /// See [`explain_equivalence`](Runner::explain_equivalence) for a more detailed
    /// explanation of the feature.
    #[track_caller]
    pub fn union(&mut self, id1: Id, id2: Id) -> bool {
        if self.explain.is_some() {
            let caller = core::panic::Location::caller();
            self.union_trusted(id1, id2, caller.to_string())
        } else {
            self.perform_union(id1, id2, None)
        }
    }

    fn perform_union(&mut self, enode_id1: Id, enode_id2: Id, rule: Option<Justification>) -> bool {
        N::pre_union(self, enode_id1, enode_id2, &rule);

        self.clean = false;
        let mut id1 = self.find_mut(enode_id1);
        let mut id2 = self.find_mut(enode_id2);
        if id1 == id2 {
            if let Some(Justification::Rule(_)) = rule
                && let Some(explain) = &mut self.explain
            {
                explain.alternate_rewrite(enode_id1, enode_id2, rule.unwrap());
            }
            return false;
        }
        // make sure class2 has fewer parents
        let class1_parents = self.classes[&id1].parents.len();
        let class2_parents = self.classes[&id2].parents.len();
        if class1_parents < class2_parents {
            core::mem::swap(&mut id1, &mut id2);
        }

        if let Some(explain) = &mut self.explain {
            explain.union(enode_id1, enode_id2, rule.unwrap());
        }

        // make id1 the new root
        self.unionfind.union(id1, id2);

        assert_ne!(id1, id2);
        #[allow(deprecated)]
        let class2 = self.classes.remove(&id2).unwrap();
        let class1 = self.classes.get_mut(&id1).unwrap();
        assert_eq!(id1, class1.id);

        self.pending.extend(class2.parents.iter().copied());
        let did_merge = self.analysis.merge(&mut class1.data, class2.data);
        if did_merge.0 {
            self.analysis_pending.extend(class1.parents.iter().copied());
        }
        if did_merge.1 {
            self.analysis_pending.extend(class2.parents.iter().copied());
        }

        concat_vecs(&mut class1.nodes, class2.nodes);
        concat_vecs(&mut class1.parents, class2.parents);

        N::modify(self, id1);
        true
    }

    /// Update the analysis data of an e-class.
    ///
    /// This also propagates the changes through the e-graph,
    /// so [`Analysis::make`] and [`Analysis::merge`] will get
    /// called for other parts of the e-graph on rebuild.
    pub fn set_analysis_data(&mut self, id: Id, new_data: N::Data) {
        let id = self.find_mut(id);
        let class = self.classes.get_mut(&id).unwrap();
        class.data = new_data;
        self.analysis_pending.extend(class.parents.iter().copied());
        N::modify(self, id)
    }

    /// Returns a more debug-able representation of the egraph.
    ///
    /// [`EGraph`]s implement [`Debug`], but it ain't pretty. It
    /// prints a lot of stuff you probably don't care about.
    /// This method returns a wrapper that implements [`Debug`] in a
    /// slightly nicer way, just dumping enodes in each eclass.
    ///
    /// [`Debug`]: std::fmt::Debug
    pub fn dump(&self) -> impl Debug + '_ {
        EGraphDump(self)
    }
}

impl<L: Language + Display, N: Analysis<L>> EGraph<L, N> {
    /// Panic if the given eclass doesn't contain the given patterns
    ///
    /// Useful for testing.
    pub fn check_goals(&self, id: Id, goals: &[Pattern<L>]) {
        let (cost, best) = Extractor::new(self, AstSize).find_best(id);
        log::info!("End ({}): {}", cost, best.pretty(80));

        for (i, goal) in goals.iter().enumerate() {
            log::info!("Trying to prove goal {}: {}", i, goal.pretty(40));
            let matches = goal.search_eclass(self, id);
            if matches.is_none() {
                let best = Extractor::new(self, AstSize).find_best(id).1;
                panic!(
                    "Could not prove goal {}:\n\
                     {}\n\
                     Best thing found:\n\
                     {}",
                    i,
                    goal.pretty(40),
                    best.pretty(40),
                );
            }
        }
    }
}

// All the rebuilding stuff
fn cleanup_class_nodes<L: Language>(nodes: &mut Vec<L>, mut find: impl FnMut(Id) -> Id) -> usize {
    let old_len = nodes.len();
    for node in nodes.iter_mut() {
        node.update_children(&mut find);
    }
    nodes.sort_unstable();
    nodes.dedup();
    old_len - nodes.len()
}

fn for_each_class_operator<L: Language>(nodes: &[L], mut add: impl FnMut(L::Discriminant)) {
    let mut nodes = nodes.iter();
    if let Some(mut prev) = nodes.next() {
        add(prev.discriminant());
        for node in nodes {
            if !prev.matches(node) {
                add(node.discriminant());
                prev = node;
            }
        }
    }
}

#[cfg(feature = "parallel")]
impl<L: Language + Send, N: Analysis<L>> EGraph<L, N>
where
    L::Discriminant: Send,
{
    /// Selects a class cleanup mode for subsequent calls to [`EGraph::rebuild`].
    ///
    /// The chunked modes use the original cleanup for graphs with fewer than
    /// 2,048 live classes.
    pub fn with_class_cleanup_mode(mut self, mode: ClassCleanupMode) -> Self {
        self.class_cleanup = match mode {
            ClassCleanupMode::Original => None,
            ClassCleanupMode::ChunkedSerial => Some(Self::rebuild_classes_chunked::<false>),
            ClassCleanupMode::ChunkedParallel => Some(Self::rebuild_classes_chunked::<true>),
        };
        self
    }

    fn rebuild_classes_chunked<const PARALLEL: bool>(&mut self) -> usize {
        use rayon::prelude::*;

        if self.classes.len() < 2 * CLASS_CLEANUP_CHUNK_SIZE {
            return self.rebuild_classes();
        }

        let uf = &self.unionfind;
        let mut classes: Vec<_> = self
            .classes
            .values_mut()
            .map(|class| (class.id, &mut class.nodes))
            .collect();
        let cleanup = |chunk: &mut [(Id, &mut Vec<L>)]| {
            let mut trimmed = 0;
            let mut operators = Vec::with_capacity(chunk.len());
            for (class, nodes) in chunk {
                trimmed += cleanup_class_nodes(nodes, |id| uf.find(id));
                for_each_class_operator(nodes, |op| operators.push((op, *class)));
            }
            (trimmed, operators)
        };

        // Indexed collection preserves class-map order when publishing operators.
        let cleaned: Vec<_> = if PARALLEL && rayon::current_num_threads() > 1 {
            classes
                .par_chunks_mut(CLASS_CLEANUP_CHUNK_SIZE)
                .map(cleanup)
                .collect()
        } else {
            classes
                .chunks_mut(CLASS_CLEANUP_CHUNK_SIZE)
                .map(cleanup)
                .collect()
        };

        let mut classes_by_op = core::mem::take(&mut self.classes_by_op);
        classes_by_op.values_mut().for_each(|ids| ids.clear());
        let mut trimmed = 0;
        for (chunk_trimmed, operators) in cleaned {
            trimmed += chunk_trimmed;
            for (op, class) in operators {
                classes_by_op.entry(op).or_default().insert(class);
            }
        }
        self.finish_class_cleanup(classes_by_op);
        trimmed
    }
}

impl<L: Language, N: Analysis<L>> EGraph<L, N> {
    #[inline(never)]
    fn rebuild_classes(&mut self) -> usize {
        let mut classes_by_op = core::mem::take(&mut self.classes_by_op);
        classes_by_op.values_mut().for_each(|ids| ids.clear());

        let mut trimmed = 0;
        let uf = &mut self.unionfind;

        for class in self.classes.values_mut() {
            trimmed += cleanup_class_nodes(&mut class.nodes, |id| uf.find_mut(id));
            for_each_class_operator(&class.nodes, |op| {
                classes_by_op.entry(op).or_default().insert(class.id);
            });
        }

        self.finish_class_cleanup(classes_by_op);
        trimmed
    }

    fn finish_class_cleanup(&mut self, classes_by_op: HashMap<L::Discriminant, HashSet<Id>>) {
        #[cfg(debug_assertions)]
        for ids in classes_by_op.values() {
            let unique: HashSet<Id> = ids.iter().copied().collect();
            assert_eq!(ids.len(), unique.len());
        }

        self.classes_by_op = classes_by_op;
    }

    #[inline(never)]
    fn check_memo(&self) -> bool {
        let mut test_memo = HashMap::default();

        for (&id, class) in self.classes.iter() {
            assert_eq!(class.id, id);
            for node in &class.nodes {
                if let Some(old) = test_memo.insert(node, id) {
                    assert_eq!(
                        self.find(old),
                        self.find(id),
                        "Found unexpected equivalence for {:?}\n{:?}\nvs\n{:?}",
                        node,
                        self[self.find(id)].nodes,
                        self[self.find(old)].nodes,
                    );
                }
            }
        }

        for (n, e) in test_memo {
            assert_eq!(e, self.find(e));
            assert_eq!(
                Some(e),
                self.memo.get(n).map(|id| self.find(id)),
                "Entry for {:?} at {} in test_memo was incorrect",
                n,
                e
            );
        }

        true
    }

    #[inline(never)]
    fn process_unions(&mut self) -> usize {
        let mut n_unions = 0;

        while !self.pending.is_empty() || !self.analysis_pending.is_empty() {
            while let Some(class) = self.pending.pop() {
                let mut node = self.nodes[usize::from(class)].clone();
                node.update_children(|id| self.find_mut(id));
                if let Some(memo_class) = self.memo.insert(node, class) {
                    let did_something =
                        self.perform_union(memo_class, class, Some(Justification::Congruence));
                    n_unions += did_something as usize;
                }
            }

            self.process_pending_analysis();
        }

        assert!(self.pending.is_empty());
        assert!(self.analysis_pending.is_empty());

        n_unions
    }

    fn process_pending_analysis(&mut self) {
        while let Some(class_id) = self.analysis_pending.pop() {
            let node = self.nodes[usize::from(class_id)].clone();
            let class_id = self.find_mut(class_id);
            let node_data = N::remake(self, &node, class_id);
            let class = self.classes.get_mut(&class_id).unwrap();

            let did_merge = self.analysis.merge(&mut class.data, node_data);
            if did_merge.0 {
                self.analysis_pending.extend(class.parents.iter().copied());
                N::modify(self, class_id);
            }
        }
    }

    #[cfg(feature = "parallel")]
    fn process_unions_batched(&mut self, parallel: bool) -> usize {
        let mut n_unions = 0;
        while !self.pending.is_empty() || !self.analysis_pending.is_empty() {
            while !self.pending.is_empty() {
                n_unions += self.process_union_batch(parallel);
            }
            self.process_pending_analysis();
        }
        n_unions
    }

    #[cfg(feature = "parallel")]
    fn process_union_batch(&mut self, parallel: bool) -> usize {
        use crate::unionfind::UnionFindBackend;
        use core::cmp::Reverse;

        let mut dense_ids = HashMap::default();
        let mut roots = Vec::new();
        let mut dense_id = |root| {
            *dense_ids.entry(root).or_insert_with(|| {
                let id = Id::from(roots.len());
                roots.push(root);
                id
            })
        };

        // Keep the graph's equivalence classes fixed until the whole round is collected.
        let mut pairs = Vec::new();
        while let Some(id) = self.pending.pop() {
            let mut node = self.nodes[usize::from(id)].clone();
            node.update_children(|child| self.find_mut(child));
            if let Some(previous) = self.memo.insert(node, id) {
                let left = self.find_mut(previous);
                let right = self.find_mut(id);
                if left != right {
                    pairs.push((dense_id(left), dense_id(right)));
                }
            }
        }
        if pairs.is_empty() {
            return 0;
        }

        let mut unionfind = if parallel {
            UnionFindBackend::new_locking(roots.len())
        } else {
            UnionFindBackend::new_serial(roots.len())
        };
        let start = Instant::now();
        unionfind.merge_batch(&pairs);
        self.rebuild_batch_merge_time += start.elapsed();

        // Read the representatives after every merge has completed. Root choices
        // in the temporary union-find do not determine the surviving e-classes.
        let mut groups = vec![Vec::new(); unionfind.size()];
        for (index, root) in roots.into_iter().enumerate() {
            let representative = unionfind.find(Id::from(index));
            groups[usize::from(representative)].push(root);
        }
        let mut commits: Vec<_> = groups
            .into_iter()
            .filter(|group| group.len() > 1)
            .map(|mut group| {
                group.sort_unstable();
                let winner = *group
                    .iter()
                    .min_by_key(|&&id| (Reverse(self.classes[&id].parents.len()), id))
                    .unwrap();
                group.retain(|&id| id != winner);
                MergeGroup {
                    winner,
                    losers: group,
                }
            })
            .collect();
        commits.sort_unstable_by_key(|group| group.winner);

        let start = Instant::now();
        let n_unions = self.commit_groups.unwrap_or(Self::commit_pairwise)(self, commits);
        self.rebuild_batch_commit_time += start.elapsed();
        n_unions
    }

    #[cfg(feature = "parallel")]
    fn commit_pairwise(&mut self, groups: Vec<MergeGroup>) -> usize {
        let mut n_unions = 0;
        for group in groups {
            for loser in group.losers {
                n_unions += self.perform_union(group.winner, loser, Some(Justification::Congruence))
                    as usize;
            }
        }
        n_unions
    }

    /// Restores the egraph invariants of congruence and enode uniqueness.
    ///
    /// As mentioned
    /// [in the tutorial](tutorials/_01_background/index.html#invariants-and-rebuilding),
    /// `egg` takes a lazy approach to maintaining the egraph invariants.
    /// The `rebuild` method allows the user to manually restore those
    /// invariants at a time of their choosing. It's a reasonably
    /// fast, linear-ish traversal through the egraph.
    ///
    /// After modifying an e-graph with [`add`](EGraph::add) or
    /// [`union`](EGraph::union), you must call `rebuild` to restore
    /// invariants before any query operations, otherwise the results
    /// may be stale or incorrect.
    ///
    /// This will set [`EGraph::clean`] to `true`.
    ///
    /// # Example
    /// ```
    /// use egg::{*, SymbolLang as S};
    /// let mut egraph = EGraph::<S, ()>::default();
    /// let x = egraph.add(S::leaf("x"));
    /// let y = egraph.add(S::leaf("y"));
    /// let ax = egraph.add_expr(&"(+ a x)".parse().unwrap());
    /// let ay = egraph.add_expr(&"(+ a y)".parse().unwrap());
    /// // Union x and y
    /// egraph.union(x, y);
    /// // Classes: [x y] [ax] [ay] [a]
    /// assert_eq!(egraph.find(x), egraph.find(y));
    ///
    /// // Rebuilding restores the congruence invariant, finding
    /// // that ax and ay are equivalent.
    /// egraph.rebuild();
    /// // Classes: [x y] [ax ay] [a]
    /// assert_eq!(egraph.number_of_classes(), 3);
    /// assert_eq!(egraph.find(ax), egraph.find(ay));
    /// ```
    pub fn rebuild(&mut self) -> usize {
        let old_hc_size = self.memo.len();
        let old_n_eclasses = self.number_of_classes();

        let start = Instant::now();

        #[cfg(feature = "parallel")]
        let n_unions = match (
            self.rebuild_mode,
            self.explain.is_none(),
            self.direct_rebuild,
        ) {
            (_, true, Some((run, limit)))
                if !cfg!(feature = "deterministic") && self.analysis_pending.is_empty() =>
            {
                run(self, limit)
            }
            (RebuildMode::BatchedSerial, true, _) => self.process_unions_batched(false),
            (RebuildMode::BatchedParallel, true, _) => self.process_unions_batched(true),
            _ => self.process_unions(),
        };
        #[cfg(not(feature = "parallel"))]
        let n_unions = self.process_unions();
        #[cfg(feature = "parallel")]
        let process_unions_elapsed = self.rebuild_phase_times.is_some().then(|| start.elapsed());
        #[cfg(feature = "parallel")]
        let trimmed_nodes = match self.class_cleanup {
            Some(cleanup) => cleanup(self),
            None => self.rebuild_classes(),
        };
        #[cfg(not(feature = "parallel"))]
        let trimmed_nodes = self.rebuild_classes();

        let elapsed = start.elapsed();
        #[cfg(feature = "parallel")]
        if let (Some(times), Some(process_elapsed)) =
            (&mut self.rebuild_phase_times, process_unions_elapsed)
        {
            times.process_unions += process_elapsed;
            times.rebuild_classes += elapsed.saturating_sub(process_elapsed);
        }
        info!(
            concat!(
                "REBUILT! in {}.{:03}s\n",
                "  Old: hc size {}, eclasses: {}\n",
                "  New: hc size {}, eclasses: {}\n",
                "  unions: {}, trimmed nodes: {}"
            ),
            elapsed.as_secs(),
            elapsed.subsec_millis(),
            old_hc_size,
            old_n_eclasses,
            self.memo.len(),
            self.number_of_classes(),
            n_unions,
            trimmed_nodes,
        );

        debug_assert!(self.check_memo());
        self.clean = true;
        n_unions
    }

    pub(crate) fn check_each_explain(&mut self, rules: &[&Rewrite<L, N>]) -> bool {
        if let Some(explain) = &mut self.explain {
            explain.with_nodes(&self.nodes).check_each_explain(rules)
        } else {
            panic!("Can't check explain when explanations are off");
        }
    }
}

struct EGraphDump<'a, L: Language, N: Analysis<L>>(&'a EGraph<L, N>);

impl<'a, L: Language, N: Analysis<L>> Debug for EGraphDump<'a, L, N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ids: Vec<Id> = self.0.classes().map(|c| c.id).collect();
        ids.sort();
        for id in ids {
            let mut nodes = self.0[id].nodes.clone();
            nodes.sort();
            writeln!(f, "{} ({:?}): {:?}", id, self.0[id].data, nodes)?
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {

    use super::*;

    #[cfg(feature = "parallel")]
    #[test]
    fn batched_rebuild_preserves_congruence_closure() {
        use SymbolLang as S;

        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap()
            .install(|| {
                let mut graph = EGraph::<S, ()>::default();
                let leaves = ["a", "b", "c", "d", "e"].map(|name| graph.add(S::leaf(name)));
                let [a, b, c, d, e] = leaves;
                let mut equivalent_layers = vec![vec![a, b, c]];
                for op in ["f", "g", "h"] {
                    let layer = equivalent_layers
                        .last()
                        .unwrap()
                        .iter()
                        .map(|&id| graph.add(S::new(op, vec![id])))
                        .collect();
                    equivalent_layers.push(layer);
                }
                let independent = [d, e].map(|id| graph.add(S::new("f", vec![id])));
                // These parents become congruent after both independent groups merge.
                let first_layer = &equivalent_layers[1];
                let bridges = [0, 1]
                    .map(|i| graph.add(S::new("bridge", vec![first_layer[i], independent[i]])));
                let top = equivalent_layers.last().unwrap();
                graph.union(a, b);
                graph.union(b, c);
                graph.union(d, e);
                graph.set_analysis_data(a, ());

                let mut original = graph.clone();
                assert!(original.rebuild_phase_times().is_none());
                original.enable_rebuild_phase_timing();
                let expected_merges = original.rebuild();
                assert_eq!(expected_merges, 8);
                assert_eq!(original.rebuild_mode, RebuildMode::Original);
                assert_eq!(original.rebuild_batch_commit_time(), Duration::ZERO);
                assert!(original.rebuild_phase_times().is_some());
                original.enable_rebuild_phase_timing();
                let reset = original.rebuild_phase_times().unwrap();
                assert_eq!(reset.process_unions, Duration::ZERO);
                assert_eq!(reset.rebuild_classes, Duration::ZERO);

                let grouped_parallel = graph.clone().with_grouped_rebuild(GroupedCommit::Parallel);
                let mut restored = grouped_parallel
                    .clone()
                    .with_rebuild_mode(RebuildMode::Original);
                assert!(restored.commit_groups.is_none());
                assert_eq!(restored.rebuild(), expected_merges);
                assert_eq!(restored.rebuild_batch_commit_time(), Duration::ZERO);
                for index in 0..graph.nodes.len() {
                    let id = Id::from(index);
                    assert_eq!(restored.find(id), original.find(id));
                }

                let mapped =
                    SimpleLanguageMapper::<S, ()>::default().map_egraph(grouped_parallel.clone());
                assert_eq!(mapped.rebuild_mode, RebuildMode::Original);
                assert!(mapped.commit_groups.is_none());

                let batched_modes = [
                    (
                        "batched serial",
                        graph.clone().with_rebuild_mode(RebuildMode::BatchedSerial),
                    ),
                    (
                        "batched parallel",
                        graph
                            .clone()
                            .with_rebuild_mode(RebuildMode::BatchedParallel),
                    ),
                    (
                        "grouped serial",
                        graph.clone().with_grouped_rebuild(GroupedCommit::Serial),
                    ),
                    ("grouped parallel", grouped_parallel.clone()),
                ];
                assert!(grouped_parallel.clone().commit_groups.is_some());
                let mut reference_roots = None;
                for (mode, mut batched) in batched_modes {
                    assert_eq!(batched.rebuild(), expected_merges);
                    let roots: Vec<_> = (0..graph.nodes.len())
                        .map(|index| batched.find(Id::from(index)))
                        .collect();
                    assert_eq!(*reference_roots.get_or_insert_with(|| roots.clone()), roots);
                    for left in 0..graph.nodes.len() {
                        for right in left..graph.nodes.len() {
                            let (left, right) = (Id::from(left), Id::from(right));
                            assert_eq!(
                                original.find(left) == original.find(right),
                                batched.find(left) == batched.find(right),
                                "{mode:?}: IDs {left}, {right}"
                            );
                        }
                    }
                    for expr in ["(h (g (f a)))", "(h (g (f b)))", "(h (g (f c)))"] {
                        assert_eq!(
                            batched.lookup_expr(&expr.parse().unwrap()),
                            Some(batched.find(top[0]))
                        );
                    }
                    assert_eq!(batched.find(independent[0]), batched.find(independent[1]));
                    assert_ne!(batched.find(top[0]), batched.find(independent[0]));
                    assert_eq!(batched.find(bridges[0]), batched.find(bridges[1]));
                    let commit_time = batched.rebuild_batch_commit_time();
                    assert_eq!(batched.rebuild(), 0);
                    assert_eq!(batched.rebuild_batch_commit_time(), commit_time);
                }
            });
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn batched_rebuild_uses_original_path_for_explanations() {
        let mut graph = EGraph::<SymbolLang, ()>::default()
            .with_grouped_rebuild(GroupedCommit::Parallel)
            .with_explanations_enabled();
        let left = "(f a)".parse().unwrap();
        let right = "(f b)".parse().unwrap();
        graph.add_expr(&left);
        graph.add_expr(&right);
        let a = graph.lookup(SymbolLang::leaf("a")).unwrap();
        let b = graph.lookup(SymbolLang::leaf("b")).unwrap();
        graph.union_trusted(a, b, "a equals b");
        assert_eq!(graph.rebuild(), 1);
        assert_eq!(graph.rebuild_batch_merge_time(), Duration::ZERO);
        assert_eq!(graph.rebuild_batch_commit_time(), Duration::ZERO);
        assert_eq!(graph.rebuild_class_merge_time(), Duration::ZERO);
        let mut proof = graph.explain_equivalence(&left, &right);
        assert!(proof.get_flat_string().contains("a equals b"));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn chunked_class_cleanup_matches_original() {
        use SymbolLang as S;

        for workers in [1, 4] {
            rayon::ThreadPoolBuilder::new()
                .num_threads(workers)
                .build()
                .unwrap()
                .install(|| {
                    for filler_classes in [0, 2 * CLASS_CLEANUP_CHUNK_SIZE + 17] {
                        let mut graph = EGraph::<S, ()>::default();
                        let [a, b] = ["a", "b"].map(|name| graph.add(S::leaf(name)));
                        let [fa, fb] = [a, b].map(|id| graph.add(S::new("f", vec![id])));
                        let g = graph.add(S::new("g", vec![a]));
                        let binary_f = graph.add(S::new("f", vec![a, b]));
                        graph.union(fa, g);
                        graph.union(fa, binary_f);
                        graph.union(a, b);
                        for filler in 0..filler_classes {
                            graph.add(S::leaf(format!("filler-{filler}")));
                        }

                        let mut original = graph.clone();
                        assert!(original.class_cleanup.is_none());
                        assert_eq!(original.rebuild(), 1);
                        assert_eq!(original[fa].nodes.len(), 3);
                        assert_eq!(original.find(fa), original.find(fb));

                        for mode in [
                            ClassCleanupMode::ChunkedSerial,
                            ClassCleanupMode::ChunkedParallel,
                        ] {
                            let configured = graph.clone().with_class_cleanup_mode(mode);
                            assert!(configured.clone().class_cleanup.is_some());
                            let mut rebuilt = configured.clone();
                            assert_eq!(rebuilt.rebuild(), 1);
                            for index in 0..graph.nodes.len() {
                                let id = Id::from(index);
                                assert_eq!(rebuilt.find(id), original.find(id));
                            }
                            for (id, class) in original.classes.iter() {
                                assert_eq!(rebuilt.classes[id].nodes, class.nodes);
                            }
                            assert_eq!(rebuilt.classes_by_op, original.classes_by_op);
                            for (op, expected) in &original.classes_by_op {
                                let actual =
                                    rebuilt.classes_for_op(op).unwrap().collect::<Vec<_>>();
                                assert_eq!(actual, expected.iter().copied().collect::<Vec<_>>());
                            }
                            assert_eq!(rebuilt.rebuild(), 0);

                            let mut for_trim_count = configured;
                            assert_eq!(for_trim_count.process_unions(), 1);
                            assert_eq!(
                                for_trim_count.class_cleanup.unwrap()(&mut for_trim_count),
                                1
                            );
                        }
                    }
                });
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn cleanup_can_restore_the_original_mode() {
        let mut empty = EGraph::<SymbolLang, ()>::default()
            .with_class_cleanup_mode(ClassCleanupMode::ChunkedParallel);
        assert!(empty.rebuild_phase_times().is_none());
        empty.enable_rebuild_phase_timing();
        assert_eq!(empty.rebuild(), 0);
        assert!(empty.rebuild_phase_times().is_some());
        assert!(empty.classes_by_op.is_empty());

        let mapped = SimpleLanguageMapper::<SymbolLang, ()>::default().map_egraph(empty.clone());
        assert!(mapped.class_cleanup.is_none());
        assert!(mapped.rebuild_phase_times().is_none());

        let mut original = empty.with_class_cleanup_mode(ClassCleanupMode::Original);
        assert!(original.class_cleanup.is_none());
        assert_eq!(original.rebuild(), 0);
    }

    #[test]
    fn simple_add() {
        use SymbolLang as S;

        crate::init_logger();
        let mut egraph = EGraph::<S, ()>::default();

        let x = egraph.add(S::leaf("x"));
        let x2 = egraph.add(S::leaf("x"));
        let _plus = egraph.add(S::new("+", vec![x, x2]));

        egraph.union_instantiations(
            &"x".parse().unwrap(),
            &"y".parse().unwrap(),
            &Default::default(),
            "union x and y".to_string(),
        );
        egraph.rebuild();
    }

    #[cfg(all(feature = "serde-1", feature = "serde_json"))]
    #[test]
    fn test_serde() {
        fn ser(_: &impl Serialize) {}
        fn de<'a>(_: &impl Deserialize<'a>) {}

        let mut egraph = EGraph::<SymbolLang, ()>::default();
        egraph.add_expr(&"(foo bar baz)".parse().unwrap());
        ser(&egraph);
        de(&egraph);

        let json_rep = serde_json::to_string_pretty(&egraph).unwrap();
        println!("{}", json_rep);

        #[cfg(feature = "parallel")]
        {
            let mut cleanup = egraph
                .clone()
                .with_class_cleanup_mode(ClassCleanupMode::ChunkedParallel);
            cleanup.enable_rebuild_phase_timing();
            let serialized = serde_json::to_string_pretty(&cleanup).unwrap();
            assert_eq!(serialized, json_rep);
            let mut restored: EGraph<SymbolLang, ()> = serde_json::from_str(&serialized).unwrap();
            assert!(restored.class_cleanup.is_none());
            assert!(restored.rebuild_phase_times().is_none());
            assert_eq!(restored.rebuild(), 0);

            let mut batched = egraph.with_grouped_rebuild(GroupedCommit::Parallel);
            batched.enable_rebuild_phase_timing();
            let serialized = serde_json::to_string_pretty(&batched).unwrap();
            assert_eq!(serialized, json_rep);
            let mut restored: EGraph<SymbolLang, ()> = serde_json::from_str(&serialized).unwrap();
            assert_eq!(restored.rebuild_mode, RebuildMode::Original);
            assert_eq!(restored.rebuild_batch_merge_time(), Duration::ZERO);
            assert!(restored.commit_groups.is_none());
            assert!(restored.rebuild_phase_times().is_none());
            restored.rebuild();
        }
    }
}
