//! Compact row/attribute map for typed runtime rows.
//!
//! [`RowMap`] stores entries as a sorted `Vec<(AttrKey, V)>` instead of a
//! `BTreeMap<String, V>`. Typed rows (catalog/document attributes, register
//! dimensions/resources, tabular rows, ...) are small (typically a handful of
//! fields) but there are millions of them on real infobases; a `BTreeMap` node
//! reserves 11 key/value slots even for a single entry (about 69% empty slots
//! on ZUP) while also allocating a separate key string per row.
//!
//! - Iteration order is deterministic and identical to `BTreeMap<String, V>`
//!   (ascending lexicographic order of keys), so snapshots and exported data
//!   stay byte-for-byte stable.
//! - Keys are interned process-wide as `Arc<str>` ([`AttrKey`]), so repeated
//!   attribute names across rows share one immutable string buffer. Keys are
//!   immutable, so sharing never couples mutation of different rows.
//! - Lookup is a binary search over a contiguous slice (cache friendly);
//!   insertion/removal keeps the slice sorted.

use std::borrow::Borrow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{Deref, Index, IndexMut};
use std::sync::{Arc, OnceLock};

/// Interned, immutable attribute name.
///
/// Cloning is cheap (an `Arc` bump) and equal names always share the same
/// string buffer (see [`AttrKey::shares_allocation`]).
#[derive(Clone)]
pub struct AttrKey(Arc<str>);

fn global_interner() -> &'static std::sync::Mutex<HashSet<Arc<str>>> {
    static INTERNER: OnceLock<std::sync::Mutex<HashSet<Arc<str>>>> = OnceLock::new();
    INTERNER.get_or_init(|| std::sync::Mutex::new(HashSet::new()))
}

thread_local! {
    static LOCAL_KEYS: RefCell<HashMap<String, Arc<str>>> = RefCell::new(HashMap::new());
}

fn intern_global(text: &str) -> Arc<str> {
    let mut set = match global_interner().lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(existing) = set.get(text) {
        return Arc::clone(existing);
    }
    let arc: Arc<str> = Arc::from(text);
    set.insert(Arc::clone(&arc));
    arc
}

impl AttrKey {
    /// Interns `text` and returns its shared key.
    pub fn new(text: &str) -> Self {
        // Hot path: attribute names repeat on every row. The per-thread cache
        // avoids both the global mutex and a String allocation on a hit.
        LOCAL_KEYS.with(|cache| {
            let mut cache = cache.borrow_mut();
            if let Some(hit) = cache.get(text) {
                return AttrKey(Arc::clone(hit));
            }
            let arc = intern_global(text);
            cache.insert(text.to_string(), Arc::clone(&arc));
            AttrKey(arc)
        })
    }

    /// Borrows the key as a plain string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Length of the key in bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `true` for an empty key.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether both keys point at the same interned string buffer.
    pub fn shares_allocation(&self, other: &AttrKey) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// Number of references to the interned buffer (interner + rows + cache).
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.0)
    }
}

/// Number of distinct interned keys currently alive in the process
/// (diagnostics for memory tests/probes; interned keys are retained for the
/// process lifetime and are bounded by the set of distinct field names).
pub fn interned_key_count() -> usize {
    match global_interner().lock() {
        Ok(guard) => guard.len(),
        Err(poisoned) => poisoned.into_inner().len(),
    }
}

/// Total string payload bytes of all distinct interned keys (diagnostics; the
/// per-row maps do not duplicate these buffers).
pub fn interned_key_bytes() -> usize {
    match global_interner().lock() {
        Ok(guard) => guard.iter().map(|k| k.len()).sum(),
        Err(poisoned) => poisoned.into_inner().iter().map(|k| k.len()).sum(),
    }
}

impl From<&str> for AttrKey {
    fn from(text: &str) -> Self {
        AttrKey::new(text)
    }
}

impl From<String> for AttrKey {
    fn from(text: String) -> Self {
        AttrKey::new(&text)
    }
}

impl From<&String> for AttrKey {
    fn from(text: &String) -> Self {
        AttrKey::new(text)
    }
}

impl From<&AttrKey> for AttrKey {
    fn from(key: &AttrKey) -> Self {
        key.clone()
    }
}

impl From<Arc<str>> for AttrKey {
    fn from(arc: Arc<str>) -> Self {
        AttrKey::new(&arc)
    }
}

