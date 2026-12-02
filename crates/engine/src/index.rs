//! Fixed-capacity hash index from an identifier to a `u32` storage position.
//!
//! Open addressing with linear probing over a power-of-two bucket array of at
//! least twice the capacity (load factor at most 1/2), allocated once.
//! Deletion uses backward shifting, so no deletion marker accumulates and
//! probe sequences stay as short as after a fresh insertion.
//!
//! Complexity: expected O(1) per lookup, insertion and deletion at load ≤ 1/2
//! for keys the hash spreads uniformly (about 1.5 probes for a hit and 2.5 for
//! a miss under the uniform-hashing model). Worst case O(capacity): keys whose
//! hashes collide form one cluster that every lookup in it scans. The index
//! never grows, never allocates after construction and never fails an
//! insertion that respects its capacity.
//!
//! The hash is a fixed, unkeyed SplitMix64 finalizer, so the layout is
//! deterministic across runs (replay compares states exactly). It is not
//! resistant to adversarially chosen keys; identifiers come from this engine
//! or the venue, not from arbitrary third parties.

/// A key with a deterministic 64-bit hash and a placeholder for vacant
/// buckets (never compared while the bucket is vacant).
pub trait IndexKey: Copy + Eq {
    const VACANT: Self;
    fn index_hash(&self) -> u64;
}

/// SplitMix64 finalizer.
pub const fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Hash of a 128-bit value: both halves pass through the finalizer.
pub const fn mix128(value: u128) -> u64 {
    mix64((value as u64) ^ mix64((value >> 64) as u64))
}

/// Value of a vacant bucket.
const VACANT_VALUE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Bucket<K> {
    key: K,
    value: u32,
}

/// See the module documentation. Values must be below `u32::MAX`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FixedIndex<K> {
    buckets: Vec<Bucket<K>>,
    mask: usize,
    len: usize,
    capacity: usize,
}

impl<K: IndexKey> FixedIndex<K> {
    /// Allocates `max(2, next_power_of_two(2 × capacity))` buckets. `None`
    /// when that size overflows `usize`.
    pub fn with_capacity(capacity: usize) -> Option<Self> {
        let buckets = capacity
            .checked_mul(2)?
            .max(2)
            .checked_next_power_of_two()?;
        Some(Self {
            buckets: vec![
                Bucket {
                    key: K::VACANT,
                    value: VACANT_VALUE
                };
                buckets
            ],
            mask: buckets - 1,
            len: 0,
            capacity,
        })
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    pub const fn has_room(&self) -> bool {
        self.len < self.capacity
    }

    /// Bucket count, for the memory footprint.
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }

    /// Heap bytes held by the bucket array.
    pub fn heap_bytes(&self) -> usize {
        self.buckets.len() * size_of::<Bucket<K>>()
    }

    fn home(&self, key: &K) -> usize {
        // Truncation to the bucket mask is the intended reduction.
        (key.index_hash() as usize) & self.mask
    }

    /// The position of `key`, if present.
    pub fn get(&self, key: &K) -> Option<u32> {
        let mut at = self.home(key);
        loop {
            let bucket = &self.buckets[at];
            if bucket.value == VACANT_VALUE {
                return None;
            }
            if bucket.key == *key {
                return Some(bucket.value);
            }
            at = (at + 1) & self.mask;
        }
    }

    /// Number of buckets probed to find `key` or prove its absence (1 for an
    /// immediate hit or vacancy). Diagnostic for collision measurements.
    pub fn probe_length(&self, key: &K) -> usize {
        let mut at = self.home(key);
        let mut probes = 1;
        loop {
            let bucket = &self.buckets[at];
            if bucket.value == VACANT_VALUE || bucket.key == *key {
                return probes;
            }
            probes += 1;
            at = (at + 1) & self.mask;
        }
    }

    /// Inserts `key → value`. Preconditions, checked by every caller before
    /// its commit: `key` is absent, `has_room()` and `value < u32::MAX`.
    /// Under them it cannot fail: at most half the buckets are occupied, so
    /// the probe reaches a vacant bucket.
    pub fn insert(&mut self, key: K, value: u32) {
        debug_assert!(self.has_room() && value != VACANT_VALUE && self.get(&key).is_none());
        let mut at = self.home(&key);
        while self.buckets[at].value != VACANT_VALUE {
            at = (at + 1) & self.mask;
        }
        self.buckets[at] = Bucket { key, value };
        self.len += 1;
    }

    /// Removes every entry, keeping the bucket array (no allocation). Cold
    /// path: O(buckets).
    pub fn clear(&mut self) {
        for bucket in &mut self.buckets {
            *bucket = Bucket {
                key: K::VACANT,
                value: VACANT_VALUE,
            };
        }
        self.len = 0;
    }

