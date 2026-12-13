use crate::Id;
use crate::no_std_prelude::*;
use core::fmt::Debug;
#[cfg(feature = "parallel")]
use core::sync::atomic::{AtomicU32, Ordering};
#[cfg(feature = "parallel")]
use std::sync::Mutex;

#[derive(Debug, Clone, Default)]
#[cfg_attr(feature = "serde-1", derive(serde::Serialize, serde::Deserialize))]
pub struct UnionFind {
    parents: Parents,
}

#[derive(Debug)]
enum Parents {
    Serial(Vec<Id>),
    #[cfg(feature = "parallel")]
    Atomic(Vec<AtomicU32>),
}

impl Default for Parents {
    fn default() -> Self {
        Self::Serial(Vec::new())
    }
}

impl Clone for Parents {
    fn clone(&self) -> Self {
        match self {
            Self::Serial(ids) => Self::Serial(ids.clone()),
            #[cfg(feature = "parallel")]
            Self::Atomic(ids) => Self::Atomic(
                ids.iter()
                    .map(|id| AtomicU32::new(id.load(Ordering::Relaxed)))
                    .collect(),
            ),
        }
    }
}

#[cfg(feature = "serde-1")]
impl serde::Serialize for Parents {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Serial(ids) => ids.serialize(serializer),
            #[cfg(feature = "parallel")]
            Self::Atomic(ids) => {
                serializer.collect_seq(ids.iter().map(|id| Id(id.load(Ordering::Relaxed))))
            }
        }
    }
}

#[cfg(feature = "serde-1")]
impl<'de> serde::Deserialize<'de> for Parents {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::Serial)
    }
}

impl UnionFind {
    pub fn make_set(&mut self) -> Id {
        let id = Id::from(self.size());
        match &mut self.parents {
            Parents::Serial(ids) => ids.push(id),
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => ids.push(AtomicU32::new(id.0)),
        }
        id
    }

    pub fn size(&self) -> usize {
        match &self.parents {
            Parents::Serial(ids) => ids.len(),
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => ids.len(),
        }
    }

    #[cfg(test)]
    fn parent(&self, query: Id) -> Id {
        match &self.parents {
            Parents::Serial(ids) => ids[usize::from(query)],
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => Id(ids[usize::from(query)].load(Ordering::Relaxed)),
        }
    }

    fn replace_parent(&mut self, query: Id, parent: Id) -> Id {
        match &mut self.parents {
            Parents::Serial(ids) => core::mem::replace(&mut ids[usize::from(query)], parent),
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => Id(core::mem::replace(
                ids[usize::from(query)].get_mut(),
                parent.0,
            )),
        }
    }

    pub fn find(&self, current: Id) -> Id {
        match &self.parents {
            Parents::Serial(ids) => find_root(current, &|id| ids[usize::from(id)]),
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => find_root(current, &|id| {
                Id(ids[usize::from(id)].load(Ordering::Relaxed))
            }),
        }
    }

    pub fn find_mut(&mut self, current: Id) -> Id {
        match &mut self.parents {
            Parents::Serial(ids) => halve_path(current, ids, |id| id, |id| id),
            #[cfg(feature = "parallel")]
            Parents::Atomic(ids) => halve_path(current, ids, AtomicU32::get_mut, Id),
        }
    }