impl From<AttrKey> for Arc<str> {
    fn from(key: AttrKey) -> Self {
        key.0
    }
}

impl From<AttrKey> for String {
    fn from(key: AttrKey) -> Self {
        key.0.to_string()
    }
}

impl Deref for AttrKey {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AttrKey {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for AttrKey {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl PartialEq for AttrKey {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for AttrKey {}

impl PartialOrd for AttrKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AttrKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl std::hash::Hash for AttrKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl PartialEq<str> for AttrKey {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for AttrKey {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for AttrKey {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other.as_str()
    }
}

impl PartialEq<AttrKey> for str {
    fn eq(&self, other: &AttrKey) -> bool {
        self == other.as_str()
    }
}

impl fmt::Debug for AttrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for AttrKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Sorted-vector map with interned keys.
///
/// Drop-in for the `BTreeMap<String, V>` maps used by typed rows: supports
/// `new`, `insert`, `get`/`get_mut` by `&str`, `remove`, `contains_key`,
/// `entry`, `iter`/`iter_mut`, `keys`/`values`/`values_mut`,
/// `into_iter`/`FromIterator`/`Extend`, `len`/`is_empty`/`clear` and the usual
/// `Clone`/`Debug`/`PartialEq` traits. Keys are always kept sorted (same order
/// as `BTreeMap<String, V>`), so iteration and snapshots are deterministic.
#[derive(Clone)]
pub struct RowMap<V = crate::core::value::Value> {
    entries: Vec<(AttrKey, V)>,
}

impl<V> RowMap<V> {
    /// Creates an empty map without allocating.
    pub fn new() -> Self {
        RowMap {
            entries: Vec::new(),
        }
    }

    /// Creates an empty map with room for `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        RowMap {
            entries: Vec::with_capacity(capacity),
        }
    }

    /// Number of stored entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` when the map has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Allocated entry capacity (see [`RowMap::shrink_to_fit`]).
    pub fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    /// Reserves room for at least `additional` more entries.
    pub fn reserve(&mut self, additional: usize) {
        self.entries.reserve(additional);
    }

    /// Releases spare capacity.
    pub fn shrink_to_fit(&mut self) {
        self.entries.shrink_to_fit();
    }

    /// Removes all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    fn find(&self, key: &str) -> Result<usize, usize> {
        self.entries
            .binary_search_by(|(stored, _)| stored.as_str().cmp(key))
    }

    /// Looks up a value by key.
    pub fn get(&self, key: &str) -> Option<&V> {
        self.find(key).ok().map(|idx| &self.entries[idx].1)
    }

    /// Looks up a mutable value by key.
    pub fn get_mut(&mut self, key: &str) -> Option<&mut V> {
        match self.find(key) {
            Ok(idx) => Some(&mut self.entries[idx].1),
            Err(_) => None,
        }
    }

    /// Looks up the stored key and value.
    pub fn get_key_value(&self, key: &str) -> Option<(&AttrKey, &V)> {
        self.find(key)
            .ok()
            .map(|idx| (&self.entries[idx].0, &self.entries[idx].1))
    }

    /// Whether the map contains `key`.
    pub fn contains_key(&self, key: &str) -> bool {
        self.find(key).is_ok()
    }

    /// Inserts/replaces `value` under `key`, returning the previous value.
    ///
    /// Accepts the same `String` keys as the `BTreeMap<String, V>` maps it
    /// replaces (`key.into()` literals and owned `String` expressions); the
    /// key string is interned as an [`AttrKey`] and the input buffer dropped.
    pub fn insert(&mut self, key: String, value: V) -> Option<V> {
        self.insert_key(AttrKey::from(key), value)
    }

    /// Inserts/replaces `value` under an interned key.
    pub fn insert_key(&mut self, key: AttrKey, value: V) -> Option<V> {
        match self.find(key.as_str()) {
            Ok(idx) => Some(std::mem::replace(&mut self.entries[idx].1, value)),
            Err(idx) => {
                self.entries.insert(idx, (key, value));
                None
            }
        }
    }

    /// Inserts/replaces `value` under a borrowed key without allocating a
    /// temporary `String` (used by bulk loaders).
    pub fn insert_str(&mut self, key: &str, value: V) -> Option<V> {
        self.insert_key(AttrKey::new(key), value)
    }

