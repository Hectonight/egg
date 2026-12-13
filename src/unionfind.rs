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
    parents: Vec<Id>,
}

impl UnionFind {
    pub fn make_set(&mut self) -> Id {
        let id = Id::from(self.parents.len());
        self.parents.push(id);
        id
    }

    pub fn size(&self) -> usize {
        self.parents.len()
    }

    fn parent(&self, query: Id) -> Id {
        self.parents[usize::from(query)]
    }

    fn parent_mut(&mut self, query: Id) -> &mut Id {
        &mut self.parents[usize::from(query)]
    }

    pub fn find(&self, mut current: Id) -> Id {
        while current != self.parent(current) {
            current = self.parent(current)
        }
        current
    }

    pub fn find_mut(&mut self, mut current: Id) -> Id {
        while current != self.parent(current) {
            let grandparent = self.parent(self.parent(current));
            *self.parent_mut(current) = grandparent;
            current = grandparent;
        }
        current
    }

    /// Given two leader ids, unions the two eclasses making root1 the leader.
    pub fn union(&mut self, root1: Id, root2: Id) -> Id {
        *self.parent_mut(root2) = root1;
        root1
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
            parents: (0..num_ids).map(Id::from).collect(),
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
                        let parent = uf.parent_mut(current);
                        current = core::mem::replace(parent, winner);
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
struct LockingNode {
    parent: AtomicU32,
    root_lock: Mutex<()>,
}

/// A fixed-size union-find that locks roots during merges.
#[cfg(feature = "parallel")]
pub(crate) struct LockingUnionFind {
    nodes: Vec<LockingNode>,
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
    pub(crate) fn find(&self, mut current: Id) -> Id {
        loop {
            let parent = self.parent(current);
            if parent == current {
                return current;
            }
            current = parent;
        }
    }

    /// Merges into the current root of `left` and compresses both input paths.
    pub(crate) fn merge_into_left(&self, left: Id, right: Id) -> Id {
        let mut cursors = (left, right);
        loop {
            let left_root = self.find(cursors.0);
            let right_root = self.find(cursors.1);
            match self.try_merge_roots(left, right, left_root, right_root) {
                Ok(winner) => return winner,
                Err(next_cursors) => cursors = next_cursors,
            }
        }
    }

    fn try_merge_roots(
        &self,
        left: Id,
        right: Id,
        left_root: Id,
        right_root: Id,
    ) -> Result<Id, (Id, Id)> {
        let first = left_root.min(right_root);
        let second = left_root.max(right_root);
        let _first = self.nodes[usize::from(first)]
            .root_lock
            .lock()
            .expect("union-find root mutex poisoned");
        let _second = (first != second).then(|| {
            self.nodes[usize::from(second)]
                .root_lock
                .lock()
                .expect("union-find root mutex poisoned")
        });

        let left_parent = self.parent(left_root);
        let right_parent = self.parent(right_root);
        if left_parent != left_root || right_parent != right_root {
            return Err((left_parent, right_parent));
        }

        if left_root != right_root {
            self.set_parent(right_root, left_root);
        }
        // The winner's lock keeps it a root and excludes other compression in this set.
        self.compress_path(left, left_root);
        self.compress_path(right, left_root);
        Ok(left_root)
    }

    fn compress_path(&self, mut current: Id, root: Id) {
        while current != root {
            let parent = self.parent(current);
            if parent != root {
                self.set_parent(current, root);
            }
            current = parent;
        }
    }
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
        assert_eq!(uf.parents, ids(0..n));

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
        assert_eq!(uf.parents, ids(expected));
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
            uf.try_merge_roots(id(1), id(2), left_root, right_root),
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