    /// Given two leader ids, unions the two eclasses making root1 the leader.
    pub fn union(&mut self, root1: Id, root2: Id) -> Id {
        self.replace_parent(root2, root1);
        root1
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn enable_atomic(&mut self) {
        if let Parents::Serial(ids) = &mut self.parents {
            self.parents = Parents::Atomic(
                core::mem::take(ids)
                    .into_iter()
                    .map(|id| AtomicU32::new(id.0))
                    .collect(),
            );
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn into_serial(self) -> Self {
        match self.parents {
            Parents::Serial(_) => self,
            Parents::Atomic(ids) => Self {
                parents: Parents::Serial(ids.into_iter().map(|id| Id(id.into_inner())).collect()),
            },
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn atomic_parents(&mut self) -> AtomicParents<'_> {
        let Parents::Atomic(ids) = &mut self.parents else {
            unreachable!("direct rebuild requires atomic parents")
        };
        AtomicParents(ids)
    }
}

fn halve_path<T, P: Copy>(
    mut current: Id,
    parents: &mut [T],
    value: impl Fn(&mut T) -> &mut P,
    to_id: impl Fn(P) -> Id,
) -> Id {
    loop {
        let parent = to_id(*value(&mut parents[usize::from(current)]));
        if parent == current {
            return current;
        }
        let grandparent = *value(&mut parents[usize::from(parent)]);
        *value(&mut parents[usize::from(current)]) = grandparent;
        current = to_id(grandparent);
    }
}

/// A parallel view can only be acquired through exclusive access to the union-find.
#[cfg(feature = "parallel")]
pub(crate) struct AtomicParents<'a>(&'a mut [AtomicU32]);

#[cfg(feature = "parallel")]
impl AtomicParents<'_> {
    pub(crate) fn find(&self, id: Id) -> Id {
        find_root(id, &|id| self.parent(id))
    }

    pub(crate) fn merge_with<T, G: core::ops::DerefMut<Target = T>, R>(
        &self,
        left: Id,
        right: Id,
        lock: impl Fn(Id) -> G,
        combine: impl FnMut(&mut T, &mut T) -> (bool, R),
    ) -> (Id, Option<R>) {
        merge_locked(
            left,
            right,
            &|id| self.parent(id),
            &|id, parent| self.0[usize::from(id)].store(parent.0, Ordering::SeqCst),
            &lock,
            combine,
        )
    }

    fn parent(&self, id: Id) -> Id {
        Id(self.0[usize::from(id)].load(Ordering::SeqCst))
    }
}

#[cfg(feature = "parallel")]
pub(crate) enum UnionFindBackend {
    Serial(UnionFind),
    Locking(LockingUnionFind),
}

#[cfg(feature = "parallel")]
impl UnionFindBackend {
    pub(crate) fn new_serial(num_ids: usize) -> Self {
        check_id_count(num_ids);
        Self::Serial(UnionFind {
            parents: Parents::Serial((0..num_ids).map(Id::from).collect()),
        })
    }

    pub(crate) fn new_locking(num_ids: usize) -> Self {
        Self::Locking(LockingUnionFind::new(num_ids))
    }

    pub(crate) fn size(&self) -> usize {
        match self {
            Self::Serial(uf) => uf.size(),
            Self::Locking(uf) => uf.size(),
        }
    }

    pub(crate) fn find(&self, id: Id) -> Id {
        match self {
            Self::Serial(uf) => uf.find(id),
            Self::Locking(uf) => uf.find(id),
        }
    }

    /// Merges all pairs before returning, using Rayon for the locking backend.
    pub(crate) fn merge_batch(&mut self, pairs: &[(Id, Id)]) {
        use rayon::prelude::*;

        if let Self::Locking(uf) = self {
            let uf = &*uf;
            pairs.par_iter().for_each(|&(left, right)| {
                uf.merge_into_left(left, right);
            });
        } else {
            for &(left, right) in pairs {
                self.merge_into_left(left, right);
            }
        }
    }

    /// Merges the two sets into the current root of `left` and compresses both paths.
    pub(crate) fn merge_into_left(&mut self, left: Id, right: Id) -> Id {
        match self {
            Self::Serial(uf) => {
                let winner = uf.find(left);
                let loser = uf.find(right);
                if winner != loser {
                    uf.union(winner, loser);
                }
                for mut current in [left, right] {
                    while current != winner {
                        current = uf.replace_parent(current, winner);
                    }
                }
                winner
            }
            Self::Locking(uf) => uf.merge_into_left(left, right),
        }
    }
}

#[cfg(feature = "parallel")]
fn check_id_count(num_ids: usize) {
    assert!(
        u32::try_from(num_ids.saturating_sub(1)).is_ok(),
        "union-find ID count exceeds the range of Id"
    );
}

#[cfg(feature = "parallel")]
struct LockingNode<T> {
    parent: AtomicU32,
    root_lock: Mutex<T>,
}

/// A fixed-size union-find that locks roots during merges.
#[cfg(feature = "parallel")]
pub(crate) struct LockingUnionFind<T = ()> {
    nodes: Vec<LockingNode<T>>,
}

#[cfg(feature = "parallel")]
impl LockingUnionFind {
    pub(crate) fn new(num_ids: usize) -> Self {
        check_id_count(num_ids);
        Self {
            nodes: (0..num_ids)
                .map(|index| LockingNode {
                    parent: AtomicU32::new(Id::from(index).0),
                    root_lock: Mutex::new(()),
                })
                .collect(),
        }
    }

    /// Merges into the current root of `left` and compresses both input paths.
    pub(crate) fn merge_into_left(&self, left: Id, right: Id) -> Id {
        self.merge_with(left, right, |_, _| (true, ())).0
    }
}

#[cfg(feature = "parallel")]
impl<T> LockingUnionFind<T> {
    pub(crate) fn size(&self) -> usize {
        self.nodes.len()
    }

    fn parent(&self, id: Id) -> Id {
        Id(self.nodes[usize::from(id)].parent.load(Ordering::SeqCst))
    }

    fn set_parent(&self, id: Id, parent: Id) {
        self.nodes[usize::from(id)]
            .parent
            .store(parent.0, Ordering::SeqCst);
    }

    /// Returns a root observed during the traversal. A concurrent merge can retire it.
    pub(crate) fn find(&self, id: Id) -> Id {
        find_root(id, &|id| self.parent(id))
    }

    fn merge_with<R>(
        &self,
        left: Id,
        right: Id,
        combine: impl FnMut(&mut T, &mut T) -> (bool, R),
    ) -> (Id, Option<R>) {
        merge_locked(
            left,
            right,
            &|id| self.parent(id),
            &|id, parent| self.set_parent(id, parent),
            &|id| {
                self.nodes[usize::from(id)]
                    .root_lock
                    .lock()
                    .expect("union-find root mutex poisoned")
            },
            combine,
        )
    }
}

fn find_root(mut id: Id, parent: &impl Fn(Id) -> Id) -> Id {
    loop {
        let next = parent(id);
        if id == next {
            return id;
        }
        id = next;
    }
}

#[cfg(feature = "parallel")]
fn merge_locked<T, G: core::ops::DerefMut<Target = T>, R>(
    left: Id,
    right: Id,
    parent: &impl Fn(Id) -> Id,
    link: &impl Fn(Id, Id),
    lock: &impl Fn(Id) -> G,
    mut combine: impl FnMut(&mut T, &mut T) -> (bool, R),
) -> (Id, Option<R>) {
    let mut cursors = (left, right);
    loop {
        let roots = (find_root(cursors.0, parent), find_root(cursors.1, parent));
        match try_merge_locked((left, right), roots, parent, link, lock, &mut combine) {
            Ok(result) => return result,
            Err(next) => cursors = next,
        }
    }
}

#[cfg(feature = "parallel")]
fn try_merge_locked<T, G: core::ops::DerefMut<Target = T>, R>(
    (left, right): (Id, Id),
    (left_root, right_root): (Id, Id),
    parent: &impl Fn(Id) -> Id,
    link: &impl Fn(Id, Id),
    lock: &impl Fn(Id) -> G,
    combine: &mut impl FnMut(&mut T, &mut T) -> (bool, R),
) -> Result<(Id, Option<R>), (Id, Id)> {
    let first = left_root.min(right_root);
    let second = left_root.max(right_root);
    let mut first_payload = lock(first);
    let mut second_payload = (first != second).then(|| lock(second));
    let parents = (parent(left_root), parent(right_root));
    if parents != (left_root, right_root) {
        return Err(parents);
    }

    let (winner, result) = if let Some(second_payload) = second_payload.as_deref_mut() {
        let (keep_left, result) = if first == left_root {
            combine(&mut first_payload, second_payload)
        } else {
            combine(second_payload, &mut first_payload)
        };
        let (winner, loser) = if keep_left {
            (left_root, right_root)
        } else {
            (right_root, left_root)
        };
        link(loser, winner);
        (winner, Some(result))
    } else {
        (left_root, None)
    };
    // The winner's lock keeps it a root and excludes other compression in this set.
    for mut id in [left, right] {
        while id != winner {
            let next = parent(id);
            if next != winner {
                link(id, winner);
            }
            id = next;
        }
    }
    Ok((winner, result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(us: impl IntoIterator<Item = usize>) -> Vec<Id> {
        us.into_iter().map(|u| u.into()).collect()
    }

    #[test]
    fn union_find() {
        let n = 10;
        let id = Id::from;

        let mut uf = UnionFind::default();
        for _ in 0..n {
            uf.make_set();
        }

        // test the initial condition of everyone in their own set
        assert_eq!(
            (0..n).map(|i| uf.parent(Id::from(i))).collect::<Vec<_>>(),
            ids(0..n)
        );

        // build up one set
        uf.union(id(0), id(1));
        uf.union(id(0), id(2));
        uf.union(id(0), id(3));

        // build up another set
        uf.union(id(6), id(7));
        uf.union(id(6), id(8));
        uf.union(id(6), id(9));

        // this should compress all paths
        for i in 0..n {
            uf.find_mut(id(i));
        }

        // indexes:         0, 1, 2, 3, 4, 5, 6, 7, 8, 9
        let expected = vec![0, 0, 0, 0, 4, 5, 6, 6, 6, 6];
        assert_eq!(
            (0..n).map(|i| uf.parent(Id::from(i))).collect::<Vec<_>>(),
            ids(expected)
        );
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn backends_merge_into_left_and_compress_both_paths() {
        fn parent(uf: &UnionFindBackend, id: Id) -> Id {
            match uf {
                UnionFindBackend::Serial(uf) => uf.parent(id),
                UnionFindBackend::Locking(uf) => uf.parent(id),
            }
        }

        for mut uf in [
            UnionFindBackend::new_serial(8),
            UnionFindBackend::new_locking(8),
        ] {
            assert_eq!(uf.size(), 8);
            for id in ids(0..8) {
                assert_eq!(uf.find(id), id);
                assert_eq!(parent(&uf, id), id);
            }

            let id = Id::from;
            for (left, right) in [(1, 0), (2, 1), (3, 2), (5, 4), (6, 5), (7, 6)] {
                uf.merge_into_left(id(left), id(right));
            }
            assert_eq!(parent(&uf, id(0)), id(1));
            assert_eq!(parent(&uf, id(4)), id(5));

            assert_eq!(uf.merge_into_left(id(0), id(4)), id(3));
            for node in ids(0..8) {
                assert_eq!(parent(&uf, node), id(3));
                assert_eq!(uf.find(node), id(3));
            }
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn same_set_merge_compresses_both_paths() {
        let uf = LockingUnionFind::new(4);
        let id = Id::from;
        uf.merge_into_left(id(1), id(0));
        uf.merge_into_left(id(2), id(1));
        uf.merge_into_left(id(3), id(2));
        assert_eq!(uf.parent(id(0)), id(1));

        assert_eq!(uf.merge_into_left(id(0), id(1)), id(3));
        for node in ids(0..4) {
            assert_eq!(uf.parent(node), id(3));
        }
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn stale_root_validation_returns_advanced_cursors_without_linking() {
        let uf = LockingUnionFind::new(4);
        let id = Id::from;
        uf.merge_into_left(id(0), id(1));
        let left_root = uf.find(id(1));
        let right_root = uf.find(id(2));
        uf.merge_into_left(id(3), id(0));

        assert_eq!(
            try_merge_locked(
                (id(1), id(2)),
                (left_root, right_root),
                &|id| uf.parent(id),
                &|id, parent| uf.set_parent(id, parent),
                &|id| uf.nodes[usize::from(id)].root_lock.lock().unwrap(),
                &mut |_, _| (true, ())
            ),
            Err((id(3), id(2)))
        );
        assert_eq!(uf.parent(id(2)), id(2));
        assert_eq!(uf.parent(id(1)), id(0));
        assert_eq!(uf.merge_into_left(id(1), id(2)), id(3));
        assert_eq!(uf.parent(id(1)), id(3));
        assert_eq!(uf.parent(id(2)), id(3));
    }

    #[cfg(feature = "parallel")]
    #[test]
    fn concurrent_opposite_and_overlapping_merges() {
        use std::{sync::Barrier, thread};

        let id = Id::from;
        let pairs = [(0, 1), (1, 0), (2, 1), (3, 2)];
        let uf = LockingUnionFind::new(4);
        let start = Barrier::new(pairs.len());
        thread::scope(|scope| {
            for (left, right) in pairs {
                let (uf, start) = (&uf, &start);
                scope.spawn(move || {
                    start.wait();
                    uf.merge_into_left(id(left), id(right));
                });
            }
        });

        let roots: Vec<_> = (0..4)
            .map(id)
            .filter(|&node| uf.parent(node) == node)
            .collect();
        assert_eq!(roots.len(), 1);
        for mut node in ids(0..4) {
            // Bound the traversal so a cycle fails the assertion instead of hanging find.
            for _ in 0..uf.size() {
                node = uf.parent(node);
            }
            assert_eq!(node, roots[0]);
        }
    }
}
