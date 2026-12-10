// Copyright 2025 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

// After you edit the crate's doc comment, run this command, then check README.md for any missing links
// cargo rdme --workspace-project=understory_view2d --heading-base-level=0

//! Understory View 2D: headless 1D and 2D viewport primitives.
//!
//! This crate provides small, headless models of world-space views where the
//! view extents are typically expressed in device pixels. It focuses on:
//! - Camera / viewport state (pan + zoom).
//! - Coordinate conversion between world and view/device (pixel) space.
//! - View fitting and centering/alignment helpers.
//! - Simple zoom / pan constraints with finite-state input hardening.
//!
//! It does **not** own any scene graph, input event model, rendering backend,
//! or physical-unit policy. Callers are expected to:
//! - Maintain their own scene or display tree.
//! - Use [`Viewport2D`] / [`Viewport1D`] to derive transforms and
//!   visible-region bounds.
//! - Wire input events (for example, from `ui-events`) into pan/zoom
//!   operations at a higher layer.
//! - Optionally combine `world_units_per_pixel` helpers with display DPI and
//!   external unit libraries (for example `joto_constants`) to reason about
//!   physical sizes.
//!
//! ## Boundary and invariants
//!
//! `understory_view2d` owns finite viewport state and coordinate transforms.
//! It deliberately leaves input gestures, scene storage, hit testing, and
//! rendering to higher-level crates.
//!
//! Mutating APIs keep the viewport state finite:
//! - View spans and view rectangles must be finite with non-negative extent.
//!   Invalid constructor inputs fall back to empty extents, while invalid
//!   setter inputs are ignored.
//! - World ranges and world rectangles used for bounds or fitting must be
//!   finite and non-empty. Invalid bounds or fit targets are ignored.
//! - Zoom values must be finite and at least [`f64::MIN_POSITIVE`]. Zoom limit
//!   ranges are normalized, and invalid zoom inputs are ignored.
//! - Non-finite pan deltas, zoom anchors, and center targets are ignored.
//! - Camera changes that would produce non-finite transforms or a
//!   non-finite visible world extent leave the previous camera in place.
//!
//! The crate itself is `#![no_std]`. The default `std` feature forwards to
//! Kurbo for ordinary examples, tests, and documentation builds; `no_std`
//! users should disable default features and enable `libm` when they need
//! Kurbo's libm-backed floating point helpers.
//!
//! ## Minimal 2D example
//!
//! ```rust
//! use kurbo::{Point, Rect, Vec2};
//! use understory_view2d::Viewport2D;
//!
//! // Device/view rect: 800x600 window.
//! let view_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
//! let mut view = Viewport2D::new(view_rect);
//!
//! // Optional world bounds for fitting/clamping.
//! view.set_world_bounds(Some(Rect::new(-100.0, -100.0, 100.0, 100.0)));
//! view.fit_world();
//!
//! // Convert a device-space point into world space (for hit testing, etc.).
//! let device_pt = Point::new(400.0, 300.0);
//! let world_pt = view.view_to_world_point(device_pt);
//!
//! // Convert a pointer drag before moving an object stored in world space.
//! let device_delta = Vec2::new(40.0, -20.0);
//! let world_delta = view.view_to_world_vec(device_delta);
//! assert!((view.world_to_view_vec(world_delta) - device_delta).hypot() < 1e-9);
//! ```
//!
//! ## Minimal 1D example (timeline/axis)
//!
//! ```rust
//! use understory_view2d::Viewport1D;
//!
//! // 0..800 view span in pixels.
//! let span = 0.0..800.0;
//! let mut view = Viewport1D::new(span);
//!
//! // World bounds in "time" units.
//! view.set_world_bounds(Some(0.0..120.0));
//! view.fit_world();
//!
//! // Convert a device-space X coordinate into world-space time.
//! let device_x = 400.0;
//! let world_t = view.view_to_world_x(device_x);
//!
//! // Leave 20 view units on the left and 60 on the right when framing a clip.
//! view.fit_range_with_insets(10.0..100.0, 20.0, 60.0);
//! assert_eq!(view.world_to_view_x(10.0), 20.0);
//! assert_eq!(view.world_to_view_x(100.0), 740.0);
//! ```
//!
//! ## Framing a selection
//!
//! Use view-space insets to leave a margin around the selection and reserve
//! room for an inspector at the right edge of the view.
//!
//! ```rust
//! use kurbo::{Insets, Rect};
//! use understory_view2d::Viewport2D;
//!
//! let mut view = Viewport2D::new(Rect::new(0.0, 0.0, 800.0, 600.0));
//! let selection = Rect::new(-10.0, -10.0, 10.0, 10.0);
//! view.fit_rect_with_insets(selection, Insets::new(24.0, 24.0, 240.0, 24.0));
//! assert_eq!(view.world_to_view_rect(selection).center().x, 292.0);
//! ```
//!
//! ## Restoring a camera
//!
//! Save a pose to keep a world-space center and zoom across viewport sizes.
//!
//! ```rust
//! use kurbo::{Point, Rect};
//! use understory_view2d::Viewport2D;
//!
//! let mut editor = Viewport2D::new(Rect::new(0.0, 0.0, 800.0, 600.0));
//! editor.set_zoom(4.0);
//! editor.center_on(Point::new(120.0, 80.0));
//! let bookmark = editor.pose();
//!
//! let mut second_view = Viewport2D::new(Rect::new(30.0, 50.0, 430.0, 350.0));
//! second_view.set_pose(bookmark);
//! assert_eq!(second_view.pose(), bookmark);
//! ```
//!
//! ## Design notes
//!
//! - Cameras are axis-aligned with a **uniform** zoom factor.
//! - Panning operates in view space; zooming is expressed as a scalar.
//! - Rotation is intentionally left out of the initial design and can be added
//!   later without changing the responsibility boundary of this crate.
//! - Controllers that interpret `ui-events` and more complex behaviors such
//!   as inertia are expected to live in higher-level crates built on top of
//!   this one.
//!
//! ## Panning near content edges
//!
//! A viewport with world bounds can keep a minimum part of the content visible.
//! Use the applied pan to find the movement still available to a parent view.
//!
//! ```rust
//! use kurbo::{Rect, Vec2};
//! use understory_view2d::Viewport2D;
//!
//! let mut view = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 80.0));
//! view.set_world_bounds(Some(Rect::new(0.0, 0.0, 50.0, 40.0)));
//! view.set_min_visible_extent(10.0);
//! let requested = Vec2::new(120.0, 0.0);
//! let applied = view.pan_by_view_with_feedback(requested);
//! assert_eq!(requested - applied, Vec2::new(30.0, 0.0));
//! ```
//!
//! ## Culling example
//!
//! `Viewport2D` can be used to compute a visible world rectangle for culling.
//! For example, given a list of world-space rectangles, you can retain only
//! those that intersect the current view:
//!
//! ```rust
//! use kurbo::Rect;
//! use understory_view2d::Viewport2D;
//!
//! let view_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
//! let view = Viewport2D::new(view_rect);
//!
//! let visible_world = view.visible_world_rect();
//! let world_items: &[Rect] = &[
//!     Rect::new(-10.0, -10.0, 10.0, 10.0),
//!     Rect::new(1_000.0, 1_000.0, 1_100.0, 1_100.0),
//! ];
//!
//! let visible_items: Vec<Rect> = world_items
//!     .iter()
//!     .copied()
//!     .filter(|r| r.intersect(visible_world).area() > 0.0)
//!     .collect();
//! assert!(!visible_items.is_empty());
//! ```
//!
//! Retained views can use [`Viewport2D::snapshot`] to compare the mapping and
//! visible world rectangle independently. If a view moves within a window
//! without changing the region it shows, screen positions need updating and
//! the current culling results still apply.
//!

#![no_std]

mod modes;
mod validation;
mod viewport1d;
mod viewport2d;

pub use modes::{ClampMode, FitMode};
pub use viewport1d::{Viewport1D, Viewport1DDebugInfo, Viewport1DPose, Viewport1DSnapshot};
pub use viewport2d::{Viewport2D, Viewport2DDebugInfo, Viewport2DPose, Viewport2DSnapshot};
