// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

/// Pair each benchmark input with its index payload, checking the size once per batch.
pub(super) fn with_ids<T: Copy>(items: &[T]) -> impl ExactSizeIterator<Item = (T, u32)> {
    let count = u32::try_from(items.len()).expect("benchmark input exceeds the u32 ID range");
    items.iter().copied().zip(0..count)
}
