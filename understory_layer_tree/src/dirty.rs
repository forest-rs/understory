// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Queue directly edited slots. Only inherited channels expand at evaluation.

use alloc::vec::Vec;
use core::ops::Range;

#[derive(Clone, Copy)]
pub(crate) enum Channel {
    Transform,
    Opacity,
    Clip,
    Content,
    Bounds,
}

#[derive(Default, Debug)]
pub(crate) struct Pending {
    queues: [Vec<u32>; 5],
    marked: Vec<u8>,
}

impl Pending {
    pub(crate) fn add_slot(&mut self) {
        self.marked.push(0);
    }

    pub(crate) fn mark(&mut self, slot: u32, channel: Channel) {
        let bit = 1 << channel as usize;
        let mask = &mut self.marked[slot as usize];
        if *mask & bit == 0 {
            *mask |= bit;
            self.queues[channel as usize].push(slot);
        }
    }

    pub(crate) fn discard(&mut self, slot: u32) {
        // Leave the queued entry in place. A replacement in this slot may
        // enqueue it again, but only the first still-marked entry drains.
        self.marked[slot as usize] = 0;
    }

    pub(crate) fn drain(
        &mut self,
        channel: Channel,
        spans: &[Range<usize>],
        order: &[u32],
        out: &mut Vec<u32>,
    ) {
        let bit = 1 << channel as usize;
        let queue = &mut self.queues[channel as usize];
        let inherited = matches!(channel, Channel::Transform | Channel::Opacity);
        if inherited {
            queue.sort_unstable_by_key(|&slot| spans[slot as usize].start);
        } else {
            queue.sort_unstable();
        }
        let mut end = 0;
        for slot in queue.drain(..) {
            let mask = &mut self.marked[slot as usize];
            if *mask & bit == 0 {
                continue;
            }
            *mask &= !bit;
            if inherited {
                // Preorder subtrees are nested or disjoint. A dirty ancestor
                // already scheduled every descendant before its next sibling.
                let span = &spans[slot as usize];
                if span.start >= end {
                    out.extend_from_slice(&order[span.clone()]);
                    end = span.end;
                }
            } else {
                out.push(slot);
            }
        }
    }
}