    /// Removes `key`, returning its value.
    pub fn remove(&mut self, key: &str) -> Option<V> {
        match self.find(key) {
            Ok(idx) => Some(self.entries.remove(idx).1),
            Err(_) => None,
        }
    }

    /// Removes `key`, returning its key and value.
    pub fn remove_entry(&mut self, key: &str) -> Option<(AttrKey, V)> {
        match self.find(key) {
            Ok(idx) => Some(self.entries.remove(idx)),
            Err(_) => None,
        }
    }

    /// Iterates `(key, value)` pairs in ascending key order.
    pub fn iter(&self) -> Iter<'_, V> {
        Iter {
            inner: self.entries.iter(),
        }
    }

    /// Iterates mutable `(key, value)` pairs in ascending key order.
    pub fn iter_mut(&mut self) -> IterMut<'_, V> {
        IterMut {
            inner: self.entries.iter_mut(),
        }
    }

    /// Iterates keys in ascending order.
    pub fn keys(&self) -> Keys<'_, V> {
        Keys {
            inner: self.entries.iter(),
        }
    }

    /// Iterates values in ascending key order.
    pub fn values(&self) -> Values<'_, V> {
        Values {
            inner: self.entries.iter(),
        }
    }

    /// Iterates mutable values in ascending key order.
    pub fn values_mut(&mut self) -> ValuesMut<'_, V> {
        ValuesMut {
            inner: self.entries.iter_mut(),
        }
    }

    /// Entry API mirroring `BTreeMap::entry`.
    pub fn entry(&mut self, key: String) -> Entry<'_, V> {
        self.entry_key(AttrKey::from(key))
    }

    /// Entry API for an already interned key.
    pub fn entry_key(&mut self, key: AttrKey) -> Entry<'_, V> {
        match self.find(key.as_str()) {
            Ok(index) => Entry::Occupied(OccupiedEntry { map: self, index }),
            Err(index) => Entry::Vacant(VacantEntry {
                map: self,
                key,
                index,
            }),
        }
    }

    /// Retains only entries matching `predicate` (key, value).
    pub fn retain(&mut self, mut predicate: impl FnMut(&AttrKey, &mut V) -> bool) {
        self.entries.retain_mut(|(k, v)| predicate(k, v));
    }

    /// Consumes the map into its sorted entries.
    pub fn into_entries(self) -> Vec<(AttrKey, V)> {
        self.entries
    }

    /// Clones the entries into a `BTreeMap<String, V>`.
    pub fn to_btree_map(&self) -> std::collections::BTreeMap<String, V>
    where
        V: Clone,
    {
        self.entries
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect()
    }
}

impl<V> From<RowMap<V>> for std::collections::BTreeMap<String, V> {
    fn from(map: RowMap<V>) -> Self {
        map.entries
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect()
    }
}

impl<V> From<std::collections::BTreeMap<String, V>> for RowMap<V> {
    fn from(map: std::collections::BTreeMap<String, V>) -> Self {
        RowMap {
            entries: map
                .into_iter()
                .map(|(key, value)| (AttrKey::from(key), value))
                .collect(),
        }
    }
}

impl<V> Default for RowMap<V> {
    fn default() -> Self {
        RowMap::new()
    }
}

impl<V: PartialEq> PartialEq for RowMap<V> {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(other.entries.iter())
                .all(|((ak, av), (bk, bv))| ak == bk && av == bv)
    }
}

impl<V: Eq> Eq for RowMap<V> {}

impl<V: fmt::Debug> fmt::Debug for RowMap<V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map()
            .entries(self.entries.iter().map(|(k, v)| (k.as_str(), v)))
            .finish()
    }
}

impl<V> Index<&str> for RowMap<V> {
    type Output = V;

    fn index(&self, key: &str) -> &V {
        self.get(key).expect("no entry found for key")
    }
}

impl<V> IndexMut<&str> for RowMap<V> {
    fn index_mut(&mut self, key: &str) -> &mut V {
        self.get_mut(key).expect("no entry found for key")
    }
}

impl<V> Index<&String> for RowMap<V> {
    type Output = V;

    fn index(&self, key: &String) -> &V {
        self.get(key.as_str()).expect("no entry found for key")
    }
}

impl<V> IndexMut<&String> for RowMap<V> {
    fn index_mut(&mut self, key: &String) -> &mut V {
        self.get_mut(key.as_str()).expect("no entry found for key")
    }
}

