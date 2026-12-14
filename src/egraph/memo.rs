use super::*;
use core::fmt;
#[cfg(feature = "parallel")]
use core::hash::BuildHasher as _;
#[cfg(feature = "parallel")]
use core::sync::atomic::{AtomicUsize, Ordering};
#[cfg(feature = "parallel")]
use std::sync::RwLock;

#[cfg(feature = "parallel")]
const SHARDS: usize = 64;

#[cfg(feature = "parallel")]
#[repr(align(64))]
pub(super) struct MemoShard<L>(RwLock<HashMap<L, Id>>);

pub(super) enum Memo<L> {
    Flat(HashMap<L, Id>),
    #[cfg(feature = "parallel")]
    Sharded {
        shards: Box<[MemoShard<L>]>,
        len: usize,
    },
}

impl<L> Default for Memo<L> {
    fn default() -> Self {
        Self::Flat(HashMap::default())
    }
}

impl<L: Language> Memo<L> {
    pub(super) fn get(&self, node: &L) -> Option<Id> {
        match self {
            Self::Flat(map) => map.get(node).copied(),
            #[cfg(feature = "parallel")]
            Self::Sharded { shards, .. } => shards[shard_index(node)]
                .0
                .read()
                .unwrap()
                .get(node)
                .copied(),
        }
    }

    pub(super) fn insert(&mut self, node: L, id: Id) -> Option<Id> {
        match self {
            Self::Flat(map) => map.insert(node, id),
            #[cfg(feature = "parallel")]
            Self::Sharded { shards, len } => {
                let previous = shards[shard_index(&node)]
                    .0
                    .get_mut()
                    .unwrap()
                    .insert(node, id);
                *len += usize::from(previous.is_none());
                previous
            }
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Flat(map) => map.len(),
            #[cfg(feature = "parallel")]
            Self::Sharded { len, .. } => *len,
        }
    }

    #[cfg(all(test, feature = "parallel"))]
    pub(super) fn actual_len(&self) -> usize {
        match self {
            Self::Flat(map) => map.len(),
            Self::Sharded { shards, .. } => shards
                .iter()
                .map(|shard| shard.0.read().unwrap().len())
                .sum(),
        }
    }

    pub(super) fn into_flat(self) -> HashMap<L, Id> {
        match self {
            Self::Flat(map) => map,
            #[cfg(feature = "parallel")]
            Self::Sharded { shards, .. } => shards
                .into_vec()
                .into_iter()
                .flat_map(|shard| shard.0.into_inner().unwrap())
                .collect(),
        }
    }

    fn for_each_entry<E>(&self, mut visit: impl FnMut(&L, &Id) -> Result<(), E>) -> Result<(), E> {
        let mut visit_map = |map: &HashMap<L, Id>| {
            for (node, id) in map {
                visit(node, id)?;
            }
            Ok(())
        };
        match self {
            Self::Flat(map) => visit_map(map),
            #[cfg(feature = "parallel")]
            Self::Sharded { shards, .. } => {
                for shard in shards {
                    visit_map(&shard.0.read().unwrap())?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(feature = "parallel")]
impl<L: Language> Memo<L> {
    /// Move the memo into permanent shards when selecting direct rebuild.
    pub(super) fn enable_shards(&mut self) {
        let Self::Flat(map) = self else { return };
        let len = map.len();
        let per_shard = len.div_ceil(SHARDS);
        let mut shards: Vec<_> = (0..SHARDS)
            .map(|_| MemoShard(RwLock::new(hashmap_with_capacity(per_shard))))
            .collect();
        for (node, id) in core::mem::take(map) {
            shards[shard_index(&node)]
                .0
                .get_mut()
                .unwrap()
                .insert(node, id);
        }
        *self = Self::Sharded {
            shards: shards.into_boxed_slice(),
            len,
        };
    }

    pub(super) fn parallel_writes(&mut self) -> MemoWrites<'_, L> {
        let Self::Sharded { shards, len } = self else {
            unreachable!("direct rebuild requires a sharded memo");
        };
        MemoWrites {
            shards,
            len,
            added: AtomicUsize::new(0),
        }
    }
}

/// An exclusive memo borrow keeps the cached length private until workers join.
#[cfg(feature = "parallel")]
pub(super) struct MemoWrites<'a, L> {
    shards: &'a [MemoShard<L>],
    len: &'a mut usize,
    added: AtomicUsize,
}

#[cfg(feature = "parallel")]
impl<L> MemoWrites<'_, L> {
    pub(super) fn worker(&self) -> MemoWriter<'_, L> {
        MemoWriter {
            shards: self.shards,
            total_added: &self.added,
            added: 0,
        }
    }
}

#[cfg(feature = "parallel")]
impl<L> Drop for MemoWrites<'_, L> {
    fn drop(&mut self) {
        *self.len += *self.added.get_mut();
    }
}

#[cfg(feature = "parallel")]
pub(super) struct MemoWriter<'a, L> {
    shards: &'a [MemoShard<L>],
    total_added: &'a AtomicUsize,
    added: usize,
}

#[cfg(feature = "parallel")]
impl<L: Language> MemoWriter<'_, L> {
    pub(super) fn insert(&mut self, node: L, id: Id) -> Option<Id> {
        let previous = self.shards[shard_index(&node)]
            .0
            .write()
            .unwrap()
            .insert(node, id);
        self.added += usize::from(previous.is_none());
        previous
    }
}

