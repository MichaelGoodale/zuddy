//! Zuddy is a crate for handling ZDDs
use std::{
    collections::BTreeSet,
    fmt::Debug,
    hash::Hash,
    marker::PhantomData,
    sync::atomic::{AtomicU64, Ordering},
};

use ahash::RandomState;
use mem_dbg::MemSize;

use crate::utils::op_cache::{BYTES_PER_SLOT, OpCache};
mod garbage;
mod hashtable;
mod parallelism;
mod raw;
mod temp_cache;
pub(crate) use temp_cache::{TempCache, TempCacheItem};

use raw::RawZddData;
pub(crate) use raw::ZddIndex;
use uuid::Uuid;

use crate::{
    manager::hashtable::{HashTable, slots::REGION_SIZE},
    utils::UsizeOrPositiveInfinity,
};

use super::{ONE_IDX, Operations, SetFamily, ZERO_IDX};

///Estimate of the number of threads used by Rayon, without using rayon to avoid miri issues.
fn default_num_threads() -> usize {
    let env_var = std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|s| s.parse().ok());
    match env_var {
        Some(x @ 1..) => x,
        _ => std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get),
    }
}

#[derive(Debug)]
///An arena for storing the data associated with different [`SetFamily`]s.
pub struct ZddHolder<V: Eq + Hash> {
    generation: AtomicU64,
    uniq_table: HashTable<V>,
    cache: OpCache<Operations<V>, ZddIndex<V>, RandomState>,
    size_caches: OpCache<SizeKey<V>, SizeValue, RandomState>,
    temp_cache_max: Option<u64>,
    cache_max: Option<u64>,
    max_table_size: Option<usize>,
    id: Uuid,
}

impl<V: Eq + Hash + Clone> ZddHolder<V> {
    ///Create a new [`ZddHolder`] to hold various ZDDs.
    #[must_use]
    pub fn new() -> ZddHolder<V> {
        Self::with_capacity(100)
    }

    ///Create a new [`ZddHolder`] to hold various ZDDs.
    #[must_use]
    pub fn with_capacity(n: usize) -> ZddHolder<V> {
        Self::with_capacity_and_splits(n, default_num_threads())
    }

    ///Create a new [`ZddHolder`] to hold various ZDDs.
    ///
    ///`n_region_splits` is how many sub-parts of the table are split up for different threads.
    ///Typically this should be equal to the number of parallel threads you will be using (by
    ///default it usess the number of rayon threads)
    #[must_use]
    pub fn with_capacity_and_splits(n: usize, n_region_splits: usize) -> ZddHolder<V> {
        let id = Uuid::new_v4();
        Self {
            generation: AtomicU64::new(0),
            uniq_table: HashTable::new(n, n_region_splits),
            size_caches: OpCache::with_hasher_and_capacity(
                n.saturating_mul(16).next_power_of_two(),
                RandomState::default(),
            ),
            temp_cache_max: None,
            cache_max: None,
            max_table_size: None,
            cache: OpCache::with_hasher_and_capacity(
                n.saturating_mul(64).next_power_of_two(),
                RandomState::default(),
            ),
            id,
        }
    }

    ///The current maximum size of temporary caches, `None` meaning unlimited
    pub fn temp_cache_size(&self) -> Option<u64> {
        self.temp_cache_max
    }

    ///Changes the maximum size of temporary cache. If `None`, there is no size limit.
    pub fn set_temp_cache_size(&mut self, size_in_bytes: Option<u64>) {
        self.temp_cache_max = size_in_bytes;
    }

    ///Builder style function to set the maximum size of the temporary cache.
    #[must_use]
    pub fn with_temp_cache_size(mut self, size_in_bytes: u64) -> Self {
        self.temp_cache_max = Some(size_in_bytes);
        self
    }

    ///The current limit in bytes of the cache for operations. `None` means unlimited.
    pub fn cache_size(&self) -> Option<u64> {
        self.cache_max
    }

    ///Sets the maximum size of the operation cache. Set to `None` for it to be uncapped.
    ///
    ///Caches may be emptied if necessary when changing the cache limit
    ///
    ///# Panics
    ///Will panic if the max size is too small to handle the cache overhead (e.g. 0 bytes)
    pub fn set_cache_size(&mut self, size_in_bytes: Option<u64>) {
        self.cache_max = size_in_bytes;
        self.enforce_new_cache_cap();
    }

