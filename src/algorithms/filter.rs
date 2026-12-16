use std::hash::Hash;

use recursive::recursive;

use crate::{
    SetFamily,
    manager::{TempCache, ZddIndex},
};

impl<'a, V: Hash + Ord + Eq + Clone + Send + Sync> SetFamily<'a, V> {
    ///Removes all elements of every set in the [`SetFamily`] for which `f` returns `false`.
    ///
    ///Sets may become empty or duplicate after removal, the resulting [`SetFamily`] contains each
    ///remaining set once.
    ///
    ///It is defined as `f.filter(p)` = { { x | x ∈ α ∧ p(x) } | α ∈ f }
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
    /// let filtered = z.filter(|x| x % 2 == 1);
    ///
    /// let members: Vec<Vec<i32>> = filtered.members().collect();
    /// assert_eq!(members, vec![vec![1], vec![3], vec![]]);
    ///```
    ///
    ///# Panics
    ///May panic if `self` is not a valid index in the [`ZddHolder`](crate::ZddHolder)
    #[must_use]
    pub fn filter<F>(&self, f: F) -> SetFamily<'a, V>
    where
        F: Fn(&V) -> bool + Send + Sync,
    {
        let cache = self.manager().create_temporary_cache(self.n_nodes() * 2);
        self.clone().filter_inner(&f, &cache)
    }

    #[recursive]
    fn filter_inner<F>(self, f: &F, cache: &TempCache<'a, V, ZddIndex<V>>) -> SetFamily<'a, V>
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

        let lo = lo.filter_inner(f, cache);
        let hi = hi.filter_inner(f, cache);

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
        let members: Vec<Vec<i32>> = z.filter(|x| x % 2 == 1).members().collect();

        assert_eq!(members, vec![vec![1], vec![3], vec![]]);
    }

    #[test]
    fn filter_keeps_everything_when_predicate_holds() {
        let holder = ZddHolder::<char>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from(['a', 'b']));
        sets.insert(BTreeSet::from(['b']));

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<char>> = z.filter(|_| true).members().collect();

        assert_eq!(members, vec![vec!['a', 'b'], vec!['b']]);
    }

    #[test]
    fn filter_can_empty_the_family() {
        let holder = ZddHolder::<u32>::new();

        let mut sets = BTreeSet::new();
        sets.insert(BTreeSet::from([2, 4]));
        sets.insert(BTreeSet::from([4]));

        let z = SetFamily::from_sets(sets, &holder);
        let members: Vec<Vec<u32>> = z.filter(|x| x % 2 == 1).members().collect();

        assert_eq!(members, vec![vec![]]);
    }
}