    /// Removes `key`, returning its value. Backward-shift deletion: each
    /// following entry of the cluster moves into the gap unless its home lies
    /// cyclically after the gap.
    pub fn remove(&mut self, key: &K) -> Option<u32> {
        let mut gap = self.home(key);
        loop {
            let bucket = self.buckets[gap];
            if bucket.value == VACANT_VALUE {
                return None;
            }
            if bucket.key == *key {
                break;
            }
            gap = (gap + 1) & self.mask;
        }
        let removed = self.buckets[gap].value;
        let mut at = (gap + 1) & self.mask;
        loop {
            let bucket = self.buckets[at];
            if bucket.value == VACANT_VALUE {
                break;
            }
            let home = self.home(&bucket.key);
            // Distance from home to `at` and from the gap to `at`, cyclic.
            let displacement = at.wrapping_sub(home) & self.mask;
            let gap_distance = at.wrapping_sub(gap) & self.mask;
            if displacement >= gap_distance {
                self.buckets[gap] = bucket;
                gap = at;
            }
            at = (at + 1) & self.mask;
        }
        self.buckets[gap] = Bucket {
            key: K::VACANT,
            value: VACANT_VALUE,
        };
        self.len -= 1;
        Some(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::{FixedIndex, IndexKey};

    /// A key with a chosen hash, to force collisions.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    struct Key {
        id: u32,
        hash: u64,
    }

    impl IndexKey for Key {
        const VACANT: Self = Self { id: 0, hash: 0 };
        fn index_hash(&self) -> u64 {
            self.hash
        }
    }

    fn key(id: u32, hash: u64) -> Key {
        Key { id, hash }
    }

    #[test]
    fn sizes_to_twice_the_capacity() {
        let index = FixedIndex::<Key>::with_capacity(4_096).expect("fits");
        assert_eq!(index.bucket_count(), 8_192);
        assert_eq!(
            FixedIndex::<Key>::with_capacity(0)
                .expect("fits")
                .bucket_count(),
            2
        );
        assert_eq!(
            FixedIndex::<Key>::with_capacity(3)
                .expect("fits")
                .bucket_count(),
            8
        );
        assert!(FixedIndex::<Key>::with_capacity(usize::MAX).is_none());
    }

    #[test]
    fn colliding_keys_survive_deletion_and_reinsertion() {
        let mut index = FixedIndex::with_capacity(8).expect("fits");
        // Five keys share home 7 and wrap around the 16-bucket array.
        for id in 1..=5 {
            index.insert(key(id, 7), id * 10);
        }
        index.insert(key(6, 8), 60);
        assert_eq!(index.probe_length(&key(5, 7)), 5);
        assert_eq!(index.remove(&key(2, 7)), Some(20));
        for id in [1, 3, 4, 5] {
            assert_eq!(index.get(&key(id, 7)), Some(id * 10));
        }
        assert_eq!(index.get(&key(6, 8)), Some(60));
        assert_eq!(index.get(&key(2, 7)), None);
        assert_eq!(index.remove(&key(2, 7)), None);
        index.insert(key(2, 7), 21);
        assert_eq!(index.get(&key(2, 7)), Some(21));
        for id in [1, 3, 4, 5, 2] {
            assert!(index.remove(&key(id, 7)).is_some());
        }
        assert_eq!(index.get(&key(6, 8)), Some(60));
        assert_eq!(
            index.probe_length(&key(6, 8)),
            1,
            "shifted back to its home"
        );
        assert_eq!(index.len(), 1);
    }

    #[test]
    fn wrapping_clusters_match_a_reference_map() {
        let mut index = FixedIndex::with_capacity(32).expect("fits");
        let mut reference: Vec<(Key, u32)> = Vec::new();
        let mut state: u64 = 99;
        for step in 0..20_000_u32 {
            state = super::mix64(state.wrapping_add(step as u64));
            // Few distinct homes near the end of the array: heavy wrapping.
            let candidate = key((state % 48) as u32, 60 + state % 4);
            let present = reference.iter().position(|(k, _)| *k == candidate);
            match present {
                Some(at) if !state.is_multiple_of(3) => {
                    assert_eq!(index.remove(&candidate), Some(reference[at].1));
                    reference.swap_remove(at);
                }
                None if index.has_room() => {
                    index.insert(candidate, step);
                    reference.push((candidate, step));
                }
                _ => {}
            }
            assert_eq!(index.len(), reference.len());
            for (k, v) in &reference {
                assert_eq!(index.get(k), Some(*v));
            }
        }
    }
}
