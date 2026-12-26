// Copyright 2026 the Subduction Authors and the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Frame evaluation and change tracking.
//!
//! The forest itself encodes the dependencies for inherited properties.
//! Evaluate directly edited subtrees once, in current parent-first order.

use alloc::vec::Vec;

use super::id::INVALID;
use super::store::LayerStore;
use crate::dirty::Channel;

/// The set of changes produced by a single [`LayerStore::evaluate`] call.
///
/// Each field contains the raw slot indices of layers that changed in the
/// corresponding category. Consume before mutating the store again.
///
/// Apply removals first, then create additions from their current state.
/// The same index in both lists replaces a previously presented layer.
/// Lifetimes entirely between evaluations are omitted. Reconcile ordering
/// from the current traversal when topology changed. Property lists describe
/// work on live slots, including recomputations that yield an unchanged value.
#[derive(Clone, Debug, Default)]
pub struct FrameChanges {
    /// Layers whose world transform was recomputed.
    pub transforms: Vec<u32>,
    /// Layers whose effective opacity was recomputed.
    pub opacities: Vec<u32>,
    /// Layers whose clip shape changed.
    pub clips: Vec<u32>,
    /// Layers whose surface content changed.
    pub content: Vec<u32>,
    /// Layers whose bounds changed.
    pub bounds: Vec<u32>,
    /// Layers that transitioned from visible to effectively hidden.
    pub hidden: Vec<u32>,
    /// Layers that transitioned from effectively hidden to visible.
    pub unhidden: Vec<u32>,
    /// Newly live slots, in creation order.
    pub added: Vec<u32>,
    /// Previously presented slots to retire, in destruction order.
    pub removed: Vec<u32>,
    /// Whether the traversal was refreshed in whole or in part.
    pub topology_changed: bool,
}

impl FrameChanges {
    /// Returns whether this change set contains no layer or topology changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.transforms.is_empty()
            && self.opacities.is_empty()
            && self.clips.is_empty()
            && self.content.is_empty()
            && self.bounds.is_empty()
            && self.hidden.is_empty()
            && self.unhidden.is_empty()
            && self.added.is_empty()
            && self.removed.is_empty()
            && !self.topology_changed
    }

    /// Clears all change lists.
    pub fn clear(&mut self) {
        self.transforms.clear();
        self.opacities.clear();
        self.clips.clear();
        self.content.clear();
        self.bounds.clear();
        self.hidden.clear();
        self.unhidden.clear();
        self.added.clear();
        self.removed.clear();
        self.topology_changed = false;
    }
}

impl LayerStore {
    /// Evaluates the layer tree, recomputing dirty properties and returning
    /// the set of changes.
    ///
    /// This rebuilds the traversal order if topology changed, then drains each
    /// dirty channel and recomputes world transforms and effective opacities
    /// in parent-before-child order.
    pub fn evaluate(&mut self) -> FrameChanges {
        let mut changes = FrameChanges::default();
        self.evaluate_into(&mut changes);
        changes
    }

