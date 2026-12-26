// Copyright 2026 the Subduction Authors and the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Struct-of-arrays layer storage with allocation, topology, and property management.

use alloc::vec::Vec;

use kurbo::{Point, Rect, RoundedRect, Size};

use crate::transform::Transform3d;

use super::clip::ClipShape;
use super::id::{INVALID, LayerId, SurfaceId};
use super::traverse::Children;
use crate::dirty;

/// Per-layer boolean flags.
///
/// Setting [`hidden`](Self::hidden) suppresses all visual contribution of the
/// layer and its entire subtree. Properties can still be mutated while hidden;
/// evaluate after unhiding to refresh inherited visibility.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LayerFlags {
    /// Whether the layer (and its subtree) is hidden.
    pub hidden: bool,
}

/// Controls whether a layer participates in coarse hit testing.
///
/// Hit policy only controls participation. A hittable layer must still be
/// effectively visible, have an invertible world transform, contain the query
/// point within its hit rect or bounds, and pass its own and ancestor clips.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum HitPolicy {
    /// Hit test the layer only when it has attached content.
    ///
    /// This is the default and preserves the historical behavior where
    /// contentless grouping layers are skipped.
    #[default]
    Content,
    /// Hit test the layer's geometric hit region regardless of attached
    /// content.
    ///
    /// Use this for transparent layers, grouping layers, or compositor-level
    /// interaction regions.
    Region,
    /// Exclude the layer from hit testing even when it has content.
    Disabled,
}

/// A local-space geometric region used for coarse hit testing.
///
/// This is intentionally a closed, concrete set of common UI regions rather
/// than an arbitrary shape trait. Use `None` as the layer hit region to hit
/// test against the layer's full bounds.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HitRegion {
    /// An axis-aligned rectangle in layer-local coordinates.
    Rect(Rect),
    /// An axis-aligned rounded rectangle in layer-local coordinates.
    RoundedRect(RoundedRect),
}

impl HitRegion {
    /// Returns whether `point` lies inside this hit region.
    #[must_use]
    pub fn contains(&self, point: Point) -> bool {
        match self {
            Self::Rect(rect) => rect.contains(point),
            Self::RoundedRect(rounded) => {
                use kurbo::Shape;
                rounded.contains(point)
            }
        }
    }

    /// Returns whether this region has zero or negative extent.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Rect(rect) => rect.width() <= 0.0 || rect.height() <= 0.0,
            Self::RoundedRect(rounded) => rounded.width() <= 0.0 || rounded.height() <= 0.0,
        }
    }
}

/// Struct-of-arrays storage for all layers.
///
/// Layers are addressed by [`LayerId`] handles. Internally, each layer occupies
/// a slot in parallel arrays. Destroyed layers are recycled via a free list,
/// and generation counters prevent stale handle access within this store.
///
/// Use handles only with their originating store. Evaluate after edits before
/// reading computed values, traversal or hits. Raw `*_at` accessors skip
/// generation checks. Pass only live indices from the current evaluation,
/// never removed slots or indices retained across edits.
#[derive(Debug)]
pub struct LayerStore {
    // -- Topology --
    pub(crate) parent: Vec<u32>,
    pub(crate) first_child: Vec<u32>,
    pub(crate) last_child: Vec<u32>,
    pub(crate) next_sibling: Vec<u32>,
    pub(crate) prev_sibling: Vec<u32>,

    // -- Local properties (set by callers) --
    pub(crate) local_transform: Vec<Transform3d>,
    pub(crate) local_opacity: Vec<f32>,
    pub(crate) clip: Vec<Option<ClipShape>>,
    pub(crate) content: Vec<Option<SurfaceId>>,
    pub(crate) flags: Vec<LayerFlags>,
    pub(crate) bounds: Vec<Size>,
    pub(crate) hit_region: Vec<Option<HitRegion>>,
    pub(crate) hit_policy: Vec<HitPolicy>,

    // -- Computed properties (written by evaluate) --
    pub(crate) world_transform: Vec<Transform3d>,
    pub(crate) effective_opacity: Vec<f32>,
    pub(crate) effective_hidden: Vec<bool>,

    // -- Allocation --
    pub(crate) generation: Vec<u32>,
    pub(crate) live: Vec<bool>,
    pub(crate) free_list: Vec<u32>,
    pub(crate) slot_count: u32,
    live_count: usize,

    // -- Dirty tracking --
    pub(crate) dirty: dirty::Pending,
    // Half-open preorder intervals. Refreshed before expanding inherited changes.
    pub(crate) spans: Vec<core::ops::Range<usize>>,

    // -- Traversal cache --
    pub(crate) traversal_order: Vec<u32>,
    pub(crate) traversal_dirty: bool,
    pub(crate) reordered: Vec<u32>,

    // -- Lifecycle tracking --
    // Position in pending_added, or INVALID for already presented slots.
    pub(crate) addition: Vec<u32>,
    pub(crate) pending_added: Vec<u32>,
    pub(crate) pending_removed: Vec<u32>,
}

impl Default for LayerStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LayerStore {
    /// Creates an empty layer store.
    #[must_use]
    pub fn new() -> Self {
        Self {
            parent: Vec::new(),
            first_child: Vec::new(),
            last_child: Vec::new(),
            next_sibling: Vec::new(),
            prev_sibling: Vec::new(),
            local_transform: Vec::new(),
            local_opacity: Vec::new(),
            clip: Vec::new(),
            content: Vec::new(),
            flags: Vec::new(),
            bounds: Vec::new(),
            hit_region: Vec::new(),
            hit_policy: Vec::new(),
            world_transform: Vec::new(),
            effective_opacity: Vec::new(),
            effective_hidden: Vec::new(),
            generation: Vec::new(),
            live: Vec::new(),
            free_list: Vec::new(),
            slot_count: 0,
            live_count: 0,
            dirty: dirty::Pending::default(),
            spans: Vec::new(),
            traversal_order: Vec::new(),
            traversal_dirty: true,
            reordered: Vec::new(),
            addition: Vec::new(),
            pending_added: Vec::new(),
            pending_removed: Vec::new(),
        }
    }