impl<V, K: Into<AttrKey>> Extend<(K, V)> for RowMap<V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, iter: I) {
        for (key, value) in iter {
            self.insert_key(key.into(), value);
        }
    }
}

impl<V, K: Into<AttrKey>> FromIterator<(K, V)> for RowMap<V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut map = RowMap::with_capacity(iter.size_hint().0);
        for (key, value) in iter {
            map.insert_key(key.into(), value);
        }
        map
    }
}

impl<V, const N: usize> From<[(&str, V); N]> for RowMap<V> {
    fn from(pairs: [(&str, V); N]) -> Self {
        let mut map = RowMap::with_capacity(N);
        for (key, value) in pairs {
            map.insert_key(AttrKey::from(key), value);
        }
        map
    }
}

impl<V> IntoIterator for RowMap<V> {
    type Item = (AttrKey, V);
    type IntoIter = std::vec::IntoIter<(AttrKey, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a, V> IntoIterator for &'a RowMap<V> {
    type Item = (&'a AttrKey, &'a V);
    type IntoIter = Iter<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<'a, V> IntoIterator for &'a mut RowMap<V> {
    type Item = (&'a AttrKey, &'a mut V);
    type IntoIter = IterMut<'a, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter_mut()
    }
}

/// Borrowing iterator over `(&AttrKey, &V)` in sorted key order.
pub struct Iter<'a, V> {
    inner: std::slice::Iter<'a, (AttrKey, V)>,
}

impl<'a, V> Iterator for Iter<'a, V> {
    type Item = (&'a AttrKey, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, v)| (k, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<V> DoubleEndedIterator for Iter<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(k, v)| (k, v))
    }
}

impl<V> ExactSizeIterator for Iter<'_, V> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl<V> Clone for Iter<'_, V> {
    fn clone(&self) -> Self {
        Iter {
            inner: self.inner.clone(),
        }
    }
}

impl<V> std::iter::FusedIterator for Iter<'_, V> {}

/// Borrowing mutable iterator over `(&AttrKey, &mut V)` in sorted key order.
pub struct IterMut<'a, V> {
    inner: std::slice::IterMut<'a, (AttrKey, V)>,
}

impl<'a, V> Iterator for IterMut<'a, V> {
    type Item = (&'a AttrKey, &'a mut V);

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, v)| (&*k, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<V> DoubleEndedIterator for IterMut<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(k, v)| (&*k, v))
    }
}

impl<V> ExactSizeIterator for IterMut<'_, V> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl<V> std::iter::FusedIterator for IterMut<'_, V> {}

/// Borrowing iterator over keys in sorted order.
pub struct Keys<'a, V> {
    inner: std::slice::Iter<'a, (AttrKey, V)>,
}

impl<'a, V> Iterator for Keys<'a, V> {
    type Item = &'a AttrKey;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(k, _)| k)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<V> DoubleEndedIterator for Keys<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(k, _)| k)
    }
}

impl<V> ExactSizeIterator for Keys<'_, V> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl<V> Clone for Keys<'_, V> {
    fn clone(&self) -> Self {
        Keys {
            inner: self.inner.clone(),
        }
    }
}

impl<V> std::iter::FusedIterator for Keys<'_, V> {}

/// Borrowing iterator over values in sorted key order.
pub struct Values<'a, V> {
    inner: std::slice::Iter<'a, (AttrKey, V)>,
}

impl<'a, V> Iterator for Values<'a, V> {
    type Item = &'a V;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, v)| v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<V> DoubleEndedIterator for Values<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(_, v)| v)
    }
}

impl<V> ExactSizeIterator for Values<'_, V> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl<V> Clone for Values<'_, V> {
    fn clone(&self) -> Self {
        Values {
            inner: self.inner.clone(),
        }
    }
}

impl<V> std::iter::FusedIterator for Values<'_, V> {}

/// Borrowing mutable iterator over values in sorted key order.
pub struct ValuesMut<'a, V> {
    inner: std::slice::IterMut<'a, (AttrKey, V)>,
}

impl<'a, V> Iterator for ValuesMut<'a, V> {
    type Item = &'a mut V;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(_, v)| v)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl<V> DoubleEndedIterator for ValuesMut<'_, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(|(_, v)| v)
    }
}

impl<V> ExactSizeIterator for ValuesMut<'_, V> {
    fn len(&self) -> usize {
        self.inner.len()
    }
}

