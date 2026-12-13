use super::*;
use core::fmt;
#[cfg(feature = "parallel")]
use core::hash::BuildHasher as _;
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
    Sharded(Box<[MemoShard<L>]>),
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
            Self::Sharded(shards) => shards[shard_index(node)]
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
            Self::Sharded(shards) => shards[shard_index(&node)]
                .0
                .get_mut()
                .unwrap()
                .insert(node, id),
        }
    }

    pub(super) fn len(&self) -> usize {
        match self {
            Self::Flat(map) => map.len(),
            #[cfg(feature = "parallel")]
            Self::Sharded(shards) => shards
                .iter()
                .map(|shard| shard.0.read().unwrap().len())
                .sum(),
        }
    }

    pub(super) fn into_flat(self) -> HashMap<L, Id> {
        match self {
            Self::Flat(map) => map,
            #[cfg(feature = "parallel")]
            Self::Sharded(shards) => shards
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
            Self::Sharded(shards) => {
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
        let per_shard = map.len().div_ceil(SHARDS);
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
        *self = Self::Sharded(shards.into_boxed_slice());
    }

    pub(super) fn insert_shared(&self, node: L, id: Id) -> Option<Id> {
        let Self::Sharded(shards) = self else {
            unreachable!("direct rebuild requires a sharded memo");
        };
        shards[shard_index(&node)]
            .0
            .write()
            .unwrap()
            .insert(node, id)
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
            Self::Sharded(shards) => Self::Sharded(
                shards
                    .iter()
                    .map(|shard| MemoShard(RwLock::new(shard.0.read().unwrap().clone())))
                    .collect(),
            ),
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
    use std::{sync::mpsc, thread};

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
        let Memo::Sharded(shards) = &memo else {
            unreachable!()
        };

        let guard = shards[busy_shard].0.write().unwrap();
        thread::scope(|scope| {
            let (inserted, done) = mpsc::channel();
            let memo = &memo;
            let node = available.clone();
            scope.spawn(move || {
                inserted
                    .send(memo.insert_shared(node, Id::from(1)))
                    .unwrap()
            });
            let result = done.recv_timeout(Duration::from_secs(2));
            drop(guard);
            assert_eq!(result.unwrap(), None);
        });

        assert_eq!(memo.get(&busy), Some(Id::from(0)));
        assert_eq!(
            memo.insert_shared(available.clone(), Id::from(2)),
            Some(Id::from(1))
        );
        assert_eq!(memo.clone().into_flat().get(&available), Some(&Id::from(2)));
        assert_eq!(memo.len(), 2);
    }
}
