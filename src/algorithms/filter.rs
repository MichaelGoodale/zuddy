use std::hash::Hash;

use recursive::recursive;

use crate::{
    SetFamily,
    manager::{TempCache, ZddIndex},
};

impl<'a, V: Hash + Ord + Eq + Clone + Send + Sync> SetFamily<'a, V> {
    ///Keep only elements in [`SetFamily`] where `f` is true.
    ///
    ///It is defined as `f.filter_elements(p)` = { { x | x ∈ α ∧ p(x) } | α ∈ f }
    ///
    ///```
    ///# use std::collections::BTreeSet;
    ///# use zuddy::{ZddHolder, SetFamily};
    /// let holder = ZddHolder::<i32>::new();
    ///
    /// // Create set family: {1, 2}, {2, 3}, {2, 4}, {}
    /// let mut sets = BTreeSet::new();
    /// sets.insert(BTreeSet::from([1, 2]));
    /// sets.insert(BTreeSet::from([2, 3]));
    /// sets.insert(BTreeSet::from([2, 4]));
    /// sets.insert(BTreeSet::new());
    ///
    /// let z = SetFamily::from_sets(sets, &holder);
    /// let filtered = z.filter_elements(|x| x % 2 == 1);
    ///
    /// let members: Vec<Vec<i32>> = filtered.members().collect();
    /// assert_eq!(members, vec![vec![1], vec![3], vec![]]);
    ///```
    ///
    ///# Panics
    ///May panic if `self` is not a valid index in the [`ZddHolder`](crate::ZddHolder)
    #[must_use]
    pub fn filter_elements<F>(&self, f: F) -> SetFamily<'a, V>
    where
        F: Fn(&V) -> bool + Send + Sync,
    {
        let cache = self.manager().create_temporary_cache(self.n_nodes() * 2);
        self.clone().filter_elements_inner(&f, &cache)
    }

    #[recursive]
    fn filter_elements_inner<F>(
        self,
        f: &F,
        cache: &TempCache<'a, V, ZddIndex<V>>,
    ) -> SetFamily<'a, V>
    where
        F: Fn(&V) -> bool + Send + Sync,
    {
        if self.is_zero() || self.is_one() {
            return self;
        }

        if let Some(r) = cache.get(&self.as_raw()) {
            return r;
        }

        let (value, lo, hi) = self.get().expect("Invalid index");

        let lo = lo.filter_elements_inner(f, cache);
        let hi = hi.filter_elements_inner(f, cache);

        let r = if f(&value) {
            self.manager().get_node(value, lo, hi)
        } else {
            lo.union(hi)
        };

        cache.insert(self.as_raw(), r.clone());
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ZddHolder;
    use std::collections::BTreeSet;

    #[test]
    fn filter_removes_failing_elements() {
        let holder = ZddHolder::<i32>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from([1, 2]));
        sets.insert(BTreeSet::from([2, 3]));
        sets.insert(BTreeSet::from([2, 4]));
        sets.insert(BTreeSet::new());

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<i32>> = z.filter_elements(|x| x % 2 == 1).members().collect();

        assert_eq!(members, vec![vec![1], vec![3], vec![]]);
    }

    #[test]
    fn filter_keeps_everything_when_predicate_holds() {
        let holder = ZddHolder::<char>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from(['a', 'b']));
        sets.insert(BTreeSet::from(['b']));

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<char>> = z.filter_elements(|_| true).members().collect();

        assert_eq!(members, vec![vec!['a', 'b'], vec!['b']]);
    }

    #[test]
    fn filter_can_empty_the_family() {
        let holder = ZddHolder::<u32>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from([2, 4]));
        sets.insert(BTreeSet::from([4]));

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<u32>> = z.filter_elements(|x| x % 2 == 1).members().collect();

        assert_eq!(members, vec![vec![]]);
    }

    #[test]
    fn filter_deduplicates_colliding_sets() {
        let holder = ZddHolder::<i32>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from([1, 2]));
        sets.insert(BTreeSet::from([1, 3]));
        sets.insert(BTreeSet::from([2]));

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<i32>> = z.filter_elements(|x| x % 2 == 1).members().collect();

        assert_eq!(members, vec![vec![1, 3], vec![1], vec![]]);
    }

    #[test]
    fn filter_on_dense_zdd() {
        let holder = ZddHolder::<u32>::new();

        let zdd = holder.all_subsets(0..12);
        let filtered = zdd.filter_elements(|x| x % 2 == 0);

        let actual: BTreeSet<BTreeSet<u32>> = filtered.members().map(BTreeSet::from_iter).collect();
        let expected: BTreeSet<BTreeSet<u32>> = holder
            .all_subsets((0..12).step_by(2))
            .members()
            .map(BTreeSet::from_iter)
            .collect();

        assert_eq!(actual, expected);
        assert_eq!(actual.len(), 64);

        let identity: BTreeSet<BTreeSet<u32>> = zdd
            .filter_elements(|_| true)
            .members()
            .map(BTreeSet::from_iter)
            .collect();
        let original: BTreeSet<BTreeSet<u32>> = zdd.members().map(BTreeSet::from_iter).collect();

        assert_eq!(identity, original);
        assert_eq!(original.len(), 4096);
    }
}