impl<V> std::iter::FusedIterator for ValuesMut<'_, V> {}

/// Occupied/vacant entry handle of [`RowMap::entry`].
pub enum Entry<'a, V> {
    Occupied(OccupiedEntry<'a, V>),
    Vacant(VacantEntry<'a, V>),
}

impl<'a, V> Entry<'a, V> {
    /// Inserts `default` if vacant, returning a mutable reference to the value.
    pub fn or_insert(self, default: V) -> &'a mut V {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(default),
        }
    }

    /// Inserts the result of `default` if vacant.
    pub fn or_insert_with<F: FnOnce() -> V>(self, default: F) -> &'a mut V {
        match self {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(default()),
        }
    }

    /// Inserts `V::default()` if vacant.
    pub fn or_default(self) -> &'a mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }

    /// Applies `f` to the value if the entry is occupied.
    pub fn and_modify<F: FnOnce(&mut V)>(self, f: F) -> Self {
        match self {
            Entry::Occupied(mut entry) => {
                f(entry.get_mut());
                Entry::Occupied(entry)
            }
            Entry::Vacant(entry) => Entry::Vacant(entry),
        }
    }

    /// Key of this entry.
    pub fn key(&self) -> &AttrKey {
        match self {
            Entry::Occupied(entry) => entry.key(),
            Entry::Vacant(entry) => entry.key(),
        }
    }
}

/// Occupied entry of [`RowMap::entry`].
pub struct OccupiedEntry<'a, V> {
    map: &'a mut RowMap<V>,
    index: usize,
}

impl<'a, V> OccupiedEntry<'a, V> {
    /// Key of this entry.
    pub fn key(&self) -> &AttrKey {
        &self.map.entries[self.index].0
    }

    /// Shared reference to the value.
    pub fn get(&self) -> &V {
        &self.map.entries[self.index].1
    }

    /// Mutable reference to the value.
    pub fn get_mut(&mut self) -> &mut V {
        &mut self.map.entries[self.index].1
    }

    /// Replaces the value, returning the old one.
    pub fn insert(&mut self, value: V) -> V {
        std::mem::replace(&mut self.map.entries[self.index].1, value)
    }

    /// Removes and returns the entry.
    pub fn remove_entry(self) -> (AttrKey, V) {
        self.map.entries.remove(self.index)
    }

    /// Removes and returns the value (the key is dropped).
    pub fn remove(self) -> V {
        self.remove_entry().1
    }

    /// Turns the entry into a mutable reference to the value.
    pub fn into_mut(self) -> &'a mut V {
        &mut self.map.entries[self.index].1
    }
}

/// Vacant entry of [`RowMap::entry`].
pub struct VacantEntry<'a, V> {
    map: &'a mut RowMap<V>,
    key: AttrKey,
    index: usize,
}

impl<'a, V> VacantEntry<'a, V> {
    /// Key that would be inserted.
    pub fn key(&self) -> &AttrKey {
        &self.key
    }

    /// Inserts `value` at this key, returning a mutable reference to it.
    pub fn insert(self, value: V) -> &'a mut V {
        let index = self.index.min(self.map.entries.len());
        self.map.entries.insert(index, (self.key, value));
        &mut self.map.entries[index].1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::value::Value;

    #[test]
    fn insert_get_remove_and_sorted_order() {
        let mut map: RowMap<Value> = RowMap::new();
        assert!(map.is_empty());
        assert_eq!(map.insert("Цена".into(), Value::Number(10.0)), None);
        assert_eq!(map.insert("Артикул".into(), Value::String("A".into())), None);
        assert_eq!(map.insert("Цена".into(), Value::Number(20.0)), Some(Value::Number(10.0)));
        assert_eq!(map.len(), 2);
        assert_eq!(map.get("Цена"), Some(&Value::Number(20.0)));
        assert_eq!(map.get("Нет"), None);
        assert!(map.contains_key("Артикул"));
        assert!(!map.contains_key("Артикул2"));

        // Sorted order matches BTreeMap<String, Value>.
        let keys: Vec<String> = map.keys().map(|k| k.to_string()).collect();
        let mut expected = vec!["Артикул".to_string(), "Цена".to_string()];
        expected.sort();
        assert_eq!(keys, expected);

        let mut reference = std::collections::BTreeMap::new();
        reference.insert("Цена".to_string(), Value::Number(20.0));
        reference.insert("Артикул".to_string(), Value::String("A".into()));
        assert_eq!(
            map.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Vec<_>>(),
            reference.iter().map(|(k, v)| (k.clone(), v.clone())).collect::<Vec<_>>()
        );
        assert_eq!(format!("{:?}", map), format!("{:?}", reference));

        *map.get_mut("Цена").unwrap() = Value::Number(30.0);
        assert_eq!(map.get("Цена"), Some(&Value::Number(30.0)));
        assert_eq!(map.remove("Цена"), Some(Value::Number(30.0)));
        assert_eq!(map.remove("Цена"), None);
        assert_eq!(map.len(), 1);
        map.clear();
        assert!(map.is_empty());
    }