    /// Like [`evaluate`](Self::evaluate), reusing the caller's change lists.
    ///
    /// Property lists retain capacity across idle frames. The added and removed
    /// lists exchange buffers with the store's pending lifecycle changes.
    pub fn evaluate_into(&mut self, changes: &mut FrameChanges) {
        changes.clear();

        // Rebuild traversal order if needed.
        if self.traversal_dirty {
            self.rebuild_traversal_order();
            changes.topology_changed = true;
            self.traversal_dirty = false;
        } else if !self.reordered.is_empty() {
            // Sibling moves preserve the enclosing subtree's extent. Multiple
            // moves under one overlay host cost one walk of that host alone.
            changes.topology_changed = true;
            self.reordered
                .sort_unstable_by_key(|&slot| self.spans[slot as usize].start);
            let mut end = 0;
            for i in 0..self.reordered.len() {
                let root = self.reordered[i];
                let span = self.spans[root as usize].clone();
                if span.start >= end {
                    self.write_subtree(root, span.start);
                    end = span.end;
                }
            }
        }
        self.reordered.clear();

        self.dirty.drain(
            Channel::Transform,
            &self.spans,
            &self.traversal_order,
            &mut changes.transforms,
        );
        for &idx in &changes.transforms {
            let parent_idx = self.parent[idx as usize];
            let parent_world = if parent_idx != INVALID {
                self.world_transform[parent_idx as usize]
            } else {
                crate::transform::Transform3d::IDENTITY
            };
            self.world_transform[idx as usize] = parent_world * self.local_transform[idx as usize];

            // Compute effective hidden: parent_effective_hidden || self.flags.hidden
            let parent_hidden = if parent_idx != INVALID {
                self.effective_hidden[parent_idx as usize]
            } else {
                false
            };
            let new_hidden = parent_hidden || self.flags[idx as usize].hidden;
            let old_hidden = self.effective_hidden[idx as usize];
            if new_hidden != old_hidden {
                if new_hidden {
                    changes.hidden.push(idx);
                } else {
                    changes.unhidden.push(idx);
                }
                self.effective_hidden[idx as usize] = new_hidden;
            }
        }

        self.dirty.drain(
            Channel::Opacity,
            &self.spans,
            &self.traversal_order,
            &mut changes.opacities,
        );
        for &idx in &changes.opacities {
            let parent_opacity = if self.parent[idx as usize] != INVALID {
                self.effective_opacity[self.parent[idx as usize] as usize]
            } else {
                1.0
            };
            self.effective_opacity[idx as usize] =
                parent_opacity * self.local_opacity[idx as usize];
        }

        self.dirty.drain(
            Channel::Clip,
            &self.spans,
            &self.traversal_order,
            &mut changes.clips,
        );
        self.dirty.drain(
            Channel::Bounds,
            &self.spans,
            &self.traversal_order,
            &mut changes.bounds,
        );
        self.dirty.drain(
            Channel::Content,
            &self.spans,
            &self.traversal_order,
            &mut changes.content,
        );
        self.pending_added.retain(|&slot| slot != INVALID);
        for &slot in &self.pending_added {
            self.addition[slot as usize] = INVALID;
        }
        core::mem::swap(&mut self.pending_added, &mut changes.added);
        core::mem::swap(&mut self.pending_removed, &mut changes.removed);
    }

    /// Returns the current traversal order (depth-first pre-order).
    ///
    /// Siblings appear in back-to-front order. Hit testing walks this order in
    /// reverse so front-most layers are reported first.
    ///
    /// Evaluate after every structural edit before reading this slice.
    #[must_use]
    pub fn traversal_order(&self) -> &[u32] {
        &self.traversal_order
    }

    /// Rebuilds the depth-first pre-order traversal of all live layers.
    fn rebuild_traversal_order(&mut self) {
        self.traversal_order.clear();
        // Start from roots.
        for idx in 0..self.slot_count {
            if self.parent[idx as usize] == INVALID && self.live[idx as usize] {
                self.write_subtree(idx, self.traversal_order.len());
            }
        }
    }