    /// Returns the number of live layers in the store.
    ///
    /// Destroyed layers are not counted, even though their slots may remain
    /// allocated internally for reuse.
    #[must_use]
    pub fn len(&self) -> usize {
        self.live_count
    }

    /// Returns whether the store contains no live layers.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn mark_inherited_dirty(&mut self, idx: u32) {
        self.dirty.mark(idx, dirty::Channel::Transform);
        self.dirty.mark(idx, dirty::Channel::Opacity);
    }

    // -- Allocation API --

    /// Creates a new layer and returns its handle.
    ///
    /// The layer starts with an identity transform, full opacity, no clip,
    /// no content, content-gated hit testing, and no parent.
    ///
    /// # Panics
    ///
    /// Panics if the store runs out of slots or the pending additions
    /// cannot be indexed with a non-sentinel `u32`.
    pub fn create_layer(&mut self) -> LayerId {
        let addition =
            u32::try_from(self.pending_added.len()).expect("too many creations between frames");
        assert_ne!(addition, INVALID, "too many creations between frames");
        let idx = if let Some(idx) = self.free_list.pop() {
            self.live[idx as usize] = true;
            self.parent[idx as usize] = INVALID;
            self.first_child[idx as usize] = INVALID;
            self.last_child[idx as usize] = INVALID;
            self.next_sibling[idx as usize] = INVALID;
            self.prev_sibling[idx as usize] = INVALID;
            self.local_transform[idx as usize] = Transform3d::IDENTITY;
            self.local_opacity[idx as usize] = 1.0;
            self.clip[idx as usize] = None;
            self.content[idx as usize] = None;
            self.flags[idx as usize] = LayerFlags::default();
            self.bounds[idx as usize] = Size::ZERO;
            self.hit_region[idx as usize] = None;
            self.hit_policy[idx as usize] = HitPolicy::default();
            self.world_transform[idx as usize] = Transform3d::IDENTITY;
            self.effective_opacity[idx as usize] = 1.0;
            self.effective_hidden[idx as usize] = false;
            idx
        } else {
            // Allocate a new slot.
            let idx = self.slot_count;
            assert_ne!(idx, INVALID, "too many layer slots");
            self.slot_count += 1;
            self.parent.push(INVALID);
            self.first_child.push(INVALID);
            self.last_child.push(INVALID);
            self.next_sibling.push(INVALID);
            self.prev_sibling.push(INVALID);
            self.local_transform.push(Transform3d::IDENTITY);
            self.local_opacity.push(1.0);
            self.clip.push(None);
            self.content.push(None);
            self.flags.push(LayerFlags::default());
            self.bounds.push(Size::ZERO);
            self.hit_region.push(None);
            self.hit_policy.push(HitPolicy::default());
            self.world_transform.push(Transform3d::IDENTITY);
            self.effective_opacity.push(1.0);
            self.effective_hidden.push(false);
            self.generation.push(0);
            self.addition.push(INVALID);
            self.live.push(true);
            self.dirty.add_slot();
            self.spans.push(0..0);
            idx
        };

        self.traversal_dirty = true;
        self.live_count += 1;
        self.addition[idx as usize] = addition;
        self.pending_added.push(idx);

        LayerId {
            idx,
            generation: self.generation[idx as usize],
        }
    }

    /// Destroys a layer, freeing its slot for reuse.
    ///
    /// # Panics
    ///
    /// Panics if the layer has children (remove them first) or if the handle
    /// is stale.
    pub fn destroy_layer(&mut self, id: LayerId) {
        self.validate(id);
        let idx = id.idx;
        assert!(
            self.first_child[idx as usize] == INVALID,
            "cannot destroy layer with children"
        );

        // Remove from parent's child list if attached.
        if self.parent[idx as usize] != INVALID {
            self.unlink_from_parent(idx);
        }

        self.dirty.discard(idx);

        // Retire an exhausted slot. Wrapping would revive its oldest handle.
        self.live[idx as usize] = false;
        self.live_count -= 1;
        if let Some(next) = self.generation[idx as usize].checked_add(1) {
            self.generation[idx as usize] = next;
            self.free_list.push(idx);
        }
        self.traversal_dirty = true;
        let position = self.addition[idx as usize];
        if position == INVALID {
            self.pending_removed.push(idx);
        } else {
            // This lifetime was never presented. Leave a hole to preserve creation order.
            self.pending_added[position as usize] = INVALID;
        }
    }

    /// Returns whether the given handle refers to a live layer.
    #[must_use]
    pub fn is_alive(&self, id: LayerId) -> bool {
        (id.idx < self.slot_count)
            && self.generation[id.idx as usize] == id.generation
            && self.live[id.idx as usize]
    }

    // -- Topology API --

    /// Adds `child` as the last child of `parent`.
    ///
    /// Sibling order is back-to-front, so the appended child is the front-most
    /// child of `parent`.
    ///
    /// # Panics
    ///
    /// Panics for stale handles, a child with a parent, or a cycle.
    pub fn add_child(&mut self, parent: LayerId, child: LayerId) {
        self.validate(parent);
        self.validate(child);
        self.check_attachment(child.idx, parent.idx);
        let p = parent.idx;
        let c = child.idx;
        assert!(
            self.parent[c as usize] == INVALID,
            "child already has a parent"
        );

        self.append_unlinked_child(p, c);

        self.traversal_dirty = true;
        self.mark_inherited_dirty(c);
    }

    /// Moves `layer` directly before `sibling` in their parent's child list.
    ///
    /// Sibling order is back-to-front, so this places `layer` immediately
    /// behind `sibling`. This is a same-parent reorder operation; it does not
    /// change inherited transform or opacity state.
    ///
    /// # Panics
    ///
    /// Panics if either handle is stale, either layer has no parent, or the
    /// layers do not share the same parent.
    pub fn move_before(&mut self, layer: LayerId, sibling: LayerId) {
        self.validate(layer);
        self.validate(sibling);
        if layer == sibling {
            return;
        }

        let layer_idx = layer.idx;
        let sibling_idx = sibling.idx;
        if self.next_sibling[layer_idx as usize] == sibling_idx {
            return;
        }

        let parent = self.shared_reorder_parent(layer_idx, sibling_idx);
        self.unlink_from_parent(layer_idx);
        self.insert_unlinked_before(layer_idx, sibling_idx, parent);
        self.mark_topology_reordered(parent);
    }

    /// Moves `layer` directly after `sibling` in their parent's child list.
    ///
    /// Sibling order is back-to-front, so this places `layer` immediately in
    /// front of `sibling`. This is a same-parent reorder operation; it does not
    /// change inherited transform or opacity state.
    ///
    /// # Panics
    ///
    /// Panics if either handle is stale, either layer has no parent, or the
    /// layers do not share the same parent.
    pub fn move_after(&mut self, layer: LayerId, sibling: LayerId) {
        self.validate(layer);
        self.validate(sibling);
        if layer == sibling {
            return;
        }

        let layer_idx = layer.idx;
        let sibling_idx = sibling.idx;
        if self.prev_sibling[layer_idx as usize] == sibling_idx {
            return;
        }

        let parent = self.shared_reorder_parent(layer_idx, sibling_idx);
        self.unlink_from_parent(layer_idx);
        self.insert_unlinked_after(layer_idx, sibling_idx, parent);
        self.mark_topology_reordered(parent);
    }

    /// Moves `layer` to the front of its parent's child list.
    ///
    /// Sibling order is back-to-front, so the front-most child is the last
    /// sibling visited during normal traversal and the first sibling considered
    /// during hit testing.
    ///
    /// # Panics
    ///
    /// Panics if the handle is stale or the layer has no parent.
    pub fn move_to_front(&mut self, layer: LayerId) {
        self.validate(layer);
        let layer_idx = layer.idx;
        let parent = self.reorder_parent(layer_idx);
        if self.next_sibling[layer_idx as usize] == INVALID {
            return;
        }

        self.unlink_from_parent(layer_idx);
        self.append_unlinked_child(parent, layer_idx);
        self.mark_topology_reordered(parent);
    }

    /// Moves `layer` to the back of its parent's child list.
    ///
    /// Sibling order is back-to-front, so the back-most child is the first
    /// sibling visited during normal traversal and the last sibling considered
    /// during hit testing.
    ///
    /// # Panics
    ///
    /// Panics if the handle is stale or the layer has no parent.
    pub fn move_to_back(&mut self, layer: LayerId) {
        self.validate(layer);
        let layer_idx = layer.idx;
        let parent = self.reorder_parent(layer_idx);
        if self.prev_sibling[layer_idx as usize] == INVALID {
            return;
        }

        self.unlink_from_parent(layer_idx);
        self.prepend_unlinked_child(parent, layer_idx);
        self.mark_topology_reordered(parent);
    }

    /// Removes `child` from its current parent.
    ///
    /// # Panics
    ///
    /// Panics if the handle is stale or the layer has no parent.
    pub fn remove_from_parent(&mut self, child: LayerId) {
        self.validate(child);
        let c = child.idx;
        assert!(self.parent[c as usize] != INVALID, "layer has no parent");

        self.unlink_from_parent(c);
        self.traversal_dirty = true;
        self.mark_inherited_dirty(c);
    }

    /// Destroys `root` and all descendants in postorder.
    ///
    /// Descendants are destroyed before their parents, using the current
    /// back-to-front child order. This preserves the same generation
    /// invalidation and lifecycle reporting semantics as repeated
    /// [`destroy_layer`](Self::destroy_layer) calls.
    ///
    /// # Panics
    ///
    /// Panics if `root` is stale.
    pub fn destroy_subtree(&mut self, root: LayerId) {
        self.validate(root);

        // Always descend to the first remaining leaf. Unlinking it advances
        // its parent to the next sibling, without a stack or a temporary list.
        let mut idx = root.idx;
        loop {
            let child = self.first_child[idx as usize];
            if child != INVALID {
                idx = child;
                continue;
            }
            let parent = self.parent[idx as usize];
            self.destroy_layer(LayerId {
                idx,
                generation: self.generation[idx as usize],
            });
            if idx == root.idx {
                break;
            }
            idx = parent;
        }
    }

    /// Moves `child` to be a child of `new_parent`.
    ///
    /// If `child` already has a parent, it is removed first.
    ///
    /// # Panics
    ///
    /// Panics for stale handles or a cycle.
    pub fn reparent(&mut self, child: LayerId, new_parent: LayerId) {
        self.validate(child);
        self.validate(new_parent);
        let c = child.idx;
        let p = new_parent.idx;
        if self.parent[c as usize] == p {
            self.move_to_front(child);
            return;
        }
        self.check_attachment(c, p);
        if self.parent[c as usize] != INVALID {
            self.unlink_from_parent(c);
        }
        self.append_unlinked_child(p, c);
        self.traversal_dirty = true;
        self.mark_inherited_dirty(c);
    }

    /// Inserts `child` before `sibling` in the sibling list.
    ///
    /// `child` must not already have a parent. `sibling` must have a parent.
    ///
    /// # Panics
    ///
    /// Panics if handles are stale, `child` already has a parent, or `sibling`
    /// has no parent, or if the insertion would create a cycle.
    pub fn insert_before(&mut self, child: LayerId, sibling: LayerId) {
        self.validate(child);
        self.validate(sibling);
        let c = child.idx;
        let s = sibling.idx;
        assert!(
            self.parent[c as usize] == INVALID,
            "child already has a parent"
        );
        let p = self.parent[s as usize];
        assert!(p != INVALID, "sibling has no parent");

        self.check_attachment(c, p);
        self.insert_unlinked_before(c, s, p);
        self.traversal_dirty = true;
        self.mark_inherited_dirty(c);
    }

    /// Returns the parent of a layer, if any.
    #[must_use]
    pub fn parent(&self, id: LayerId) -> Option<LayerId> {
        self.validate(id);
        let p = self.parent[id.idx as usize];
        if p == INVALID {
            None
        } else {
            Some(LayerId {
                idx: p,
                generation: self.generation[p as usize],
            })
        }
    }

    /// Returns an iterator over the direct children of a layer.
    #[must_use]
    pub fn children(&self, id: LayerId) -> Children<'_> {
        self.validate(id);
        Children::new(self, self.first_child[id.idx as usize])
    }

    /// Returns live root handles in slot order.
    #[must_use]
    pub fn roots(&self) -> Vec<LayerId> {
        let mut roots = Vec::new();
        for idx in 0..self.slot_count {
            if self.parent[idx as usize] == INVALID && self.live[idx as usize] {
                roots.push(LayerId {
                    idx,
                    generation: self.generation[idx as usize],
                });
            }
        }
        roots
    }

    // -- Property getters (read-only, no dirty marking) --

    /// Returns the local transform of a layer.
    #[must_use]
    pub fn local_transform(&self, id: LayerId) -> Transform3d {
        self.validate(id);
        self.local_transform[id.idx as usize]
    }

    /// Returns the local opacity of a layer.
    #[must_use]
    pub fn local_opacity(&self, id: LayerId) -> f32 {
        self.validate(id);
        self.local_opacity[id.idx as usize]
    }

    /// Returns the clip shape of a layer.
    #[must_use]
    pub fn clip(&self, id: LayerId) -> Option<ClipShape> {
        self.validate(id);
        self.clip[id.idx as usize]
    }

    /// Returns the surface content of a layer.
    #[must_use]
    pub fn content(&self, id: LayerId) -> Option<SurfaceId> {
        self.validate(id);
        self.content[id.idx as usize]
    }

    /// Returns the flags of a layer.
    #[must_use]
    pub fn flags(&self, id: LayerId) -> LayerFlags {
        self.validate(id);
        self.flags[id.idx as usize]
    }

    /// Returns the bounds (width × height) of a layer.
    #[must_use]
    pub fn bounds(&self, id: LayerId) -> Size {
        self.validate(id);
        self.bounds[id.idx as usize]
    }

    /// Returns the optional hit-test region of a layer.
    ///
    /// When `Some`, [`hit_test`](Self::hit_test) checks containment against
    /// this region instead of the layer's full bounds. When `None` (the
    /// default), the full bounds are used.
    #[must_use]
    pub fn hit_region(&self, id: LayerId) -> Option<HitRegion> {
        self.validate(id);
        self.hit_region[id.idx as usize]
    }

    /// Returns the hit-test participation policy of a layer.
    #[must_use]
    pub fn hit_policy(&self, id: LayerId) -> HitPolicy {
        self.validate(id);
        self.hit_policy[id.idx as usize]
    }

    /// Returns the computed world transform of a layer.
    ///
    /// Only valid after [`evaluate`](Self::evaluate) has been called.
    #[must_use]
    pub fn world_transform(&self, id: LayerId) -> Transform3d {
        self.validate(id);
        self.world_transform[id.idx as usize]
    }

    /// Returns the computed effective opacity of a layer.
    ///
    /// Only valid after [`evaluate`](Self::evaluate) has been called.
    #[must_use]
    pub fn effective_opacity(&self, id: LayerId) -> f32 {
        self.validate(id);
        self.effective_opacity[id.idx as usize]
    }

    /// Returns whether the layer is effectively hidden (including by an
    /// ancestor's hidden flag).
    ///
    /// Only valid after [`evaluate`](Self::evaluate) has been called.
    #[must_use]
    pub fn effective_hidden(&self, id: LayerId) -> bool {
        self.validate(id);
        self.effective_hidden[id.idx as usize]
    }

    // -- Mutation API (auto-marks dirty) --

    /// Sets the local transform of a layer.
    ///
    /// A changed value schedules the subtree for the next evaluation.
    pub fn set_transform(&mut self, id: LayerId, transform: Transform3d) {
        self.validate(id);
        if self.local_transform[id.idx as usize] == transform {
            return;
        }
        self.local_transform[id.idx as usize] = transform;
        self.dirty.mark(id.idx, dirty::Channel::Transform);
    }

    /// Sets the local opacity of a layer.
    ///
    /// A changed value schedules the subtree for the next evaluation.
    pub fn set_opacity(&mut self, id: LayerId, opacity: f32) {
        self.validate(id);
        if self.local_opacity[id.idx as usize].to_bits() == opacity.to_bits() {
            return;
        }
        self.local_opacity[id.idx as usize] = opacity;
        self.dirty.mark(id.idx, dirty::Channel::Opacity);
    }

    /// Sets the clip shape of a layer.
    pub fn set_clip(&mut self, id: LayerId, clip: Option<ClipShape>) {
        self.validate(id);
        if self.clip[id.idx as usize] == clip {
            return;
        }
        self.clip[id.idx as usize] = clip;
        self.dirty.mark(id.idx, dirty::Channel::Clip);
    }

    /// Sets the surface content token attached to a layer.
    ///
    /// The store records only the [`SurfaceId`] attachment. It does not create,
    /// retain, release, or destroy the host-owned surface resource keyed by
    /// that ID. Writing the same token signals refreshed surface content.
    pub fn set_content(&mut self, id: LayerId, content: Option<SurfaceId>) {
        self.validate(id);
        self.content[id.idx as usize] = content;
        self.dirty.mark(id.idx, dirty::Channel::Content);
    }

    /// Sets the flags of a layer.
    pub fn set_flags(&mut self, id: LayerId, flags: LayerFlags) {
        self.validate(id);
        if self.flags[id.idx as usize] == flags {
            return;
        }
        self.flags[id.idx as usize] = flags;
        // Visibility inherits along the same path as transforms.
        self.dirty.mark(id.idx, dirty::Channel::Transform);
    }

    /// Sets the bounds (width × height) of a layer.
    pub fn set_bounds(&mut self, id: LayerId, bounds: Size) {
        self.validate(id);
        if self.bounds[id.idx as usize] == bounds {
            return;
        }
        self.bounds[id.idx as usize] = bounds;
        self.dirty.mark(id.idx, dirty::Channel::Bounds);
    }

    /// Sets an optional hit-test region for a layer (in local coordinates).
    ///
    /// When set, [`hit_test`](Self::hit_test) checks containment against this
    /// region instead of the full bounds. Use this when the layer's surface is
    /// larger than its interactive area, or when its interaction region is
    /// rounded independently from its render clip.
    ///
    /// No dirty channel is marked — hit testing is a read-only query.
    pub fn set_hit_region(&mut self, id: LayerId, hit_region: Option<HitRegion>) {
        self.validate(id);
        self.hit_region[id.idx as usize] = hit_region;
    }

    /// Sets the hit-test participation policy of a layer.
    ///
    /// No dirty channel is marked — hit testing is a read-only query, and
    /// presenters do not consume hit policy through
    /// [`FrameChanges`](crate::layer::FrameChanges).
    pub fn set_hit_policy(&mut self, id: LayerId, hit_policy: HitPolicy) {
        self.validate(id);
        self.hit_policy[id.idx as usize] = hit_policy;
    }

    // -- Raw-index accessors for backends --
    //
    // These accept raw slot indices (as found in `FrameChanges`) rather than
    // `LayerId` handles, skipping generation validation. Only use with indices
    // that came from `FrameChanges` or `traversal_order()`.

    /// Returns the computed world transform at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn world_transform_at(&self, idx: u32) -> Transform3d {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.world_transform[idx as usize]
    }

    /// Returns the local (non-inherited) transform at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn local_transform_at(&self, idx: u32) -> Transform3d {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.local_transform[idx as usize]
    }

    /// Returns the local (non-inherited) opacity at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn local_opacity_at(&self, idx: u32) -> f32 {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.local_opacity[idx as usize]
    }

    /// Returns the computed effective opacity at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn effective_opacity_at(&self, idx: u32) -> f32 {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.effective_opacity[idx as usize]
    }

    /// Returns whether the layer at raw slot `idx` is effectively hidden.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn effective_hidden_at(&self, idx: u32) -> bool {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.effective_hidden[idx as usize]
    }

    /// Returns the clip shape at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn clip_at(&self, idx: u32) -> Option<ClipShape> {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.clip[idx as usize]
    }

    /// Returns the surface content at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn content_at(&self, idx: u32) -> Option<SurfaceId> {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.content[idx as usize]
    }

    /// Returns the flags at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn flags_at(&self, idx: u32) -> LayerFlags {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.flags[idx as usize]
    }

    /// Returns the bounds at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn bounds_at(&self, idx: u32) -> Size {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.bounds[idx as usize]
    }

    /// Returns the hit-test region at raw slot `idx`.
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn hit_region_at(&self, idx: u32) -> Option<HitRegion> {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        self.hit_region[idx as usize]
    }

    /// Returns the raw parent slot index at raw slot `idx`, or `None` if
    /// the layer is a root (has no parent).
    ///
    /// # Panics
    ///
    /// Panics if `idx` lies outside the allocated slots.
    #[must_use]
    pub fn parent_at(&self, idx: u32) -> Option<u32> {
        assert!(
            idx < self.slot_count,
            "slot index {idx} out of range (len {})",
            self.slot_count
        );
        let p = self.parent[idx as usize];
        if p == INVALID { None } else { Some(p) }
    }

    // -- Internal helpers --

    /// Panics if the handle is stale.
    fn validate(&self, id: LayerId) {
        assert!(
            self.is_alive(id),
            "stale LayerId: {id:?} (current gen: {})",
            if id.idx < self.slot_count {
                self.generation[id.idx as usize]
            } else {
                u32::MAX
            }
        );
    }

    fn check_attachment(&self, child: u32, mut parent: u32) {
        // A detached leaf cannot contain the proposed parent. Keep construction linear
        // even when building a deep chain one leaf at a time.
        assert_ne!(parent, child, "cannot introduce a cycle");
        if self.first_child[child as usize] == INVALID {
            return;
        }
        while parent != INVALID {
            assert_ne!(parent, child, "cannot introduce a cycle");
            parent = self.parent[parent as usize];
        }
    }

    fn reorder_parent(&self, idx: u32) -> u32 {
        let parent = self.parent[idx as usize];
        assert!(parent != INVALID, "layer has no parent");
        parent
    }

    fn shared_reorder_parent(&self, layer: u32, sibling: u32) -> u32 {
        let parent = self.reorder_parent(layer);
        let sibling_parent = self.reorder_parent(sibling);
        assert_eq!(parent, sibling_parent, "layers must share a parent");
        parent
    }

    fn mark_topology_reordered(&mut self, parent: u32) {
        if !self.traversal_dirty && self.reordered.last() != Some(&parent) {
            self.reordered.push(parent);
        }
    }

    fn prepend_unlinked_child(&mut self, parent: u32, child: u32) {
        self.parent[child as usize] = parent;
        self.prev_sibling[child as usize] = INVALID;
        self.next_sibling[child as usize] = self.first_child[parent as usize];

        if self.first_child[parent as usize] != INVALID {
            self.prev_sibling[self.first_child[parent as usize] as usize] = child;
        } else {
            self.last_child[parent as usize] = child;
        }
        self.first_child[parent as usize] = child;
    }

    fn append_unlinked_child(&mut self, parent: u32, child: u32) {
        self.parent[child as usize] = parent;
        self.prev_sibling[child as usize] = INVALID;
        self.next_sibling[child as usize] = INVALID;

        let last = self.last_child[parent as usize];
        if last == INVALID {
            self.first_child[parent as usize] = child;
        } else {
            self.next_sibling[last as usize] = child;
            self.prev_sibling[child as usize] = last;
        }
        self.last_child[parent as usize] = child;
    }

    fn insert_unlinked_before(&mut self, child: u32, sibling: u32, parent: u32) {
        self.parent[child as usize] = parent;
        self.next_sibling[child as usize] = sibling;
        self.prev_sibling[child as usize] = self.prev_sibling[sibling as usize];

        if self.prev_sibling[sibling as usize] != INVALID {
            self.next_sibling[self.prev_sibling[sibling as usize] as usize] = child;
        } else {
            self.first_child[parent as usize] = child;
        }
        self.prev_sibling[sibling as usize] = child;
    }

    fn insert_unlinked_after(&mut self, child: u32, sibling: u32, parent: u32) {
        self.parent[child as usize] = parent;
        self.prev_sibling[child as usize] = sibling;
        self.next_sibling[child as usize] = self.next_sibling[sibling as usize];

        if self.next_sibling[sibling as usize] != INVALID {
            self.prev_sibling[self.next_sibling[sibling as usize] as usize] = child;
        } else {
            self.last_child[parent as usize] = child;
        }
        self.next_sibling[sibling as usize] = child;
    }

    /// Removes `idx` from its parent's child list without touching dirty state.
    fn unlink_from_parent(&mut self, idx: u32) {
        let p = self.parent[idx as usize];
        let prev = self.prev_sibling[idx as usize];
        let next = self.next_sibling[idx as usize];

        if prev != INVALID {
            self.next_sibling[prev as usize] = next;
        } else {
            // Was first child.
            self.first_child[p as usize] = next;
        }

        if next != INVALID {
            self.prev_sibling[next as usize] = prev;
        } else {
            self.last_child[p as usize] = prev;
        }

        self.parent[idx as usize] = INVALID;
        self.prev_sibling[idx as usize] = INVALID;
        self.next_sibling[idx as usize] = INVALID;
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;

    use super::*;

    fn child_order(store: &LayerStore, parent: LayerId) -> Vec<LayerId> {
        store.children(parent).collect()
    }

    #[test]
    fn create_and_destroy() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        assert!(store.is_alive(id));
        store.destroy_layer(id);
        assert!(!store.is_alive(id));
    }

    #[test]
    fn len_counts_live_layers() {
        let mut store = LayerStore::new();
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());

        let first = store.create_layer();
        let second = store.create_layer();
        assert_eq!(store.len(), 2);
        assert!(!store.is_empty());

        store.destroy_layer(first);
        assert_eq!(store.len(), 1);
        assert!(!store.is_empty());

        let reused = store.create_layer();
        assert_eq!(store.len(), 2);
        assert_ne!(first.generation(), reused.generation());

        store.destroy_layer(second);
        store.destroy_layer(reused);
        assert_eq!(store.len(), 0);
        assert!(store.is_empty());
    }

    #[test]
    fn exhausted_slot_cannot_revive_a_stale_layer() {
        let mut store = LayerStore::new();
        let first = store.create_layer();
        store.generation[first.idx as usize] = u32::MAX;
        let last = LayerId {
            generation: u32::MAX,
            ..first
        };
        store.destroy_layer(last);
        assert!(store.is_empty());
        let next = store.create_layer();
        assert_ne!(first.index(), next.index());
        assert!(!store.is_alive(first));
        assert!(!store.is_alive(last));
        assert_eq!(store.evaluate().added, [next.index()]);
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn generation_prevents_stale_access() {
        let mut store = LayerStore::new();
        let id1 = store.create_layer();
        store.destroy_layer(id1);
        let id2 = store.create_layer();
        // id2 reuses the same slot but has a different generation.
        assert!(!store.is_alive(id1));
        assert!(store.is_alive(id2));
        assert_eq!(id1.idx, id2.idx);
        assert_ne!(id1.generation, id2.generation);
    }

    #[test]
    fn add_child_and_query() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child1 = store.create_layer();
        let child2 = store.create_layer();

        store.add_child(parent, child1);
        store.add_child(parent, child2);

        assert_eq!(store.parent(child1), Some(parent));
        assert_eq!(store.parent(child2), Some(parent));

        let kids: Vec<_> = store.children(parent).collect();
        assert_eq!(kids.len(), 2);
        assert_eq!(kids[0], child1);
        assert_eq!(kids[1], child2);
    }

    #[test]
    fn remove_from_parent_works() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();

        store.add_child(parent, child);
        assert_eq!(store.parent(child), Some(parent));

        store.remove_from_parent(child);
        assert_eq!(store.parent(child), None);
        assert!(store.children(parent).next().is_none());
    }

    #[test]
    fn insert_before_works() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let a = store.create_layer();
        let b = store.create_layer();
        let c = store.create_layer();

        store.add_child(parent, a);
        store.add_child(parent, c);
        store.insert_before(b, c);

        let kids: Vec<_> = store.children(parent).collect();
        assert_eq!(kids, vec![a, b, c]);
    }

    #[test]
    fn reorder_apis_update_child_order() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let a = store.create_layer();
        let b = store.create_layer();
        let c = store.create_layer();

        store.add_child(parent, a);
        store.add_child(parent, b);
        store.add_child(parent, c);
        assert_eq!(child_order(&store, parent), vec![a, b, c]);

        store.move_to_front(a);
        assert_eq!(child_order(&store, parent), vec![b, c, a]);

        store.move_to_back(a);
        assert_eq!(child_order(&store, parent), vec![a, b, c]);

        store.move_after(a, c);
        assert_eq!(child_order(&store, parent), vec![b, c, a]);

        store.move_before(a, b);
        assert_eq!(child_order(&store, parent), vec![a, b, c]);

        store.move_before(c, a);
        assert_eq!(child_order(&store, parent), vec![c, a, b]);

        store.move_after(c, b);
        assert_eq!(child_order(&store, parent), vec![a, b, c]);
    }

    #[test]
    fn reorder_marks_topology_without_inherited_dirty() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let a = store.create_layer();
        let b = store.create_layer();

        store.add_child(parent, a);
        store.add_child(parent, b);
        let _ = store.evaluate();

        store.move_to_front(a);
        let changes = store.evaluate();
        assert!(changes.topology_changed);
        assert!(changes.transforms.is_empty());
        assert!(changes.opacities.is_empty());
    }

    #[test]
    fn redundant_reorder_does_not_mark_topology() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let a = store.create_layer();
        let b = store.create_layer();

        store.add_child(parent, a);
        store.add_child(parent, b);
        let _ = store.evaluate();

        store.move_before(a, b);
        store.move_after(b, a);
        store.move_to_back(a);
        store.move_to_front(b);

        let changes = store.evaluate();
        assert!(!changes.topology_changed);
    }

    #[test]
    #[should_panic(expected = "layers must share a parent")]
    fn move_before_requires_shared_parent() {
        let mut store = LayerStore::new();
        let first_parent = store.create_layer();
        let second_parent = store.create_layer();
        let a = store.create_layer();
        let b = store.create_layer();

        store.add_child(first_parent, a);
        store.add_child(second_parent, b);
        store.move_before(a, b);
    }

    #[test]
    #[should_panic(expected = "layer has no parent")]
    fn move_to_front_requires_parent() {
        let mut store = LayerStore::new();
        let root = store.create_layer();
        store.move_to_front(root);
    }

    #[test]
    fn reparent_works() {
        let mut store = LayerStore::new();
        let p1 = store.create_layer();
        let p2 = store.create_layer();
        let child = store.create_layer();

        store.add_child(p1, child);
        assert_eq!(store.parent(child), Some(p1));

        store.reparent(child, p2);
        assert_eq!(store.parent(child), Some(p2));
        assert!(store.children(p1).next().is_none());
    }

    #[test]
    fn roots_returns_parentless_layers() {
        let mut store = LayerStore::new();
        let a = store.create_layer();
        let b = store.create_layer();
        let c = store.create_layer();

        store.add_child(a, c);

        let roots = store.roots();
        assert!(roots.contains(&a));
        assert!(roots.contains(&b));
        assert!(!roots.contains(&c));
    }

    #[test]
    #[should_panic(expected = "cannot destroy layer with children")]
    fn destroy_with_children_panics() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();
        store.add_child(parent, child);
        store.destroy_layer(parent);
    }

    #[test]
    fn destroy_subtree_unlinks_from_parent_and_reports_postorder() {
        let mut store = LayerStore::new();
        let root = store.create_layer();
        let branch = store.create_layer();
        let sibling = store.create_layer();
        let leaf = store.create_layer();

        store.add_child(root, branch);
        store.add_child(root, sibling);
        store.add_child(branch, leaf);
        let _ = store.evaluate();

        store.destroy_subtree(branch);

        assert!(store.is_alive(root));
        assert!(store.is_alive(sibling));
        assert!(!store.is_alive(branch));
        assert!(!store.is_alive(leaf));
        assert_eq!(store.len(), 2);
        assert_eq!(child_order(&store, root), vec![sibling]);

        let changes = store.evaluate();
        assert_eq!(changes.removed, vec![leaf.idx, branch.idx]);
        assert!(changes.topology_changed);
    }

    #[test]
    #[should_panic(expected = "stale LayerId")]
    fn destroyed_handle_panics_on_get_transform() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        store.destroy_layer(id);
        let _ = store.world_transform(id);
    }

    #[test]
    #[should_panic(expected = "stale LayerId")]
    fn destroyed_handle_panics_on_set_transform() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        store.destroy_layer(id);
        store.set_transform(id, Transform3d::IDENTITY);
    }

    #[test]
    #[should_panic(expected = "stale LayerId")]
    fn destroyed_handle_panics_on_add_child() {
        let mut store = LayerStore::new();
        let root = store.create_layer();
        let id = store.create_layer();
        store.destroy_layer(id);
        store.add_child(root, id);
    }

    #[test]
    #[should_panic(expected = "stale LayerId")]
    fn destroyed_handle_panics_on_parent() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        store.destroy_layer(id);
        let _ = store.parent(id);
    }

    #[test]
    fn set_transform_marks_dirty() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        store.set_transform(id, Transform3d::from_scale(2.0, 2.0, 2.0));
        assert_eq!(
            store.local_transform(id),
            Transform3d::from_scale(2.0, 2.0, 2.0)
        );
    }

    #[test]
    fn set_opacity_marks_dirty() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        // Consume initial creation dirtiness.
        let _ = store.evaluate();

        store.set_opacity(id, 0.5);
        let changes = store.evaluate();
        assert!(
            changes.opacities.contains(&id.idx),
            "opacity channel should contain the layer"
        );
    }

    #[test]
    fn set_clip_marks_dirty() {
        use crate::layer::ClipShape;

        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_clip(id, Some(ClipShape::Rect(Rect::new(0.0, 0.0, 100.0, 100.0))));
        let changes = store.evaluate();
        assert!(
            changes.clips.contains(&id.idx),
            "clip channel should contain the layer"
        );
    }

    #[test]
    fn set_content_marks_dirty() {
        use crate::layer::SurfaceId;

        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_content(id, Some(SurfaceId::from_raw_parts(42, 0)));
        let changes = store.evaluate();
        assert!(
            changes.content.contains(&id.idx),
            "content channel should contain the layer"
        );
    }

    #[test]
    fn hit_policy_defaults_and_resets_on_slot_reuse() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        assert_eq!(store.hit_policy(id), HitPolicy::Content);

        store.set_hit_policy(id, HitPolicy::Region);
        assert_eq!(store.hit_policy(id), HitPolicy::Region);

        store.destroy_layer(id);
        let reused = store.create_layer();
        assert_eq!(store.hit_policy(reused), HitPolicy::Content);
    }

    #[test]
    fn set_hit_policy_does_not_mark_frame_changes() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_hit_policy(id, HitPolicy::Region);
        let changes = store.evaluate();

        assert!(changes.is_empty());
    }

    #[test]
    fn set_flags_marks_dirty() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_flags(id, LayerFlags { hidden: true });
        let changes = store.evaluate();
        assert!(
            changes.transforms.contains(&id.idx),
            "flags marks TRANSFORM channel"
        );
    }

    #[test]
    fn bounds_default_is_zero() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        let b = store.bounds(id);
        assert_eq!(b.width, 0.0);
        assert_eq!(b.height, 0.0);
    }

    #[test]
    fn set_bounds_marks_dirty() {
        use kurbo::Size;

        let mut store = LayerStore::new();
        let id = store.create_layer();
        let _ = store.evaluate();

        store.set_bounds(id, Size::new(320.0, 240.0));
        let changes = store.evaluate();
        assert!(
            changes.bounds.contains(&id.idx),
            "bounds channel should contain the layer"
        );
    }

    #[test]
    fn parent_at_root_is_none() {
        let mut store = LayerStore::new();
        let root = store.create_layer();
        assert_eq!(store.parent_at(root.idx), None);
    }

    #[test]
    fn parent_at_returns_parent_slot() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();
        store.add_child(parent, child);
        assert_eq!(store.parent_at(child.idx), Some(parent.idx));
    }

    #[test]
    fn parent_at_reflects_reparent() {
        let mut store = LayerStore::new();
        let a = store.create_layer();
        let b = store.create_layer();
        let child = store.create_layer();
        store.add_child(a, child);
        assert_eq!(store.parent_at(child.idx), Some(a.idx));

        store.reparent(child, b);
        assert_eq!(store.parent_at(child.idx), Some(b.idx));
    }

    #[test]
    fn parent_at_none_after_remove() {
        let mut store = LayerStore::new();
        let parent = store.create_layer();
        let child = store.create_layer();
        store.add_child(parent, child);
        store.remove_from_parent(child);
        assert_eq!(store.parent_at(child.idx), None);
    }

    #[test]
    fn local_transform_at_default_is_identity() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        assert_eq!(store.local_transform_at(id.idx), Transform3d::IDENTITY);
    }

    #[test]
    fn local_transform_at_returns_set_value() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        let xf = Transform3d::from_translation(7.0, 3.0, 0.0);
        store.set_transform(id, xf);
        assert_eq!(store.local_transform_at(id.idx), xf);
    }

    #[test]
    fn local_opacity_at_default_is_one() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        assert!((store.local_opacity_at(id.idx) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn local_opacity_at_returns_set_value() {
        let mut store = LayerStore::new();
        let id = store.create_layer();
        store.set_opacity(id, 0.42);
        assert!((store.local_opacity_at(id.idx) - 0.42).abs() < f32::EPSILON);
    }
}
