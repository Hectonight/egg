use super::*;
#[cfg(feature = "parallel")]
use core::{
    cell::UnsafeCell,
    ops::{Deref, DerefMut},
};
#[cfg(feature = "parallel")]
use std::sync::{Mutex, MutexGuard};

#[derive(Clone)]
pub(crate) enum Classes<T> {
    Flat(HashMap<Id, T>),
    #[cfg(feature = "parallel")]
    Live(LiveClasses<T>),
}

impl<T> Default for Classes<T> {
    fn default() -> Self {
        Self::Flat(HashMap::default())
    }
}

impl<T> Classes<T> {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Flat(classes) => classes.len(),
            #[cfg(feature = "parallel")]
            Self::Live(classes) => classes.live,
        }
    }

    pub(crate) fn get(&self, id: &Id) -> Option<&T> {
        match self {
            Self::Flat(classes) => classes.get(id),
            #[cfg(feature = "parallel")]
            Self::Live(classes) => classes.slots.get(id)?.get(),
        }
    }

    pub(crate) fn get_mut(&mut self, id: &Id) -> Option<&mut T> {
        match self {
            Self::Flat(classes) => classes.get_mut(id),
            #[cfg(feature = "parallel")]
            Self::Live(classes) => classes.slots.get_mut(id)?.value.get_mut().as_mut(),
        }
    }

    pub(crate) fn insert(&mut self, id: Id, value: T) {
        match self {
            Self::Flat(classes) => {
                classes.insert(id, value);
            }
            #[cfg(feature = "parallel")]
            Self::Live(classes) => {
                if classes
                    .slots
                    .insert(id, ClassSlot::new(value))
                    .and_then(ClassSlot::into_inner)
                    .is_none()
                {
                    classes.live += 1;
                }
            }
        }
    }

    pub(crate) fn remove(&mut self, id: &Id) -> Option<T> {
        #[allow(deprecated)]
        match self {
            Self::Flat(classes) => classes.remove(id),
            #[cfg(feature = "parallel")]
            Self::Live(classes) => {
                let value = classes.slots.remove(id)?.into_inner()?;
                classes.live -= 1;
                Some(value)
            }
        }
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (&Id, &T)> {
        match self {
            Self::Flat(classes) => ClassIter::Flat(classes.iter()),
            Self::Live(classes) => ClassIter::Live {
                iter: classes
                    .slots
                    .iter()
                    .filter_map(|(id, slot)| Some((id, slot.get()?))),
                remaining: classes.live,
            },
        }
    }

    #[cfg(not(feature = "parallel"))]
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (&Id, &T)> {
        let Self::Flat(classes) = self;
        classes.iter()
    }

    pub(crate) fn values(&self) -> impl ExactSizeIterator<Item = &T> {
        self.iter().map(|(_, value)| value)
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn values_mut(&mut self) -> impl ExactSizeIterator<Item = &mut T> {
        match self {
            Self::Flat(classes) => ClassIter::Flat(classes.values_mut()),
            Self::Live(classes) => ClassIter::Live {
                iter: classes
                    .slots
                    .values_mut()
                    .filter_map(|slot| slot.value.get_mut().as_mut()),
                remaining: classes.live,
            },
        }
    }

    #[cfg(not(feature = "parallel"))]
    pub(crate) fn values_mut(&mut self) -> impl ExactSizeIterator<Item = &mut T> {
        let Self::Flat(classes) = self;
        classes.values_mut()
    }

    pub(crate) fn into_flat(self) -> HashMap<Id, T> {
        match self {
            Self::Flat(classes) => classes,
            #[cfg(feature = "parallel")]
            Self::Live(classes) => classes
                .slots
                .into_iter()
                .filter_map(|(id, slot)| Some((id, slot.into_inner()?)))
                .collect(),
        }
    }

    #[cfg(feature = "parallel")]
    pub(super) fn enable_live(&mut self) {
        let Self::Flat(classes) = self else {
            return;
        };
        let classes = core::mem::take(classes);
        *self = Self::Live(LiveClasses {
            live: classes.len(),
            slots: classes
                .into_iter()
                .map(|(id, value)| (id, ClassSlot::new(value)))
                .collect(),
        });
    }
}

impl<T> core::ops::Index<&Id> for Classes<T> {
    type Output = T;

    fn index(&self, id: &Id) -> &T {
        self.get(id).expect("missing e-class")
    }
}

#[cfg(feature = "parallel")]
enum ClassIter<F, L> {
    Flat(F),
    Live { iter: L, remaining: usize },
}

#[cfg(feature = "parallel")]
impl<F: ExactSizeIterator, L: Iterator<Item = F::Item>> Iterator for ClassIter<F, L> {
    type Item = F::Item;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Flat(iter) => iter.next(),
            Self::Live { iter, remaining } => {
                let item = iter.next()?;
                *remaining -= 1;
                Some(item)
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = match self {
            Self::Flat(iter) => iter.len(),
            Self::Live { remaining, .. } => *remaining,
        };
        (len, Some(len))
    }
}

#[cfg(feature = "parallel")]
impl<F: ExactSizeIterator, L: Iterator<Item = F::Item>> ExactSizeIterator for ClassIter<F, L> {}

impl<T: Debug> Debug for Classes<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}

