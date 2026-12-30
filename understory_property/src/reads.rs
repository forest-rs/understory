// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Direct dependencies discovered while evaluating a host's property reads.

use core::hash::Hash;

use hashbrown::{HashMap, HashSet};

use crate::PropertyId;

/// Records which inputs a reader used in a particular phase.
///
/// A host supplies stable object keys `K` and a phase `P` such as measurement
/// or painting. Inputs `I` default to [`PropertyId`]. A host can use an enum
/// for inputs that include both properties and structural observations.
///
/// Call [`Self::clear_phase`] before recomputing a result, then [`Self::record`]
/// as the host resolves inputs. If several cached results share a phase, keep
/// their combined reads until the host discards those results. On a change,
/// [`Self::readers`] yields direct readers only. The host decides which work
/// to schedule and in what order. Self-reads and reciprocal reads are valid.
///
/// # Example
///
/// ```
/// use understory_property::{PropertyId, ReadDependencies};
///
/// let mut reads = ReadDependencies::<u32, &str>::default();
/// let level = PropertyId::new(7);
/// reads.record(2, "paint", 1, level);
/// assert_eq!(reads.readers(1, level).next(), Some((2, "paint")));
/// assert_eq!(reads.inputs(2, "paint").next(), Some((1, level)));
/// reads.clear_phase(2, "paint");
/// assert_eq!(reads.readers(1, level).next(), None);
/// ```
#[derive(Debug)]
pub struct ReadDependencies<K, P, I = PropertyId> {
    // Keep both directions sparse. Retiring a reader must not scan the
    // other readers of a shared input. Keys need no dense numeric encoding.
    by_source: HashMap<K, HashSet<(I, K, P)>>,
    by_reader: HashMap<K, HashSet<(P, K, I)>>,
}

impl<K, P, I> Default for ReadDependencies<K, P, I> {
    fn default() -> Self {
        Self {
            by_source: HashMap::new(),
            by_reader: HashMap::new(),
        }
    }
}

impl<K: Copy + Eq + Hash, P: Copy + Eq + Hash, I: Copy + Eq + Hash> ReadDependencies<K, P, I> {
    /// Records a direct read. Repeated reads of the same input are coalesced.
    pub fn record(&mut self, reader: K, phase: P, source: K, input: I) {
        if self
            .by_reader
            .entry(reader)
            .or_default()
            .insert((phase, source, input))
        {
            self.by_source
                .entry(source)
                .or_default()
                .insert((input, reader, phase));
        }
    }

    /// Returns distinct (reader, phase) pairs for a source input in unspecified order.
    pub fn readers(&self, source: K, input: I) -> impl Iterator<Item = (K, P)> + '_ {
        self.by_source
            .get(&source)
            .into_iter()
            .flatten()
            .filter_map(move |&(i, reader, phase)| (i == input).then_some((reader, phase)))
    }

    /// Returns distinct (source, input) pairs read in this phase in unspecified order.
    pub fn inputs(&self, reader: K, phase: P) -> impl Iterator<Item = (K, I)> + '_ {
        self.by_reader
            .get(&reader)
            .into_iter()
            .flatten()
            .filter_map(move |&(p, source, input)| (p == phase).then_some((source, input)))
    }

    /// Forgets one phase's previous reads. Reuses storage on subsequent evaluations.
    pub fn clear_phase(&mut self, reader: K, phase: P) {
        if let Some(inputs) = self.by_reader.get_mut(&reader) {
            inputs.retain(|&(p, source, input)| {
                if phase != p {
                    return true;
                }
                if let Some(readers) = self.by_source.get_mut(&source) {
                    readers.remove(&(input, reader, p));
                }
                false
            });
        }
    }

    /// Forgets all inputs of a replaced reader. Other objects can still
    /// observe the same source key.
    pub fn clear_reader(&mut self, reader: K) {
        if let Some(inputs) = self.by_reader.remove(&reader) {
            for (phase, source, input) in inputs {
                if let Some(readers) = self.by_source.get_mut(&source) {
                    readers.remove(&(input, reader, phase));
                }
            }
        }
    }

    /// Disconnects an object in both roles and yields the former
    /// (input, reader, phase) triples in unspecified order. Self-reads
    /// are omitted because the reader is leaving too.
    /// Dropping the iterator early leaves no dangling reads.
    pub fn remove(&mut self, key: K) -> impl Iterator<Item = (I, K, P)> + use<K, P, I> {
        self.clear_reader(key);
        let readers = self.by_source.remove(&key).unwrap_or_default();
        for &(input, reader, phase) in &readers {
            if let Some(inputs) = self.by_reader.get_mut(&reader) {
                inputs.remove(&(phase, key, input));
            }
        }
        readers.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conditional_reads_are_replaced_per_phase() {
        let mut reads = ReadDependencies::default();
        let value = PropertyId::new(3);
        let label = PropertyId::new(4);
        reads.record(1, "measure", 2, value);
        reads.record(1, "paint", 2, value);
        reads.record(1, "paint", 2, value);
        reads.record(3, "paint", 2, label);
        assert_eq!(reads.readers(2, value).count(), 2);
        reads.clear_phase(1, "paint");
        reads.record(1, "paint", 3, label);
        assert!(reads.readers(2, value).eq([(1, "measure")]));
        assert!(reads.inputs(1, "paint").eq([(3, label)]));
        assert!(reads.readers(2, label).eq([(3, "paint")]));
    }

    #[test]
    fn replacement_preserves_external_readers() {
        let mut reads = ReadDependencies::default();
        reads.record(1, "size", 1, "width");
        reads.record(1, "size", 2, "children");
        reads.record(2, "paint", 1, "width");
        reads.clear_reader(1);
        assert!(reads.readers(1, "width").eq([(2, "paint")]));
        assert_eq!(reads.readers(2, "children").count(), 0);
        assert_eq!(reads.inputs(1, "size").count(), 0);
    }

    #[test]
    fn removing_a_source_also_unlinks_self_and_reciprocal_reads() {
        let mut reads = ReadDependencies::default();
        reads.record(1, 0, 1, 0);
        reads.record(1, 0, 2, 0);
        reads.record(2, 0, 1, 1);
        reads.record(2, 0, 1, 2);
        reads.record(2, 0, 3, 4);
        let removed = reads.remove(1);
        assert!(reads.inputs(2, 0).eq([(3, 4)]));
        assert_eq!(reads.readers(2, 0).count(), 0);
        assert_eq!(
            removed.collect::<HashSet<_>>(),
            HashSet::from([(1, 2, 0), (2, 2, 0)])
        );
        assert_eq!(reads.remove(1).count(), 0);
        drop(reads.remove(3));
        assert_eq!(reads.inputs(2, 0).count(), 0);
    }
}