    // Follow links on entry and exit so deeply nested groups use constant stack space.
    fn write_subtree(&mut self, root: u32, mut position: usize) {
        let mut idx = root;
        loop {
            self.spans[idx as usize].start = position;
            if position == self.traversal_order.len() {
                self.traversal_order.push(idx);
            } else {
                self.traversal_order[position] = idx;
            }
            position += 1;
            let child = self.first_child[idx as usize];
            if child != INVALID {
                idx = child;
                continue;
            }
            loop {
                self.spans[idx as usize].end = position;
                if idx == root {
                    return;
                }
                let next = self.next_sibling[idx as usize];
                if next != INVALID {
                    idx = next;
                    break;
                }
                idx = self.parent[idx as usize];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::transform::Transform3d;

    use super::*;

    #[test]
    fn evaluate_computes_world_transforms() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();

        let parent_xf = Transform3d::from_translation(10.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 5.0, 0.0);

        store.set_transform(parent, parent_xf);
        store.set_transform(child, child_xf);
        store.add_child(parent, child);

        let _changes = store.evaluate();

        assert_eq!(store.world_transform(parent), parent_xf);
        let expected = parent_xf * child_xf;
        assert_eq!(store.world_transform(child), expected);
    }

    #[test]
    fn evaluate_computes_effective_opacity() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();

        store.set_opacity(parent, 0.5);
        store.set_opacity(child, 0.8);
        store.add_child(parent, child);

        let _changes = store.evaluate();

        let eps = 1e-6;
        assert!((store.effective_opacity(parent) - 0.5).abs() < eps);
        assert!((store.effective_opacity(child) - 0.4).abs() < eps);
    }

    #[test]
    fn no_change_evaluate_returns_empty() {
        let mut store = LayerStore::new();
        let _root = store.create_layer();

        // First evaluate processes initial creation.
        let _ = store.evaluate();

        // Second evaluate should have no changes.
        let changes = store.evaluate();
        assert!(changes.transforms.is_empty());
        assert!(changes.opacities.is_empty());
        assert!(changes.clips.is_empty());
        assert!(changes.content.is_empty());
        assert!(changes.bounds.is_empty());
        assert!(changes.added.is_empty());
        assert!(changes.removed.is_empty());
        assert!(!changes.topology_changed);
    }

    #[test]
    fn traversal_order_is_depth_first() {
        let mut store = LayerStore::new();
        let a = store.create_layer();
        let b = store.create_layer();
        let c = store.create_layer();
        let d = store.create_layer();

        // Tree: a -> [b -> [d], c]
        store.add_child(a, b);
        store.add_child(a, c);
        store.add_child(b, d);

        let _ = store.evaluate();

        let order = store.traversal_order();
        assert_eq!(order, &[a.idx, b.idx, d.idx, c.idx]);
    }

    #[test]
    fn evaluate_tracks_clip_and_content_changes() {
        use crate::layer::{ClipShape, SurfaceId};

        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_clip(
            id,
            Some(ClipShape::Rect(kurbo::Rect::new(0.0, 0.0, 50.0, 50.0))),
        );
        store.set_content(id, Some(SurfaceId::from_raw_parts(1, 0)));
        let changes = store.evaluate();
        assert!(changes.clips.contains(&id.idx));
        assert!(changes.content.contains(&id.idx));
    }

    #[test]
    fn evaluate_multiple_roots() {
        let mut store = LayerStore::new();
        let root_a = store.create_layer();
        let child_a = store.create_layer();
        let root_b = store.create_layer();

        store.add_child(root_a, child_a);

        let parent_xf = Transform3d::from_translation(1.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 2.0, 0.0);
        let root_b_xf = Transform3d::from_translation(3.0, 0.0, 0.0);

        store.set_transform(root_a, parent_xf);
        store.set_transform(child_a, child_xf);
        store.set_transform(root_b, root_b_xf);

        let _ = store.evaluate();

        assert_eq!(store.world_transform(root_a), parent_xf);
        assert_eq!(store.world_transform(child_a), parent_xf * child_xf);
        assert_eq!(store.world_transform(root_b), root_b_xf);
    }

    #[test]
    fn evaluate_propagates_opacity_to_descendants() {
        let mut store = LayerStore::new();
        let grandparent = store.create_layer();
        let parent = store.create_layer();
        let child = store.create_layer();

        store.add_child(grandparent, parent);
        store.add_child(parent, child);

        store.set_opacity(grandparent, 0.5);
        store.set_opacity(parent, 0.8);
        store.set_opacity(child, 0.5);

        let _ = store.evaluate();

        let eps = 1e-6;
        assert!((store.effective_opacity(grandparent) - 0.5).abs() < eps);
        assert!((store.effective_opacity(parent) - 0.4).abs() < eps);
        assert!((store.effective_opacity(child) - 0.2).abs() < eps);
    }

    #[test]
    fn attaching_clean_child_recomputes_inherited_state() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();

        let parent_xf = Transform3d::from_translation(10.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 5.0, 0.0);
        store.set_transform(parent, parent_xf);
        store.set_transform(child, child_xf);
        store.set_opacity(parent, 0.5);
        store.set_opacity(child, 0.8);
        let _ = store.evaluate();

        store.add_child(parent, child);
        let changes = store.evaluate();

        assert_eq!(store.world_transform(child), parent_xf * child_xf);
        assert!((store.effective_opacity(child) - 0.4).abs() < 1e-6);
        assert!(
            changes.transforms.contains(&child.idx),
            "attaching a child should dirty inherited transform state"
        );
        assert!(
            changes.opacities.contains(&child.idx),
            "attaching a child should dirty inherited opacity state"
        );
    }