#[cfg(feature = "serde-1")]
impl<T: Serialize> Serialize for Classes<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.iter())
    }
}

#[cfg(feature = "serde-1")]
impl<'de, T: Deserialize<'de>> Deserialize<'de> for Classes<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        HashMap::deserialize(deserializer).map(Self::Flat)
    }
}

#[cfg(feature = "parallel")]
#[derive(Clone)]
pub(crate) struct LiveClasses<T> {
    slots: HashMap<Id, ClassSlot<T>>,
    live: usize,
}

#[cfg(feature = "parallel")]
impl<T> LiveClasses<T> {
    /// Only this view can mutate slots through a shared reference. It borrows
    /// the store exclusively, so plain class references cannot coexist with it.
    pub(super) fn locked(&mut self) -> LockedClasses<'_, T> {
        LockedClasses(self)
    }
}

#[cfg(feature = "parallel")]
pub(super) struct LockedClasses<'a, T>(&'a mut LiveClasses<T>);

#[cfg(feature = "parallel")]
impl<T> LockedClasses<'_, T> {
    pub(super) fn lock(&self, id: Id) -> ClassGuard<'_, T> {
        let slot = &self.0.slots[&id];
        ClassGuard {
            slot,
            _guard: slot.lock.lock().unwrap(),
        }
    }

    pub(super) fn finish(self, removed: usize) {
        self.0.live -= removed;
    }
}

#[cfg(feature = "parallel")]
impl<T> Drop for LockedClasses<'_, T> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.live = self
                .0
                .slots
                .values_mut()
                .filter(|slot| slot.get().is_some())
                .count();
        }
    }
}

#[cfg(feature = "parallel")]
struct ClassSlot<T> {
    lock: Mutex<()>,
    value: UnsafeCell<Option<T>>,
}

#[cfg(feature = "parallel")]
// SAFETY: Shared access through Classes is read-only. LockedClasses requires
// an exclusive borrow of that store and only mutates a slot while locked.
unsafe impl<T: Send + Sync> Sync for ClassSlot<T> {}

#[cfg(feature = "parallel")]
impl<T> ClassSlot<T> {
    fn new(value: T) -> Self {
        Self {
            lock: Mutex::new(()),
            value: UnsafeCell::new(Some(value)),
        }
    }

    fn get(&self) -> Option<&T> {
        // SAFETY: Only called outside a LockedClasses borrow.
        unsafe { (*self.value.get()).as_ref() }
    }

    fn into_inner(self) -> Option<T> {
        self.value.into_inner()
    }
}

#[cfg(feature = "parallel")]
impl<T: Clone> Clone for ClassSlot<T> {
    fn clone(&self) -> Self {
        Self {
            lock: Mutex::new(()),
            value: UnsafeCell::new(self.get().cloned()),
        }
    }
}

#[cfg(feature = "parallel")]
pub(super) struct ClassGuard<'a, T> {
    slot: &'a ClassSlot<T>,
    _guard: MutexGuard<'a, ()>,
}

#[cfg(feature = "parallel")]
impl<T> Deref for ClassGuard<'_, T> {
    type Target = Option<T>;

    fn deref(&self) -> &Self::Target {
        // SAFETY: This guard holds the slot's mutex.
        unsafe { &*self.slot.value.get() }
    }
}

#[cfg(feature = "parallel")]
impl<T> DerefMut for ClassGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: This guard holds the slot's mutex and is exclusively borrowed.
        unsafe { &mut *self.slot.value.get() }
    }
}
