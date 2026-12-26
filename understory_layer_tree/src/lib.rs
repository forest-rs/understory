// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

// cargo rdme --workspace-project=understory_layer_tree --heading-base-level=0

//! Retained compositing layers with incremental updates.
//!
//! A `LayerStore` keeps an ordered forest of layers. Each layer can carry a
//! `SurfaceId` that identifies content owned by the caller. A group can move,
//! fade, clip, or hide its descendants without replacing their surfaces.
//! The caller supplies the content, chooses when to evaluate, and applies
//! changes to a renderer or native compositor.
//!
//! # Choosing layers
//!
//! The host creates layers explicitly. It can group many widgets into one
//! recorded scene, keep a scrolling branch on its own layer, or attach
//! external content. A layer with no surface can still move or clip a
//! subtree. The tree stores only the surface token. The host chooses how
//! to record, cache and render the drawing commands behind that token.
//!
//! # Fading a group
//!
//! A change to a group's opacity affects its descendants. The surface
//! attached to each child stays the same, so the presenter can reuse it.
//!
//! ```
//! use understory_layer_tree::layer::{LayerStore, SurfaceIds};
//!
//! let mut layers = LayerStore::new();
//! let mut surfaces = SurfaceIds::new();
//! let group = layers.create_layer();
//! let label = layers.create_layer();
//! layers.add_child(group, label);
//! let surface = surfaces.create();
//! layers.set_content(label, Some(surface));
//! layers.set_opacity(label, 0.5);
//! let initial = layers.evaluate();
//! assert_eq!(initial.added.len(), 2);
//!
//! layers.set_opacity(group, 0.5);
//! let changes = layers.evaluate();
//! assert_eq!(layers.effective_opacity(label), 0.25);
//! assert!(changes.opacities.contains(&label.index()));
//! assert!(changes.content.is_empty());
//! assert_eq!(layers.content(label), Some(surface));
//! ```
//!
//! # Identity and evaluation
//!
//! - Keep generation-checked `LayerId` handles between evaluations. A
//!   `SurfaceId` can outlive its layer and move to another layer.
//! - Apply each `FrameChanges` against the store that produced it before
//!   mutating the tree again. Its indices refer to reusable storage slots.
//! - Evaluate before hit testing so inherited transforms, visibility, and
//!   sibling order reflect the latest edits.
//!
//! # Applying a frame
//!
//! Use `evaluate_into` to reuse a change buffer. Retire removed slots
//! before realizing additions, since a replacement may reuse the same slot.
//! Layers born and destroyed between evaluations are omitted. For live
//! layers, apply updated properties and reconcile sibling order when
//! `topology_changed` is set. Surface lifetime stays under host control.
//!
//! Inherited edits visit the union of affected subtrees. A sibling move
//! refreshes traversal under its parent. Creating, destroying or reparenting
//! layers rebuilds the full traversal at the next evaluation.
//!
//! This crate uses `no_std` with `alloc`. The default `libm` feature supplies
//! math support. Applications using the standard library can enable `std`
//! with default features disabled.

#![no_std]

extern crate alloc;

mod dirty;
pub mod layer;
pub mod transform;