    #[test]
    fn reparenting_clean_child_recomputes_inherited_state() {
        let mut store = LayerStore::new();
        let old_parent = store.create_layer();
        let new_parent = store.create_layer();
        let child = store.create_layer();

        let old_parent_xf = Transform3d::from_translation(10.0, 0.0, 0.0);
        let new_parent_xf = Transform3d::from_translation(30.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 5.0, 0.0);
        store.set_transform(old_parent, old_parent_xf);
        store.set_transform(new_parent, new_parent_xf);
        store.set_transform(child, child_xf);
        store.set_opacity(old_parent, 0.5);
        store.set_opacity(new_parent, 0.25);
        store.set_opacity(child, 0.8);
        store.add_child(old_parent, child);
        let _ = store.evaluate();

        store.reparent(child, new_parent);
        let changes = store.evaluate();

        assert_eq!(store.world_transform(child), new_parent_xf * child_xf);
        assert!((store.effective_opacity(child) - 0.2).abs() < 1e-6);
        assert!(
            changes.transforms.contains(&child.idx),
            "reparenting should dirty inherited transform state"
        );
        assert!(
            changes.opacities.contains(&child.idx),
            "reparenting should dirty inherited opacity state"
        );
    }

    #[test]
    fn removing_clean_child_recomputes_inherited_state_as_root() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();

        let parent_xf = Transform3d::from_translation(10.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 5.0, 0.0);
        store.set_transform(parent, parent_xf);
        store.set_transform(child, child_xf);
        store.set_opacity(parent, 0.5);
        store.set_opacity(child, 0.8);
        store.add_child(parent, child);
        let _ = store.evaluate();

        store.remove_from_parent(child);
        let changes = store.evaluate();