#[cfg(feature = "parallel")]
impl<L> Drop for MemoWriter<'_, L> {
    fn drop(&mut self) {
        if self.added != 0 {
            self.total_added.fetch_add(self.added, Ordering::Relaxed);
        }
    }
}

#[cfg(feature = "parallel")]
fn shard_index(node: &impl Language) -> usize {
    let hash = BuildHasher::default().hash_one(node);
    ((hash ^ (hash >> 32)) as usize) & (SHARDS - 1)
}

impl<L: Language> Clone for Memo<L> {
    fn clone(&self) -> Self {
        match self {
            Self::Flat(map) => Self::Flat(map.clone()),
            #[cfg(feature = "parallel")]
            Self::Sharded { shards, len } => Self::Sharded {
                shards: shards
                    .iter()
                    .map(|shard| MemoShard(RwLock::new(shard.0.read().unwrap().clone())))
                    .collect(),
                len: *len,
            },
        }
    }
}

impl<L: Language> fmt::Debug for Memo<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut map = f.debug_map();
        self.for_each_entry(|node, id| {
            map.entry(node, id);
            Ok(())
        })?;
        map.finish()
    }
}

#[cfg(feature = "serde-1")]
impl<L: Language + Serialize> Serialize for Memo<L> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeSeq;
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        self.for_each_entry(|node, id| seq.serialize_element(&(node, id)))?;
        seq.end()
    }
}

#[cfg(feature = "serde-1")]
impl<'de, L: Language + Deserialize<'de>> Deserialize<'de> for Memo<L> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        vectorize::deserialize(deserializer).map(Self::Flat)
    }
}

#[cfg(all(test, feature = "parallel"))]
mod tests {
    use super::*;
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::{Barrier, mpsc},
        thread,
    };

    #[test]
    fn a_write_to_another_shard_does_not_wait_for_a_locked_shard() {
        let busy = SymbolLang::leaf("busy");
        let busy_shard = shard_index(&busy);
        let available = (0..SHARDS)
            .map(|i| SymbolLang::leaf(format!("available-{i}")))
            .find(|node| shard_index(node) != busy_shard)
            .unwrap();
        let mut memo = Memo::default();
        memo.insert(busy.clone(), Id::from(0));
        memo.enable_shards();
        let writes = memo.parallel_writes();
        let guard = writes.shards[busy_shard].0.write().unwrap();
        thread::scope(|scope| {
            let (inserted, done) = mpsc::channel();
            let writes = &writes;
            let node = available.clone();
            scope.spawn(move || {
                inserted
                    .send(writes.worker().insert(node, Id::from(1)))
                    .unwrap()
            });
            let result = done.recv_timeout(Duration::from_secs(2));
            drop(guard);
            assert_eq!(result.unwrap(), None);
        });

        assert_eq!(
            writes.worker().insert(available.clone(), Id::from(2)),
            Some(Id::from(1))
        );
        drop(writes);
        assert_eq!(memo.get(&busy), Some(Id::from(0)));
        assert_eq!(memo.clone().into_flat().get(&available), Some(&Id::from(2)));
        assert_eq!(memo.len(), 2);
    }

    #[test]
    fn memo_length_counts_each_key_once_across_workers() {
        let existing = SymbolLang::leaf("existing");
        let unique = SymbolLang::leaf("unique");
        let shared = SymbolLang::leaf("shared");
        let mut memo = Memo::default();
        memo.insert(existing.clone(), Id::from(0));
        memo.enable_shards();
        assert_eq!(memo.len(), 1);
        assert_eq!(memo.insert(existing, Id::from(1)), Some(Id::from(0)));
        assert_eq!(memo.insert(unique, Id::from(2)), None);
        assert_eq!(memo.len(), 2);

        let writes = memo.parallel_writes();
        let barrier = Barrier::new(2);
        thread::scope(|scope| {
            let first = scope.spawn(|| {
                let mut writer = writes.worker();
                barrier.wait();
                writer.insert(shared.clone(), Id::from(3))
            });
            let mut writer = writes.worker();
            barrier.wait();
            let second = writer.insert(shared.clone(), Id::from(4));
            assert_ne!(first.join().unwrap().is_none(), second.is_none());
        });
        drop(writes);
        assert_eq!(memo.len(), 3);
        assert_eq!(memo.len(), memo.actual_len());
        assert_eq!(memo.clone().len(), 3);
    }

    #[test]
    fn worker_panic_commits_insertions_to_memo_length() {
        let mut memo = Memo::default();
        memo.enable_shards();
        let result = catch_unwind(AssertUnwindSafe(|| {
            let writes = memo.parallel_writes();
            thread::scope(|scope| {
                scope.spawn(|| {
                    let mut writer = writes.worker();
                    assert_eq!(
                        writer.insert(SymbolLang::leaf("committed"), Id::from(0)),
                        None
                    );
                    panic!("simulated worker panic after insertion");
                });
            });
        }));
        assert!(result.is_err());
        assert_eq!(memo.len(), 1);
        assert_eq!(memo.len(), memo.actual_len());
    }
}