    ///Builder style function to set the maximum size of the operation cache.
    ///
    ///# Panics
    ///Will panic if the max size is too small to handle the cache overhead (e.g. 0 bytes)
    #[must_use]
    pub fn with_cache_size(mut self, size_in_bytes: u64) -> Self {
        self.set_cache_size(Some(size_in_bytes));
        self
    }

    ///The current maximum number of nodes the unique table may grow to. If `None`, there is no limit.
    pub fn max_table_size(&self) -> Option<usize> {
        self.max_table_size
    }

    ///Changes the maximum number of nodes in the manager. If `None`, there is no size limit.
    ///The size is rounded up to a multiple of the internal region size.
    pub fn set_max_table_size(&mut self, size: Option<usize>) {
        self.max_table_size = size.map(|s| {
            s.max(REGION_SIZE)
                .div_ceil(REGION_SIZE)
                .max(1)
                .saturating_mul(REGION_SIZE)
        });
    }

    ///Builder style function to set the maximum number of nodes of the manager.
    ///The size is rounded up to a multiple of the internal region size.
    #[must_use]
    pub fn with_max_table_size(mut self, size: usize) -> Self {
        self.set_max_table_size(Some(size));
        self
    }

    ///Clears the cache (i.e. for profiling code)
    ///Does not perform GC.
    pub fn clear_cache(&self) {
        self.cache.clear();
        self.size_caches.clear();
    }

    ///Returns a [`HolderStats`]
    pub fn stats(&self) -> HolderStats {
        HolderStats {
            table_size: self.uniq_table.len(),
            used_data: self.uniq_table.n_used(),
            n_claimed_regions: self.uniq_table.n_claimed_regions(),
            n_regions: self.uniq_table.n_regions(),
        }
    }
}

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
///Statistics about the current ZDD Manager.
pub struct HolderStats {
    ///Number of possible slots.
    pub table_size: usize,
    ///Number of occupied slots
    pub used_data: usize,
    ///Number of claimed regions
    pub n_claimed_regions: usize,
    ///Number of regions
    pub n_regions: usize,
}

impl<V: Eq + Hash> ZddHolder<V> {
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }
}

impl<V: Eq + Hash + Clone> Default for ZddHolder<V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<V: Eq + Hash> ZddHolder<V> {
    ///Create a new [`SetFamily`] representing the empty family of sets ({}).
    ///
    ///```
    ///# use zuddy::ZddHolder;
    /// let holder = ZddHolder::<char>::new();
    /// let zero = holder.zero();
    /// assert!(zero.is_zero());
    /// assert_eq!(zero.members().count(), 0);
    ///```
    #[must_use]
    pub fn zero(&self) -> SetFamily<'_, V> {
        SetFamily {
            id: ZERO_IDX,
            phantom: PhantomData,
            manager: self,
        }
    }

    ///Create a new [`SetFamily`] representing the family containing only the empty set ({{}}).
    ///
    ///```
    ///# use zuddy::ZddHolder;
    /// let holder = ZddHolder::<char>::new();
    /// let one = holder.one();
    /// assert!(one.is_one());
    /// assert_eq!(one.members().collect::<Vec<_>>(), vec![vec![]]);
    ///```
    #[must_use]
    pub fn one(&self) -> SetFamily<'_, V> {
        SetFamily {
            id: ONE_IDX,
            phantom: PhantomData,
            manager: self,
        }
    }

    pub(crate) fn get_from_cache<'a>(&'a self, op: &Operations<V>) -> Option<SetFamily<'a, V>> {
        self.clear_caches_if_over();
        self.cache
            .get(op)
            .map(|s| SetFamily::from_set_family(s, self))
    }

    pub(crate) fn put_into_cache<'a>(
        &'a self,
        op: Operations<V>,
        value: SetFamily<'a, V>,
    ) -> SetFamily<'a, V> {
        self.clear_caches_if_over();
        self.cache.insert(op, value.as_raw());
        value
    }

    ///Counts the number of nodes currently held by the holder.
    #[must_use]
    pub fn n_nodes(&self) -> usize {
        self.uniq_table.n_used()
    }
}

#[derive(Debug, Clone, PartialOrd, Ord, PartialEq, Eq, Hash)]
pub(crate) enum SizeKey<V> {
    Size(ZddIndex<V>),
    NNodes(ZddIndex<V>),
    Min(ZddIndex<V>),
    Max(ZddIndex<V>),
    Bounds(ZddIndex<V>),
    EmptySet(ZddIndex<V>),
}