        assert_eq!(store.world_transform(child), child_xf);
        assert!((store.effective_opacity(child) - 0.8).abs() < 1e-6);
        assert!(
            changes.transforms.contains(&child.idx),
            "removing a child should dirty inherited transform state"
        );
        assert!(
            changes.opacities.contains(&child.idx),
            "removing a child should dirty inherited opacity state"
        );
    }

    #[test]
    fn evaluate_added_and_removed_lifecycle() {
        let mut store = LayerStore::new();
        let id = store.create_layer();

        // First evaluate: layer should appear in `added`.
        let changes = store.evaluate();
        assert!(changes.added.contains(&id.idx));
        assert!(changes.removed.is_empty());

        // Second evaluate: no lifecycle events.
        let changes = store.evaluate();
        assert!(changes.added.is_empty());
        assert!(changes.removed.is_empty());

        // Destroy: should appear in `removed` on next evaluate.
        store.destroy_layer(id);
        let changes = store.evaluate();
        assert!(changes.removed.contains(&id.idx));
        assert!(changes.added.is_empty());
    }

    #[test]
    fn hidden_layer_is_effectively_hidden() {
        use crate::layer::LayerFlags;

        let mut store = LayerStore::new();
        let root = store.create_layer();
        let _ = store.evaluate();

        store.set_flags(root, LayerFlags { hidden: true });
        let changes = store.evaluate();

        assert!(store.effective_hidden(root));
        assert!(changes.hidden.contains(&root.idx));
        assert!(changes.unhidden.is_empty());
    }

    #[test]
    fn hidden_propagates_to_children() {
        use crate::layer::LayerFlags;

        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();
        store.add_child(parent, child);
        let _ = store.evaluate();

        store.set_flags(parent, LayerFlags { hidden: true });
        let changes = store.evaluate();

        assert!(store.effective_hidden(parent));
        assert!(store.effective_hidden(child));
        assert!(changes.hidden.contains(&parent.idx));
        assert!(changes.hidden.contains(&child.idx));
    }

    #[test]
    fn unhide_restores_visibility() {
        use crate::layer::LayerFlags;

        let mut store = LayerStore::new();
        let root = store.create_layer();
        let _ = store.evaluate();

        // Hide
        store.set_flags(root, LayerFlags { hidden: true });
        let _ = store.evaluate();
        assert!(store.effective_hidden(root));

        // Unhide
        store.set_flags(root, LayerFlags { hidden: false });
        let changes = store.evaluate();

        assert!(!store.effective_hidden(root));
        assert!(changes.unhidden.contains(&root.idx));
        assert!(changes.hidden.is_empty());
    }

    #[test]
    fn hidden_layer_still_computes_transform() {
        use crate::layer::LayerFlags;

        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();
        store.add_child(parent, child);

        let parent_xf = Transform3d::from_translation(10.0, 0.0, 0.0);
        let child_xf = Transform3d::from_translation(0.0, 5.0, 0.0);
        store.set_transform(parent, parent_xf);
        store.set_transform(child, child_xf);
        store.set_flags(parent, LayerFlags { hidden: true });

        let _ = store.evaluate();

        // World transforms are still computed even though hidden.
        assert_eq!(store.world_transform(parent), parent_xf);
        assert_eq!(store.world_transform(child), parent_xf * child_xf);
        assert!(store.effective_hidden(parent));
        assert!(store.effective_hidden(child));
    }

    #[test]
    fn mutation_while_hidden() {
        use crate::layer::LayerFlags;

        let mut store = LayerStore::new();
        let root = store.create_layer();
        store.set_flags(root, LayerFlags { hidden: true });
        let _ = store.evaluate();

        // Mutate transform while hidden.
        let xf = Transform3d::from_translation(42.0, 0.0, 0.0);
        store.set_transform(root, xf);
        let _ = store.evaluate();
        assert_eq!(store.world_transform(root), xf);

        // Unhide — transform should reflect the mutation.
        store.set_flags(root, LayerFlags { hidden: false });
        let changes = store.evaluate();

        assert!(!store.effective_hidden(root));
        assert!(changes.unhidden.contains(&root.idx));
        assert_eq!(store.world_transform(root), xf);
    }

    #[test]
    fn evaluate_into_reuses_buffer() {
        let mut store = LayerStore::new();
        let a = store.create_layer();
        let b = store.create_layer();

        let mut changes = FrameChanges::default();

        // First evaluate: both layers added.
        store.evaluate_into(&mut changes);
        assert_eq!(changes.added.len(), 2);

        // Mutate one layer.
        store.set_opacity(a, 0.5);
        store.evaluate_into(&mut changes);

        // Buffer should be cleared and refilled (not accumulating).
        assert!(changes.added.is_empty(), "added should be cleared");
        assert!(
            changes.opacities.contains(&a.idx),
            "opacity change should be present"
        );
        assert!(
            !changes.opacities.contains(&b.idx),
            "unchanged layer should not appear"
        );
    }

    #[test]
    fn evaluate_into_retains_reserved_channel_storage_across_idle_frames() {
        fn assert_channels(changes: &FrameChanges, expected: &[u32]) {
            for channel in [
                &changes.transforms,
                &changes.opacities,
                &changes.clips,
                &changes.content,
                &changes.bounds,
            ] {
                assert_eq!(channel, expected);
                assert!(channel.capacity() >= 16);
            }
        }

        let mut store = LayerStore::new();
        let layer = store.create_layer();
        let mut changes = FrameChanges::default();
        changes.transforms.reserve(16);
        changes.opacities.reserve(16);
        changes.clips.reserve(16);
        changes.content.reserve(16);
        changes.bounds.reserve(16);

        store.set_transform(layer, Transform3d::from_translation(3.0, 1.0, 0.0));
        store.set_opacity(layer, 0.5);
        store.set_clip(
            layer,
            Some(crate::layer::ClipShape::Rect(kurbo::Rect::ZERO)),
        );
        store.set_content(layer, Some(crate::layer::SurfaceIds::new().create()));
        store.set_bounds(layer, kurbo::Size::new(2.0, 3.0));
        store.evaluate_into(&mut changes);
        assert_channels(&changes, &[layer.index()]);

        store.evaluate_into(&mut changes);
        assert!(changes.is_empty());
        assert_channels(&changes, &[]);
    }

    #[test]
    fn frame_changes_is_empty_checks_all_channels() {
        let mut changes = FrameChanges::default();
        assert!(changes.is_empty());

        changes.transforms.push(1);
        assert!(!changes.is_empty());

        changes.clear();
        assert!(changes.is_empty());

        changes.topology_changed = true;
        assert!(!changes.is_empty());
    }
}

