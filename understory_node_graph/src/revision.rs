// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Revision counter utilities.

use alloc::collections::VecDeque;

pub(crate) const DEFAULT_CHANGE_LOG_CAPACITY: usize = 256;

/// Monotonic revision counter used by node-graph state objects.
///
/// Revisions let [`GraphComputed`](crate::GraphComputed) cheaply notice that a
/// document, projection, or session changed since the last rebuild. They are
/// not global timestamps and should only be compared within the object that
/// produced them.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(u64);

impl Revision {
    /// Creates a zero revision.
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    /// Returns the raw revision value.
    ///
    /// This is mainly useful for diagnostics or host caches that store their own
    /// last-seen revision.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Bumps the revision and returns the new value.
    ///
    /// Revisions wrap on overflow. They are intended for change detection across
    /// ordinary UI lifetimes, not for persistent version histories.
    pub fn bump(&mut self) -> Self {
        self.0 = self.0.wrapping_add(1);
        *self
    }
}

/// Result of querying a bounded revisioned change log since a caller's last-seen revision.
pub(crate) enum ChangeDelta<'a, T> {
    /// No changes have been recorded since the caller's last-seen revision.
    Unchanged,
    /// Exact incremental changes recorded since the caller's last-seen revision.
    Changes(alloc::collections::vec_deque::Iter<'a, (Revision, T)>),
    /// Too many changes occurred since the caller's last-seen revision; caller must rebuild fully.
    Overflow,
}

/// Bounded revision-indexed change log allowing multiple independent readers to
/// consume exact incremental deltas via immutable borrows.
#[derive(Clone, Debug)]
pub(crate) struct ChangeLog<T> {
    base_revision: Revision,
    current_revision: Revision,
    entries: VecDeque<(Revision, T)>,
    capacity: usize,
}

impl<T> Default for ChangeLog<T> {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_CHANGE_LOG_CAPACITY)
    }
}

impl<T> ChangeLog<T> {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            base_revision: Revision::new(),
            current_revision: Revision::new(),
            entries: VecDeque::new(),
            capacity,
        }
    }

    pub(crate) fn revision(&self) -> Revision {
        self.current_revision
    }

    pub(crate) fn record(&mut self, change: T) -> Revision {
        let rev = self.current_revision.bump();
        if self.capacity == 0 {
            self.entries.clear();
            self.base_revision = rev;
            return rev;
        }
        self.entries.push_back((rev, change));
        while self.entries.len() > self.capacity {
            if let Some((evicted_rev, _)) = self.entries.pop_front() {
                self.base_revision = evicted_rev;
            }
        }
        rev
    }

    pub(crate) fn changes_since(&self, since: Revision) -> ChangeDelta<'_, T> {
        if since == self.current_revision {
            return ChangeDelta::Unchanged;
        }
        if since == self.base_revision {
            return ChangeDelta::Changes(self.entries.range(..));
        }
        if let Some(index) = self.entries.iter().position(|(rev, _)| *rev == since) {
            return ChangeDelta::Changes(self.entries.range(index + 1..));
        }
        ChangeDelta::Overflow
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::vec::Vec;

    use super::{ChangeDelta, ChangeLog, Revision};

    #[test]
    fn change_log_tracks_independent_readers_and_overflows_cleanly() {
        let mut log = ChangeLog::with_capacity(2);
        let r0 = log.revision();
        assert!(matches!(log.changes_since(r0), ChangeDelta::Unchanged));

        let r1 = log.record(10_u32);
        let r2 = log.record(20_u32);
        assert_eq!(r1.get(), 1);
        assert_eq!(r2.get(), 2);

        let reader_a: Vec<u32> = match log.changes_since(r0) {
            ChangeDelta::Changes(iter) => iter.map(|(_, v)| *v).collect(),
            _ => panic!("expected changes from r0"),
        };
        assert_eq!(reader_a, vec![10, 20]);

        let reader_b: Vec<u32> = match log.changes_since(r1) {
            ChangeDelta::Changes(iter) => iter.map(|(_, v)| *v).collect(),
            _ => panic!("expected changes from r1"),
        };
        assert_eq!(reader_b, vec![20]);

        let r3 = log.record(30_u32);
        assert_eq!(r3.get(), 3);
        assert!(matches!(log.changes_since(r0), ChangeDelta::Overflow));

        let from_r1: Vec<u32> = match log.changes_since(r1) {
            ChangeDelta::Changes(iter) => iter.map(|(_, v)| *v).collect(),
            _ => panic!("expected changes from r1 after evicting r1"),
        };
        assert_eq!(from_r1, vec![20, 30]);

        let from_r2: Vec<u32> = match log.changes_since(r2) {
            ChangeDelta::Changes(iter) => iter.map(|(_, v)| *v).collect(),
            _ => panic!("expected changes from r2"),
        };
        assert_eq!(from_r2, vec![30]);
        assert!(matches!(log.changes_since(r3), ChangeDelta::Unchanged));
        assert!(matches!(
            log.changes_since(Revision(99)),
            ChangeDelta::Overflow
        ));
    }
}