#[derive(Debug, Clone, PartialOrd, Ord, PartialEq, Eq, Hash)]
pub(crate) enum SizeValue {
    Size(UsizeOrPositiveInfinity),
    Min(UsizeOrPositiveInfinity),
    NNodes(usize),
    Max(usize),
    Bounds(UsizeOrPositiveInfinity, usize),
    EmptySet(bool),
}

impl MemSize for SizeValue {
    fn mem_size_rec(&self, _: mem_dbg::SizeFlags, _: &mut mem_dbg::HashMap<usize, usize>) -> usize {
        core::mem::size_of::<Self>()
    }
}

impl<V> MemSize for SizeKey<V> {
    fn mem_size_rec(&self, _: mem_dbg::SizeFlags, _: &mut mem_dbg::HashMap<usize, usize>) -> usize {
        core::mem::size_of::<Self>()
    }
}

impl SizeValue {
    pub fn unwrap_size(self) -> UsizeOrPositiveInfinity {
        let SizeValue::Size(x) = self else {
            panic!("Not a SizeValue::Size!")
        };
        x
    }

    pub fn unwrap_n_nodes(self) -> usize {
        let SizeValue::NNodes(x) = self else {
            panic!("Not a SizeValue::NNodes!")
        };
        x
    }

    pub fn unwrap_min(self) -> UsizeOrPositiveInfinity {
        let SizeValue::Min(x) = self else {
            panic!("Not a SizeValue::Size!")
        };
        x
    }

    pub fn unwrap_max(self) -> usize {
        let SizeValue::Max(x) = self else {
            panic!("Not a SizeValue::Size!")
        };
        x
    }

    pub fn unwrap_bounds(self) -> (UsizeOrPositiveInfinity, usize) {
        let SizeValue::Bounds(x, y) = self else {
            panic!("Not a SizeValue::Size!")
        };
        (x, y)
    }
}

#[cfg(test)]
impl<V> SizeKey<V> {
    fn check_same_type(&self, v: &SizeValue) -> bool {
        matches!(
            (self, v),
            (SizeKey::Size(_), SizeValue::Size(_))
                | (SizeKey::Min(_), SizeValue::Min(_))
                | (SizeKey::Max(_), SizeValue::Max(_))
                | (SizeKey::Bounds(..), SizeValue::Bounds(..))
                | (SizeKey::EmptySet(_), SizeValue::EmptySet(_))
                | (SizeKey::NNodes(_), SizeValue::NNodes(_))
        )
    }
}

impl<V: Eq + Hash> ZddHolder<V> {
    ///Maximum number of slots each regular cache may grow to under the current cap.
    fn cache_slot_budget(&self) -> usize {
        let Some(max) = self.cache_max else {
            return usize::MAX;
        };
        let per_cache_bytes = max / 2;
        let slots_per_cache = per_cache_bytes / BYTES_PER_SLOT;
        let pow2_headroom = slots_per_cache / 2;
        usize::try_from(pow2_headroom).unwrap_or(0)
    }

    ///Combined tracked size of the operation and size caches.
    fn regular_cache_size(&self) -> u64 {
        self.cache.size.load(Ordering::Acquire) + self.size_caches.size.load(Ordering::Acquire)
    }

    ///Empties the operation and size cache if it is too big for the current cache size,
    ///while resizing the cache to fit the new cap if necessary.
    ///
    ///# Panics
    ///Panics if there is no table that can be represented in the cache size.
    fn enforce_new_cache_cap(&self) {
        let Some(max) = self.cache_max else {
            return;
        };
        if self.regular_cache_size() <= max {
            return;
        }
        self.cache.clear_counted();
        self.size_caches.clear_counted();
        if self.regular_cache_size() <= max {
            return;
        }
        let slot_budget = self.cache_slot_budget();
        self.cache.force_resize(slot_budget);
        self.size_caches.force_resize(slot_budget);
        let shrunk = self.regular_cache_size();
        assert!(
            shrunk <= max,
            "A cache size of {max} bytes is impossible: the caches' slot tables alone occupy {shrunk} bytes"
        );
    }

    ///Halves the operation and size cache if their summed size is greater than the max size.
    fn clear_caches_if_over(&self) {
        if self
            .cache_max
            .is_some_and(|max| self.regular_cache_size() > max)
        {
            self.cache.clear_half();
            self.size_caches.clear_half();
        }
    }