#[cfg(test)]
mod regression {
    use super::*;
    use crate::layer::HitPolicy;
    use kurbo::{Point, Size};

    #[test]
    fn lifecycle_can_be_replayed_with_slot_reuse() {
        let mut store = LayerStore::new();
        let old = store.create_layer();
        let mut presented = store.evaluate().added;
        for replace in [true, true, false] {
            let previous = store.roots()[0];
            store.destroy_layer(previous);
            for _ in 0..3 {
                let temporary = store.create_layer();
                store.set_opacity(temporary, 0.25);
                store.destroy_layer(temporary);
            }
            if replace {
                let new = store.create_layer();
                assert_eq!(old.index(), new.index());
                store.set_opacity(new, 0.5);
            }
            let changes = store.evaluate();
            assert_eq!(changes.removed, [old.index()]);
            assert_eq!(changes.opacities, changes.added);
            for slot in changes.removed {
                presented.remove(presented.iter().position(|&v| v == slot).unwrap());
            }
            presented.extend(changes.added);
            assert_eq!(presented, store.traversal_order());
        }
        let transient = store.create_layer();
        store.destroy_layer(transient);
        let changes = store.evaluate();
        assert!(changes.added.is_empty() && changes.removed.is_empty());
    }

    #[test]
    fn stale_traversal_never_returns_a_vacant_slot() {
        let mut store = LayerStore::new();
        let layer = store.create_layer();
        store.set_hit_policy(layer, HitPolicy::Region);
        store.set_bounds(layer, Size::new(20., 20.));
        store.evaluate();
        assert_eq!(store.hit_test(Point::ORIGIN).len(), 1);
        store.destroy_layer(layer);
        assert!(store.hit_test(Point::ORIGIN).is_empty());
    }

    #[test]
    fn overlapping_moves_refresh_ranges_before_inherited_edits() {
        let mut store = LayerStore::new();
        let [root, a, b, c, d, other] = core::array::from_fn(|_| store.create_layer());
        for (parent, child) in [(root, a), (root, b), (a, c), (a, d)] {
            store.add_child(parent, child);
        }
        store.evaluate();
        store.move_to_front(c);
        store.move_to_front(a);
        store.set_opacity(c, 0.2);
        store.set_opacity(a, 0.5);
        let changes = store.evaluate();
        assert_eq!(
            store.traversal_order(),
            [root, b, a, d, c, other].map(|v| v.index())
        );
        assert_eq!(changes.opacities, [a, d, c].map(|v| v.index()));
        assert_eq!(store.effective_opacity(c), 0.1);
        store.set_opacity(a, 0.5);
        store.set_transform(root, crate::transform::Transform3d::IDENTITY);
        assert!(store.evaluate().is_empty());
    }

    #[test]
    fn deep_groups_evaluate_and_destroy_without_recursion() {
        let mut store = LayerStore::new();
        let root = store.create_layer();
        let mut parent = root;
        for _ in 0..20000 {
            let leaf = store.create_layer();
            store.add_child(parent, leaf);
            parent = leaf;
        }
        assert_eq!(store.evaluate().added.len(), 20001);
        store.destroy_subtree(root);
        assert_eq!(store.evaluate().removed.len(), 20001);
    }

    #[test]
    #[should_panic(expected = "cannot introduce a cycle")]
    fn reject_cyclic_append() {
        let mut s = LayerStore::new();
        let [a, b] = core::array::from_fn(|_| s.create_layer());
        s.add_child(a, b);
        s.add_child(b, a);
    }

    #[test]
    #[should_panic(expected = "cannot introduce a cycle")]
    fn reject_cyclic_reparent() {
        let mut s = LayerStore::new();
        let [a, b, c] = core::array::from_fn(|_| s.create_layer());
        s.add_child(a, b);
        s.add_child(b, c);
        s.reparent(b, c);
    }

    #[test]
    #[should_panic(expected = "cannot introduce a cycle")]
    fn reject_cyclic_insert() {
        let mut s = LayerStore::new();
        let [a, b] = core::array::from_fn(|_| s.create_layer());
        s.add_child(a, b);
        s.insert_before(a, b);
    }
}