    #[test]
    fn entry_api_and_ordering() {
        let mut map: RowMap<Vec<Value>> = RowMap::new();
        map.entry("Товары".into()).or_default().push(Value::Number(1.0));
        map.entry("Товары".into()).or_default().push(Value::Number(2.0));
        map.entry("Услуги".into()).or_insert_with(Vec::new);
        assert_eq!(map.len(), 2);
        assert_eq!(
            map.get("Товары"),
            Some(&vec![Value::Number(1.0), Value::Number(2.0)])
        );
        assert_eq!(map.entry("Товары".into()).and_modify(|v| v.push(Value::Number(3.0))).key().as_str(), "Товары");
        let mut sections: Vec<&str> = map.keys().map(|k| k.as_str()).collect();
        let mut sorted = sections.clone();
        sorted.sort();
        assert_eq!(sections, sorted);
        sections.clear();
        map.entry("Товары".into()).or_default().clear();
        assert!(map.get("Товары").unwrap().is_empty());
    }

    #[test]
    fn equality_clone_isolation_and_from_iter() {
        let map: RowMap<Value> = [
            ("b", Value::Number(2.0)),
            ("a", Value::Number(1.0)),
        ]
        .into_iter()
        .collect();
        let same: RowMap<Value> = [
            ("a", Value::Number(1.0)),
            ("b", Value::Number(2.0)),
        ]
        .into_iter()
        .collect();
        assert_eq!(map, same);
        assert_eq!(map.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec!["a", "b"]);

        let mut clone = map.clone();
        clone.insert("c".into(), Value::Number(3.0));
        assert_eq!(map.len(), 2);
        assert_eq!(clone.len(), 3);
        assert_ne!(map, clone);

        let collected: RowMap<Value> = map
            .clone()
            .into_iter()
            .map(|(k, v)| (k, v))
            .collect();
        assert_eq!(collected, map);
        let refs: RowMap<Value> = (&map).into_iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        assert_eq!(refs, map);
        let mut modified = map.clone();
        for (_, value) in &mut modified {
            *value = Value::Number(9.0);
        }
        assert_eq!(modified.values().cloned().collect::<Vec<_>>(), vec![Value::Number(9.0); 2]);
        assert_eq!(map, same);
    }

    #[test]
    fn keys_are_shared_between_rows() {
        let mut first: RowMap<Value> = RowMap::new();
        let mut second: RowMap<Value> = RowMap::new();
        first.insert("Номенклатура".into(), Value::Number(1.0));
        second.insert("Номенклатура".to_string(), Value::Number(2.0));
        let a = first.keys().next().unwrap();
        let b = second.keys().next().unwrap();
        assert!(a.shares_allocation(b), "equal attribute names must share one buffer");
        assert!(first.keys().next().unwrap().strong_count() >= 2);
        assert_eq!(a.as_str(), "Номенклатура");
    }

    #[test]
    fn snapshot_order_is_deterministic() {
        let build = |pairs: &[(&str, f64)]| -> RowMap<Value> {
            let mut map = RowMap::new();
            for (k, v) in pairs {
                map.insert((*k).into(), Value::Number(*v));
            }
            map
        };
        let first = build(&[("c", 3.0), ("a", 1.0), ("b", 2.0)]);
        let second = build(&[("b", 2.0), ("c", 3.0), ("a", 1.0)]);
        let render = |map: &RowMap<Value>| -> Vec<(String, String)> {
            map.iter()
                .map(|(k, v)| (k.to_string(), v.to_1c_string()))
                .collect()
        };
        assert_eq!(render(&first), render(&second));
        assert_eq!(
            render(&first),
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string()),
                ("c".to_string(), "3".to_string()),
            ]
        );
    }
}