    pub(crate) fn size_cache_get(&self, op: &SizeKey<V>) -> Option<SizeValue> {
        self.clear_caches_if_over();
        self.size_caches.get(op)
    }

    pub(crate) fn size_cache_insert(&self, key: SizeKey<V>, value: SizeValue) -> SizeValue {
        #[cfg(test)]
        assert!(
            key.check_same_type(&value),
            "Key and value must both be of agreeing types!"
        );
        self.clear_caches_if_over();
        self.size_caches.insert(key, value.clone());
        value
    }
}

impl<'a, V: Ord + Clone + Hash + Eq + Send + Sync> SetFamily<'a, V> {
    ///Creates a [`SetFamily`] from a [`BTreeSet<BTreeSet<V>>`].
    ///
    ///```
    ///use zuddy::{ZddHolder, SetFamily};
    ///let mut holder = ZddHolder::<char>::new();
    ///let sets = ["abcd", "ac", "a", "bc", "b", "c"];
    ///let x = sets.iter().map(|x| x.chars().collect()).collect();
    ///let z = SetFamily::from_sets(x, &holder);
    ///let members: Vec<String> = z.members().map(|x| x.into_iter().collect()).collect();
    ///assert_eq!(members, sets);
    ///```
    #[must_use]
    pub fn from_sets(sets: BTreeSet<BTreeSet<V>>, holder: &'a ZddHolder<V>) -> SetFamily<'a, V> {
        enum Task<V> {
            Split {
                set_start: usize,
                set_end: usize,
                skip: usize,
                contains_empty_set: bool,
            },
            Build {
                value: V,
            },
        }

        if sets.is_empty() {
            return holder.zero();
        }

        //We know that sets isn't empty because of previous checks.
        #[expect(clippy::missing_panics_doc)]
        if sets.len() == 1 && sets.first().unwrap().is_empty() {
            return holder.one();
        }

        let mut elems = Vec::with_capacity(sets.iter().map(BTreeSet::len).sum());
        let mut descriptors = Vec::with_capacity(sets.len());
        for set in sets {
            descriptors.push((elems.len(), set.len()));
            elems.extend(set);
        }
        let set_position = |i: usize, skip: usize| {
            let (offset, len) = descriptors[i];
            &elems[offset + skip..offset + len]
        };

        let mut stack = vec![Task::Split {
            set_start: 0,
            set_end: descriptors.len(),
            skip: 0,
            contains_empty_set: false,
        }];
        let mut results = vec![];

        while let Some(task) = stack.pop() {
            match task {
                Task::Split {
                    mut set_start,
                    set_end,
                    skip,
                    mut contains_empty_set,
                } => {
                    //We need to remove any empty sets since they come first in ordering.
                    if set_start < set_end && descriptors[set_start].1 == skip {
                        contains_empty_set = true;
                        set_start += 1;
                    }

                    if set_start == set_end {
                        results.push(if contains_empty_set {
                            holder.one()
                        } else {
                            holder.zero()
                        });
                        continue;
                    }

                    //If there's only single set left, we can do it directly.
                    if set_end - set_start == 1 {
                        let (offset, len) = descriptors[set_start];
                        let remaining = &elems[offset + skip..offset + len];
                        let mut node = holder.one();
                        for (i, value) in remaining.iter().enumerate().rev() {
                            let lo = if i == 0 && contains_empty_set {
                                holder.one()
                            } else {
                                holder.zero()
                            };
                            node = holder.get_node(value.clone(), lo, node);
                        }
                        results.push(node);
                        continue;
                    }

                    let value = set_position(set_start, skip)[0].clone();

                    //Find the first set that doesn't have the value.
                    let split = descriptors[set_start..set_end].partition_point(|(offset, len)| {
                        *len > skip && elems.get(offset + skip) == Some(&value)
                    });

                    stack.extend([
                        Task::Build { value },
                        Task::Split {
                            set_start,
                            set_end: set_start + split,
                            skip: skip + 1,
                            contains_empty_set: false,
                        },
                        Task::Split {
                            set_start: set_start + split,
                            set_end,
                            skip,
                            contains_empty_set,
                        },
                    ]);
                }
                #[expect(clippy::missing_panics_doc)]
                // each new build has two splits which add one value to results before.
                Task::Build { value } => {
                    let hi = results.pop().unwrap();
                    let lo = results.pop().unwrap();
                    results.push(holder.get_node(value, lo, hi));
                }
            }
        }
        //The initial split will add to results
        #[expect(clippy::missing_panics_doc)]
        results.pop().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    ///Fills the regular caches with entries via repeated unions.
    fn fill_caches(holder: &ZddHolder<usize>) {
        let y = holder.get_node(0, holder.zero(), holder.one());
        for i in 0..1000_usize {
            let z = holder.get_node(i + 1, holder.zero(), holder.one());
            let _ = holder.one().union(y.clone().union(z));
        }
    }

    #[test]
    fn set_cache_size_empties_caches_when_smaller() {
        let mut holder = ZddHolder::<usize>::new();
        let base = holder.regular_cache_size();
        fill_caches(&holder);
        assert!(holder.regular_cache_size() > base);

        holder.set_cache_size(Some(base));
        assert_eq!(holder.regular_cache_size(), base);
    }

    #[test]
    fn set_cache_size_shrinks_oversized_tables() {
        let mut holder = ZddHolder::<usize>::with_capacity(1000);
        fill_caches(&holder);
        assert!(holder.regular_cache_size() > 1024 * 1024);

        holder.set_cache_size(Some(64 * 1024));
        assert!(holder.regular_cache_size() <= 64 * 1024);
        assert!(holder.cache.capacity() <= 1024);
        assert!(holder.size_caches.capacity() <= 1024);
    }

    #[test]
    #[should_panic(expected = "impossible")]
    fn set_cache_size_below_overhead_panics() {
        let mut holder = ZddHolder::<usize>::new();
        holder.set_cache_size(Some(0));
    }

    #[test]
    fn gc_resize_respects_cache_cap() {
        let mut holder = ZddHolder::<usize>::with_capacity(1);
        holder.set_cache_size(Some(8192));
        let slot_budget = holder.cache_slot_budget();

        let _families = (0..200_usize)
            .map(|i| holder.get_node(i, holder.zero(), holder.one()))
            .collect::<Vec<_>>();
        assert!(holder.n_nodes() > 100);
        holder.gc(false);
        assert!(holder.cache.capacity() <= slot_budget);
        assert!(holder.size_caches.capacity() <= slot_budget);
    }

    #[test]
    fn cache_byte_cap_frees_memory() {
        let mut holder = ZddHolder::<usize>::new();
        let base = holder.regular_cache_size();
        holder.set_cache_size(Some(base + 4096));

        fill_caches(&holder);
        let size = holder.regular_cache_size();
        assert!(size < base + 4096 + 1000, "size {size} escaped the cap");
    }

    #[test]
    fn max_table_size_rounds_up_to_region_multiple() {
        use crate::manager::hashtable::slots::REGION_SIZE;

        let holder = ZddHolder::<usize>::new().with_max_table_size(1);
        assert_eq!(holder.max_table_size(), Some(REGION_SIZE));

        let holder = ZddHolder::<usize>::new().with_max_table_size(REGION_SIZE);
        assert_eq!(holder.max_table_size(), Some(REGION_SIZE));

        let holder = ZddHolder::<usize>::new().with_max_table_size(REGION_SIZE + 1);
        assert_eq!(holder.max_table_size(), Some(2 * REGION_SIZE));

        let holder = ZddHolder::<usize>::new().with_max_table_size(600);
        assert_eq!(holder.max_table_size(), Some(2 * REGION_SIZE));

        let mut holder = ZddHolder::<usize>::new();
        holder.set_max_table_size(Some(100));
        assert_eq!(holder.max_table_size(), Some(REGION_SIZE));

        holder.set_max_table_size(None);
        assert_eq!(holder.max_table_size(), None);
    }

    #[test]
    fn gc_with_odd_max_table_size_does_not_crash() {
        use crate::manager::hashtable::slots::REGION_SIZE;

        // Set a max_table_size that is NOT a multiple of REGION_SIZE.
        // It should be rounded up internally and GC should work correctly.
        let holder = ZddHolder::<usize>::with_capacity(REGION_SIZE).with_max_table_size(600);

        // Fill the table past 50% to trigger a resize during GC
        for i in 0..(REGION_SIZE - 10) {
            let _ = holder.get_node(i, holder.zero(), holder.one());
        }

        // This GC should resize and not cause OOB access
        holder.gc(true);

        // Table should still be usable
        for i in 0..100 {
            let _ = holder.get_node(i + 10000, holder.zero(), holder.one());
        }
    }
}
