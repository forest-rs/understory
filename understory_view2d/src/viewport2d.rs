// Copyright 2025 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use kurbo::{Affine, Insets, Point, Rect, Vec2};

use crate::modes::{ClampMode, FitMode, shift_to_overlap};
use crate::validation::{
    nice_grid_spacing, normalize_zoom_limits, point_is_finite, sanitize_zoom_value, vec2_is_finite,
    view_rect_is_valid, world_rect_is_valid,
};

/// 2D viewport over a world-space plane.
///
/// `Viewport2D` tracks a rectangular region in device/view space and a
/// uniform pan+zoom transform mapping world coordinates into that region.
/// It can be used to:
/// - Convert points and rectangles between world and view coordinates.
/// - Pan and zoom around a chosen anchor point.
/// - Fit the entire world bounds (or a sub-rect) into the view.
#[derive(Clone, Debug)]
pub struct Viewport2D {
    view_rect: Rect,
    world_bounds: Option<Rect>,
    zoom: f64,
    pan: Vec2,
    min_zoom: f64,
    max_zoom: f64,
    clamp_mode: ClampMode,
    min_visible_extent: f64,
    fit_mode: FitMode,
    world_to_view: Affine,
    view_to_world: Affine,
}

impl Viewport2D {
    /// Creates a new viewport covering `view_rect` with default zoom and clamping.
    ///
    /// - Initial zoom is `1.0`.
    /// - Initial pan is zero (world origin maps to the view rect origin).
    /// - Zoom is clamped to the range `[1e-3, 1e3]` by default.
    /// - Non-finite or negative-size view rects are treated as an empty rect at
    ///   the origin.
    #[must_use]
    pub fn new(view_rect: Rect) -> Self {
        let view_rect = if view_rect_is_valid(view_rect) {
            view_rect
        } else {
            Rect::new(0.0, 0.0, 0.0, 0.0)
        };
        let origin = view_rect.origin().to_vec2();
        Self {
            view_rect,
            world_bounds: None,
            zoom: 1.0,
            pan: Vec2::ZERO,
            min_zoom: 1e-3,
            max_zoom: 1e3,
            clamp_mode: ClampMode::default(),
            min_visible_extent: 0.0,
            fit_mode: FitMode::default(),
            world_to_view: Affine::translate(origin),
            view_to_world: Affine::translate(-origin),
        }
    }

    /// Returns the current view rectangle in device coordinates.
    #[must_use]
    pub fn view_rect(&self) -> Rect {
        self.view_rect
    }

    /// Sets the view rectangle in device coordinates.
    ///
    /// Zoom is preserved and world bounds may adjust the pan. Invalid
    /// rectangles and changes that produce an unrepresentable mapping are
    /// ignored.
    pub fn set_view_rect(&mut self, rect: Rect) {
        if !view_rect_is_valid(rect) {
            return;
        }
        if self.view_rect != rect && self.update_mapping(rect, self.zoom, self.pan) {
            self.clamp_to_bounds();
        }
    }

    /// Sets optional world bounds used for clamping and view fitting.
    ///
    /// Non-finite or empty bounds are ignored. Pass `None` to clear existing
    /// bounds.
    pub fn set_world_bounds(&mut self, bounds: Option<Rect>) {
        if let Some(bounds) = bounds
            && !world_rect_is_valid(bounds)
        {
            return;
        }
        if self.world_bounds == bounds {
            return;
        }
        self.world_bounds = bounds;
        self.clamp_to_bounds();
    }

    /// Returns the current world bounds, if any.
    #[must_use]
    pub fn world_bounds(&self) -> Option<Rect> {
        self.world_bounds
    }

    /// Returns the current uniform zoom factor.
    #[must_use]
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// Returns the minimum allowed zoom factor.
    #[must_use]
    pub fn min_zoom(&self) -> f64 {
        self.min_zoom
    }

    /// Returns the maximum allowed zoom factor.
    #[must_use]
    pub fn max_zoom(&self) -> f64 {
        self.max_zoom
    }

    /// Returns the configured zoom limits as `(min_zoom, max_zoom)`.
    #[must_use]
    pub fn zoom_limits(&self) -> (f64, f64) {
        (self.min_zoom, self.max_zoom)
    }

    /// Sets the minimum and maximum zoom factors.
    ///
    /// The provided range is normalized so that `min_zoom <= max_zoom`. The
    /// current zoom is clamped into the new range. Non-finite, zero, negative,
    /// or subnormal limits are ignored. Limits that require an
    /// unrepresentable mapping leave the previous limits and zoom in place.
    pub fn set_zoom_limits(&mut self, min_zoom: f64, max_zoom: f64) {
        let (min_zoom, max_zoom) =
            normalize_zoom_limits(min_zoom, max_zoom, self.min_zoom, self.max_zoom);
        let zoom = self.zoom.clamp(min_zoom, max_zoom);
        if zoom != self.zoom {
            if !self.update_mapping(self.view_rect, zoom, self.pan) {
                return;
            }
            self.clamp_to_bounds();
        }
        self.min_zoom = min_zoom;
        self.max_zoom = max_zoom;
    }

    /// Sets the clamp mode for panning relative to world bounds.
    pub fn set_clamp_mode(&mut self, mode: ClampMode) {
        if self.clamp_mode != mode {
            self.clamp_mode = mode;
            self.clamp_to_bounds();
        }
    }

    /// Returns the current clamp mode.
    #[must_use]
    pub fn clamp_mode(&self) -> ClampMode {
        self.clamp_mode
    }

    /// Returns the configured minimum visible extent along each axis in view units.
    #[must_use]
    pub fn min_visible_extent(&self) -> f64 {
        self.min_visible_extent
    }

    /// Sets the minimum overlap with world bounds along each axis, in view units.
    ///
    /// Applies when [`ClampMode::KeepSomeVisible`] is active. The effective
    /// minimum along an axis is limited by the view and the bounds. A zero
    /// extent allows the view to touch the bounds. Negative and non-finite
    /// inputs are ignored.
    pub fn set_min_visible_extent(&mut self, extent: f64) {
        if extent.is_finite() && extent >= 0.0 && self.min_visible_extent != extent {
            self.min_visible_extent = extent;
            self.clamp_to_bounds();
        }
    }

    /// Sets how fitted content should be positioned inside the view rect.
    pub fn set_fit_mode(&mut self, mode: FitMode) {
        self.fit_mode = mode;
    }

    /// Returns the current fit mode.
    #[must_use]
    pub fn fit_mode(&self) -> FitMode {
        self.fit_mode
    }

    /// Sets the zoom factor, clamping it into the configured zoom range.
    ///
    /// Non-finite, zero, negative, or subnormal zoom values are ignored.
    pub fn set_zoom(&mut self, zoom: f64) {
        let Some(zoom) = sanitize_zoom_value(zoom) else {
            return;
        };
        let clamped = zoom.clamp(self.min_zoom, self.max_zoom);
        if self.zoom != clamped && self.update_mapping(self.view_rect, clamped, self.pan) {
            self.clamp_to_bounds();
        }
    }

    /// Pans the view by a delta in view/device space.
    ///
    /// This adjusts the pan offset and then applies clamping relative to world
    /// bounds if configured. Non-finite deltas are ignored.
    pub fn pan_by_view(&mut self, delta: Vec2) {
        let _ = self.pan_by_view_with_feedback(delta);
    }

    /// Pans by a view-space delta and returns the applied delta in view units.
    ///
    /// The returned displacement includes the effect of world bounds. A
    /// nested gesture handler can pass the difference between the requested
    /// and applied deltas to another view. Non-finite requests return zero.
    #[must_use]
    pub fn pan_by_view_with_feedback(&mut self, delta: Vec2) -> Vec2 {
        if delta == Vec2::ZERO || !vec2_is_finite(delta) {
            return Vec2::ZERO;
        }
        let previous = self.pan;
        if self.update_mapping(self.view_rect, self.zoom, previous + delta) {
            self.clamp_to_bounds();
        }
        self.pan - previous
    }

    /// Zooms around a given anchor point in view/device coordinates.
    ///
    /// The anchor point remains fixed in view space as much as possible under
    /// the new zoom level. Non-finite anchors or factors are ignored.
    pub fn zoom_about_view_point(&mut self, anchor_view: Point, factor: f64) {
        if !point_is_finite(anchor_view) || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old_zoom = self.zoom;
        let new_zoom = (old_zoom * factor).clamp(self.min_zoom, self.max_zoom);
        if new_zoom == old_zoom {
            return;
        }

        let old_world = self.view_to_world_point(anchor_view);
        if !point_is_finite(old_world) {
            return;
        }
        let pan = (anchor_view - self.view_rect.origin()) - old_world.to_vec2() * new_zoom;
        if self.update_mapping(self.view_rect, new_zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Fits the entire world bounds into the view, preserving aspect ratio.
    ///
    /// If no world bounds are set, this is a no-op.
    pub fn fit_world(&mut self) {
        if let Some(bounds) = self.world_bounds {
            self.fit_rect(bounds);
        }
    }

    /// Fits the given world-space rectangle into the view, preserving aspect ratio.
    ///
    /// Non-finite or empty rectangles are ignored.
    pub fn fit_rect(&mut self, rect: Rect) {
        self.fit_rect_with_insets(rect, Insets::ZERO);
    }

    /// Fits a world-space rectangle inside the view with margins in view units.
    ///
    /// The aspect ratio is preserved. [`FitMode`] positions the result within
    /// the inset view rectangle, subject to zoom limits and world clamping.
    /// The viewport retains its full extent for drawing and hit testing.
    ///
    /// Empty or non-finite world rectangles, negative or non-finite insets,
    /// and insets that leave no usable view area are ignored.
    pub fn fit_rect_with_insets(&mut self, rect: Rect, insets: Insets) {
        if !world_rect_is_valid(rect) || !insets.is_finite() || !insets.are_nonnegative() {
            return;
        }
        let fit_view = self.view_rect - insets;
        if !world_rect_is_valid(fit_view) {
            return;
        }
        let view_size = fit_view.size();

        let sx = view_size.width / rect.width().max(f64::MIN_POSITIVE);
        let sy = view_size.height / rect.height().max(f64::MIN_POSITIVE);
        let target_zoom = sx.min(sy);

        let zoom = target_zoom.clamp(self.min_zoom, self.max_zoom);
        let view_origin = self.view_rect.origin().to_vec2();
        let pan = match self.fit_mode {
            FitMode::Center => {
                let view_center = fit_view.center().to_vec2();
                let world_center = rect.center().to_vec2();
                view_center - view_origin - world_center * zoom
            }
            FitMode::AlignMin => {
                let world_min = rect.origin().to_vec2();
                fit_view.origin().to_vec2() - view_origin - world_min * zoom
            }
        };
        if self.update_mapping(self.view_rect, zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Centers the view on the given world-space point.
    ///
    /// Non-finite points are ignored.
    pub fn center_on(&mut self, world_pt: Point) {
        self.set_pose(Viewport2DPose {
            center: world_pt,
            zoom: self.zoom,
        });
    }

    /// Returns the current world-space center and zoom.
    #[must_use]
    pub fn pose(&self) -> Viewport2DPose {
        let visible = self.visible_world_rect();
        Viewport2DPose {
            center: Point::new(
                visible.x0.midpoint(visible.x1),
                visible.y0.midpoint(visible.y1),
            ),
            zoom: self.zoom,
        }
    }

    /// Sets the zoom and centers the viewport on the given world point together.
    ///
    /// The zoom is limited by the configured zoom range and world bounds may
    /// adjust the resulting center. Invalid or unrepresentable poses leave
    /// the previous mapping in place.
    pub fn set_pose(&mut self, pose: Viewport2DPose) {
        let Some(zoom) = sanitize_zoom_value(pose.zoom) else {
            return;
        };
        if !point_is_finite(pose.center) {
            return;
        }
        let zoom = zoom.clamp(self.min_zoom, self.max_zoom);
        let half_size = self.view_rect.size().to_vec2() * 0.5;
        let pan = half_size - pose.center.to_vec2() * zoom;
        if self.update_mapping(self.view_rect, zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Returns the visible world-space rectangle.
    #[must_use]
    pub fn visible_world_rect(&self) -> Rect {
        self.view_to_world_rect(self.view_rect)
    }

    /// Converts a world-space point into view/device coordinates.
    #[must_use]
    pub fn world_to_view_point(&self, pt: Point) -> Point {
        self.world_to_view * pt
    }

    /// Converts a view/device-space point into world coordinates.
    #[must_use]
    pub fn view_to_world_point(&self, pt: Point) -> Point {
        self.view_to_world * pt
    }

    /// Converts a world-space displacement into view units using the current zoom.
    ///
    /// The viewport origin and pan affect positions. Displacements use only scale.
    #[must_use]
    pub fn world_to_view_vec(&self, delta: Vec2) -> Vec2 {
        delta * self.zoom
    }

    /// Converts a view-space displacement into world units using the current zoom.
    ///
    /// Use this for pointer deltas when dragging an object stored in world space.
    #[must_use]
    pub fn view_to_world_vec(&self, delta: Vec2) -> Vec2 {
        delta * self.world_units_per_pixel()
    }

    /// Converts a world-space rectangle into view/device coordinates.
    #[must_use]
    pub fn world_to_view_rect(&self, rect: Rect) -> Rect {
        self.world_to_view.transform_rect_bbox(rect)
    }

    /// Converts a view/device-space rectangle into world coordinates.
    #[must_use]
    pub fn view_to_world_rect(&self, rect: Rect) -> Rect {
        self.view_to_world.transform_rect_bbox(rect)
    }

    /// Returns the current world-units-per-pixel ratio at the view center.
    ///
    /// This is `1.0 / zoom` for the axis-aligned, uniform zoom model used
    /// by this crate and can be used to choose grid spacing or stroke
    /// thickness in world units.
    #[must_use]
    pub fn world_units_per_pixel(&self) -> f64 {
        1.0 / self.zoom
    }

    /// Returns the current world-units-per-pixel ratio along the X axis.
    ///
    /// For the uniform zoom model used by this crate, this is identical
    /// to [`Viewport2D::world_units_per_pixel`].
    #[must_use]
    pub fn world_units_per_pixel_x(&self) -> f64 {
        self.world_units_per_pixel()
    }

    /// Returns the current world-units-per-pixel ratio along the Y axis.
    ///
    /// For the uniform zoom model used by this crate, this is identical
    /// to [`Viewport2D::world_units_per_pixel`].
    #[must_use]
    pub fn world_units_per_pixel_y(&self) -> f64 {
        self.world_units_per_pixel()
    }

    /// Suggests a "nice" grid spacing in world units for the current zoom.
    ///
    /// The returned value is chosen so that grid lines appear roughly tens of
    /// pixels apart (using a 1-2-5 ladder), with finite `base` values treated
    /// as a lower bound on the spacing in world units.
    #[must_use]
    pub fn suggest_grid_spacing(&self, base: f64) -> f64 {
        nice_grid_spacing(self.world_units_per_pixel_x(), base)
    }

    /// Captures the current coordinate transforms and visible world rectangle.
    ///
    /// Compare the transforms to detect changes to coordinate conversion and
    /// compare the visible world rectangle to detect changes to culling. For
    /// example, moving the view within a window can change its transforms
    /// while leaving the same world region visible.
    #[must_use]
    pub fn snapshot(&self) -> Viewport2DSnapshot {
        Viewport2DSnapshot {
            world_to_view: self.world_to_view,
            view_to_world: self.view_to_world,
            visible_world_rect: self.visible_world_rect(),
        }
    }

    /// Snapshot of the current viewport state for debugging and inspection.
    #[must_use]
    pub fn debug_info(&self) -> Viewport2DDebugInfo {
        Viewport2DDebugInfo {
            view_rect: self.view_rect,
            world_bounds: self.world_bounds,
            visible_world_rect: self.visible_world_rect(),
            zoom: self.zoom,
            pan: self.pan,
            min_zoom: self.min_zoom,
            max_zoom: self.max_zoom,
            clamp_mode: self.clamp_mode,
            fit_mode: self.fit_mode,
        }
    }

    fn update_mapping(&mut self, view_rect: Rect, zoom: f64, pan: Vec2) -> bool {
        let offset = view_rect.origin().to_vec2() + pan;
        let world_to_view = Affine::new([zoom, 0.0, 0.0, zoom, offset.x, offset.y]);
        // Inverting uniform scaling directly avoids squaring the zoom.
        let inverse_zoom = zoom.recip();
        let view_to_world = Affine::new([
            inverse_zoom,
            0.0,
            0.0,
            inverse_zoom,
            -offset.x / zoom,
            -offset.y / zoom,
        ]);
        if !world_to_view.is_finite()
            || !view_to_world.is_finite()
            || !view_rect_is_valid(view_to_world.transform_rect_bbox(view_rect))
        {
            return false;
        }
        self.view_rect = view_rect;
        self.zoom = zoom;
        self.pan = pan;
        self.world_to_view = world_to_view;
        self.view_to_world = view_to_world;
        true
    }

    fn clamp_to_bounds(&mut self) {
        if self.clamp_mode == ClampMode::None {
            return;
        }
        let bounds = match self.world_bounds {
            Some(b) if b.width() > 0.0 && b.height() > 0.0 => b,
            _ => return,
        };

        // Current visible world rect; we will adjust pan to keep at least some
        // overlap with `bounds`.
        let visible = self.visible_world_rect();
        if !world_rect_is_valid(visible) {
            return;
        }

        let minimum = self.min_visible_extent / self.zoom;
        let shift = Vec2::new(
            shift_to_overlap(visible.x0..visible.x1, bounds.x0..bounds.x1, minimum),
            shift_to_overlap(visible.y0..visible.y1, bounds.y0..bounds.y1, minimum),
        );
        if shift != Vec2::ZERO {
            // Moving the visible world region shifts the rendered content in the opposite direction.
            let pan = self.pan - self.world_to_view_vec(shift);
            self.update_mapping(self.view_rect, self.zoom, pan);
        }
    }
}

/// A restorable camera position for a [`Viewport2D`].
///
/// A pose can be saved and applied to a viewport with a different view
/// rectangle. Its center refers to world coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport2DPose {
    /// World point at the center of the view.
    pub center: Point,
    /// Uniform view units per world unit.
    pub zoom: f64,
}

/// The effective mapping and visible world region of a [`Viewport2D`].
///
/// Snapshots compare the current results of the viewport, including across
/// different viewport instances. Configuration such as zoom limits affects a
/// snapshot only when it changes the transforms or visible region.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport2DSnapshot {
    /// Transforms world positions into view positions.
    pub world_to_view: Affine,
    /// Transforms view positions into world positions.
    pub view_to_world: Affine,
    /// World-space rectangle visible through the view.
    pub visible_world_rect: Rect,
}

/// Debug snapshot of a [`Viewport2D`] state.
#[derive(Clone, Copy, Debug)]
pub struct Viewport2DDebugInfo {
    /// Current view rectangle in device coordinates.
    pub view_rect: Rect,
    /// Optional world bounds for clamping and fitting.
    pub world_bounds: Option<Rect>,
    /// World-space rectangle currently visible through the view.
    pub visible_world_rect: Rect,
    /// Current uniform zoom factor.
    pub zoom: f64,
    /// Current pan offset in view coordinates.
    pub pan: Vec2,
    /// Minimum zoom factor.
    pub min_zoom: f64,
    /// Maximum zoom factor.
    pub max_zoom: f64,
    /// Clamp mode for panning relative to bounds.
    pub clamp_mode: ClampMode,
    /// Fit mode used by [`Viewport2D::fit_world`] / [`Viewport2D::fit_rect`].
    pub fit_mode: FitMode,
}

#[cfg(test)]
mod tests {
    use kurbo::{Insets, Point, Rect, Vec2};

    use super::{ClampMode, FitMode, Viewport2D, Viewport2DPose};

    #[test]
    fn basic_world_view_roundtrip() {
        let view_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
        let vp = Viewport2D::new(view_rect);

        let world_pt = Point::new(10.0, -5.0);
        let view_pt = vp.world_to_view_point(world_pt);
        let world_back = vp.view_to_world_point(view_pt);
        assert!((world_back.x - world_pt.x).abs() < 1e-9);
        assert!((world_back.y - world_pt.y).abs() < 1e-9);
    }

    #[test]
    fn extreme_representable_zooms_keep_an_invertible_mapping() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));
        vp.set_zoom_limits(1e-210, 1e210);
        let world = Point::new(2.0, 3.0);

        for zoom in [1e-200, 2e-200, 1e200] {
            vp.set_zoom(zoom);
            assert_eq!(vp.zoom(), zoom);
            let view = vp.world_to_view_point(world);
            assert!((vp.view_to_world_point(view) - world).hypot() < 1e-12);
            let visible = vp.visible_world_rect();
            assert!(visible.width().is_finite() && visible.width() > 0.0);
        }
    }

    #[test]
    fn unrepresentable_camera_updates_leave_state_unchanged() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));
        let before = vp.snapshot();
        let limits = vp.zoom_limits();

        vp.set_zoom_limits(1e-307, 1e-307);
        assert_eq!(vp.zoom_limits(), limits);
        assert_eq!(vp.snapshot(), before);

        let half_max = f64::MAX * 0.75;
        vp.pan_by_view(Vec2::new(half_max, 0.0));
        let panned = vp.snapshot();
        assert_ne!(panned, before);
        vp.set_view_rect(Rect::new(half_max, 0.0, half_max, 100.0));
        assert_eq!(vp.snapshot(), panned);
        assert_eq!(vp.view_rect(), Rect::new(0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn vector_conversion_scales_without_translation() {
        let mut vp = Viewport2D::new(Rect::new(100.0, 200.0, 900.0, 800.0));
        vp.set_zoom(4.0);
        vp.pan_by_view(Vec2::new(-30.0, 60.0));

        let world_delta = Vec2::new(3.0, -2.0);
        let view_delta = Vec2::new(12.0, -8.0);
        assert_eq!(vp.world_to_view_vec(world_delta), view_delta);
        assert_eq!(vp.view_to_world_vec(view_delta), world_delta);
        let world_start = Point::new(-20.0, 10.0);
        assert_eq!(
            vp.world_to_view_point(world_start + world_delta) - vp.world_to_view_point(world_start),
            view_delta,
        );
    }

    #[test]
    fn snapshot_distinguishes_mapping_from_visible_region_changes() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 400.0, 240.0));
        vp.set_zoom(2.0);
        vp.pan_by_view(Vec2::new(10.0, -20.0));
        let original = vp.snapshot();

        vp.set_fit_mode(FitMode::AlignMin);
        vp.set_zoom_limits(0.5, 4.0);
        assert_eq!(vp.snapshot(), original);

        vp.set_view_rect(Rect::new(100.0, 50.0, 500.0, 290.0));
        let moved = vp.snapshot();
        assert_ne!(moved.world_to_view, original.world_to_view);
        assert_ne!(moved.view_to_world, original.view_to_world);
        assert_eq!(moved.visible_world_rect, original.visible_world_rect);
        let world_point = Point::new(14.0, -3.0);
        let view_point = moved.world_to_view * world_point;
        assert_eq!(view_point, vp.world_to_view_point(world_point));
        assert_eq!(moved.view_to_world * view_point, world_point);

        vp.set_view_rect(Rect::new(100.0, 50.0, 600.0, 390.0));
        let resized = vp.snapshot();
        assert_eq!(resized.world_to_view, moved.world_to_view);
        assert_eq!(resized.view_to_world, moved.view_to_world);
        assert_ne!(resized.visible_world_rect, moved.visible_world_rect);
    }

    #[test]
    fn zoom_about_anchor_keeps_anchor_fixed() {
        let view_rect = Rect::new(0.0, 0.0, 800.0, 600.0);
        let mut vp = Viewport2D::new(view_rect);

        // Choose an anchor at the center of the view.
        let anchor_view = view_rect.center();
        let world_at_anchor_before = vp.view_to_world_point(anchor_view);

        vp.zoom_about_view_point(anchor_view, 2.0);
        let world_at_anchor_after = vp.view_to_world_point(anchor_view);

        assert!((world_at_anchor_after.x - world_at_anchor_before.x).abs() < 1e-9);
        assert!((world_at_anchor_after.y - world_at_anchor_before.y).abs() < 1e-9);
    }

    #[test]
    fn pose_restores_center_and_zoom_in_a_different_view_rectangle() {
        let mut source = Viewport2D::new(Rect::new(10.0, 20.0, 210.0, 120.0));
        source.set_zoom(4.0);
        source.center_on(Point::new(38.0, -25.0));
        let pose = source.pose();
        assert_eq!(
            pose,
            Viewport2DPose {
                center: Point::new(38.0, -25.0),
                zoom: 4.0
            }
        );

        let rect = Rect::new(300.0, 400.0, 700.0, 800.0);
        let mut target = Viewport2D::new(rect);
        target.set_pose(pose);
        assert_eq!(target.pose(), pose);
        assert_eq!(target.world_to_view_point(pose.center), rect.center());

        target.set_zoom_limits(1.0, 2.0);
        target.set_pose(pose);
        assert_eq!(target.pose(), Viewport2DPose { zoom: 2.0, ..pose });
        target.set_pose(Viewport2DPose {
            center: Point::new(f64::INFINITY, 0.0),
            ..pose
        });
        assert_eq!(target.pose(), Viewport2DPose { zoom: 2.0, ..pose });
    }

    #[test]
    fn fit_world_respects_bounds_and_aspect_ratio() {
        let view_rect = Rect::new(0.0, 0.0, 200.0, 100.0);
        let mut vp = Viewport2D::new(view_rect);

        let world_bounds = Rect::new(-50.0, -25.0, 50.0, 25.0);
        vp.set_world_bounds(Some(world_bounds));
        vp.fit_world();

        let visible = vp.visible_world_rect();
        // The world bounds should be fully visible; allow tiny numeric slack.
        assert!(visible.min_x() <= world_bounds.min_x() + 1e-9);
        assert!(visible.max_x() >= world_bounds.max_x() - 1e-9);
        assert!(visible.min_y() <= world_bounds.min_y() + 1e-9);
        assert!(visible.max_y() >= world_bounds.max_y() - 1e-9);
    }

    #[test]
    fn fit_with_insets_positions_content_inside_an_offset_view() {
        let view_rect = Rect::new(100.0, 200.0, 500.0, 500.0);
        let mut vp = Viewport2D::new(view_rect);
        let selection = Rect::new(10.0, 20.0, 110.0, 120.0);
        let margins = Insets::new(40.0, 20.0, 100.0, 80.0);

        vp.fit_rect_with_insets(selection, margins);
        assert_eq!(vp.zoom(), 2.0);
        assert_eq!(
            vp.world_to_view_rect(selection),
            Rect::new(170.0, 220.0, 370.0, 420.0),
        );

        vp.set_fit_mode(FitMode::AlignMin);
        vp.fit_rect_with_insets(selection, margins);
        assert_eq!(
            vp.world_to_view_rect(selection),
            Rect::new(140.0, 220.0, 340.0, 420.0),
        );
        assert_eq!(vp.view_rect(), view_rect);
    }

    #[test]
    fn unusable_fit_insets_leave_the_camera_unchanged() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 400.0, 300.0));
        vp.pan_by_view(Vec2::new(12.0, 18.0));
        let before = vp.snapshot();
        let selection = Rect::new(10.0, 20.0, 110.0, 120.0);

        for margins in [
            Insets::uniform(-1.0),
            Insets::uniform(f64::NAN),
            Insets::uniform(f64::INFINITY),
            Insets::new(200.0, 0.0, 200.0, 0.0),
            Insets::uniform(300.0),
        ] {
            vp.fit_rect_with_insets(selection, margins);
            assert_eq!(vp.snapshot(), before);
        }
    }

    #[test]
    fn fit_mode_align_min_aligns_world_min_to_view_origin() {
        let view_rect = Rect::new(0.0, 0.0, 200.0, 100.0);
        let mut vp = Viewport2D::new(view_rect);
        vp.set_fit_mode(FitMode::AlignMin);

        let world_bounds = Rect::new(-50.0, -20.0, 150.0, 80.0);
        vp.set_world_bounds(Some(world_bounds));
        vp.fit_world();

        // World min corner should map close to the view origin.
        let view_origin_world = vp.world_to_view_point(world_bounds.origin());
        let origin = view_rect.origin();
        assert!((view_origin_world.x - origin.x).abs() < 1e-6);
        assert!((view_origin_world.y - origin.y).abs() < 1e-6);
    }

    #[test]
    fn pan_feedback_reports_each_axis_after_clamping_to_visible_extent() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));
        let bounds = Rect::new(0.0, 0.0, 50.0, 4.0);
        vp.set_world_bounds(Some(bounds));
        vp.set_zoom(2.0);
        vp.set_min_visible_extent(10.0);

        assert_eq!(
            vp.pan_by_view_with_feedback(Vec2::new(1_000.0, 1_000.0)),
            Vec2::new(90.0, 92.0),
        );
        assert_eq!(
            vp.visible_world_rect().intersect(bounds),
            Rect::new(0.0, 0.0, 5.0, 4.0),
        );
        assert_eq!(
            vp.pan_by_view_with_feedback(Vec2::new(5.0, 5.0)),
            Vec2::ZERO,
        );
    }

    #[test]
    fn extend_and_fit_preserve_anchor_and_clamp() {
        let view_rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut vp = Viewport2D::new(view_rect);
        vp.set_clamp_mode(ClampMode::KeepSomeVisible);

        let bounds = Rect::new(0.0, 0.0, 50.0, 50.0);
        vp.set_world_bounds(Some(bounds));
        vp.fit_world();

        // Attempt to pan far away; clamping should pull the view back so that
        // the visible rect still overlaps the bounds.
        vp.pan_by_view((1000.0, 1000.0).into());
        let visible = vp.visible_world_rect();

        assert!(visible.max_x() >= bounds.min_x() - 1e-6);
        assert!(visible.max_y() >= bounds.min_y() - 1e-6);
    }

    #[test]
    fn suggest_grid_spacing_and_debug_info_2d() {
        let view_rect = Rect::new(0.0, 0.0, 400.0, 300.0);
        let mut vp = Viewport2D::new(view_rect);

        let base = 0.01;
        let s0 = vp.suggest_grid_spacing(base);
        assert!(s0 >= base);

        // Zoom in: world units per pixel get smaller, so suggested spacing should
        // also get smaller or stay the same.
        vp.set_zoom(10.0);
        let s1 = vp.suggest_grid_spacing(base);
        assert!(s1 <= s0);

        // Zoom out: suggested spacing should grow.
        vp.set_zoom(0.1);
        let s2 = vp.suggest_grid_spacing(base);
        assert!(s2 >= s1);

        let info = vp.debug_info();
        assert_eq!(info.view_rect, view_rect);
        assert_eq!(info.clamp_mode, ClampMode::KeepSomeVisible);
        assert!(info.min_zoom <= info.max_zoom);
    }

    #[test]
    fn invalid_zoom_inputs_are_ignored_in_2d() {
        let view_rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut vp = Viewport2D::new(view_rect);
        let original_visible = vp.visible_world_rect();

        vp.set_zoom_limits(0.0, 0.0);
        assert_eq!(vp.zoom(), 1.0);
        assert!(vp.world_units_per_pixel().is_finite());
        assert_eq!(vp.visible_world_rect(), original_visible);

        vp.set_zoom_limits(f64::NAN, f64::NEG_INFINITY);
        assert_eq!(vp.zoom(), 1.0);
        assert!(vp.world_units_per_pixel().is_finite());

        vp.set_zoom(f64::NAN);
        vp.set_zoom(0.0);
        vp.set_zoom(-2.0);
        vp.set_zoom(f64::MIN_POSITIVE / 2.0);
        assert_eq!(vp.zoom(), 1.0);

        vp.zoom_about_view_point(view_rect.center(), f64::NAN);
        vp.zoom_about_view_point(view_rect.center(), f64::INFINITY);
        vp.zoom_about_view_point(Point::new(f64::NAN, 50.0), 2.0);
        assert_eq!(vp.zoom(), 1.0);
        assert_eq!(vp.visible_world_rect(), original_visible);
    }

    #[test]
    fn invalid_view_inputs_are_ignored_in_2d() {
        let view_rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        let mut vp = Viewport2D::new(view_rect);
        let original_visible = vp.visible_world_rect();

        vp.pan_by_view((f64::NAN, 0.0).into());
        vp.pan_by_view((0.0, f64::INFINITY).into());
        assert_eq!(vp.visible_world_rect(), original_visible);

        vp.set_view_rect(Rect::new(0.0, 0.0, f64::NAN, 100.0));
        vp.set_view_rect(Rect::new(100.0, 0.0, 0.0, 100.0));
        assert_eq!(vp.view_rect(), view_rect);

        let bounds = Rect::new(0.0, 0.0, 50.0, 50.0);
        vp.set_world_bounds(Some(bounds));
        vp.set_world_bounds(Some(Rect::new(50.0, 0.0, 0.0, 50.0)));
        vp.set_world_bounds(Some(Rect::new(0.0, 0.0, f64::INFINITY, 50.0)));
        assert_eq!(vp.world_bounds(), Some(bounds));

        vp.fit_rect(Rect::new(0.0, 0.0, f64::NAN, 10.0));
        vp.center_on(Point::new(f64::NAN, 0.0));
        assert_eq!(vp.visible_world_rect(), original_visible);
    }

    #[test]
    fn invalid_constructor_inputs_fall_back_to_empty_rect() {
        let vp = Viewport2D::new(Rect::new(0.0, 0.0, f64::NAN, 100.0));
        assert_eq!(vp.view_rect(), Rect::new(0.0, 0.0, 0.0, 0.0));

        let vp = Viewport2D::new(Rect::new(100.0, 0.0, 0.0, 100.0));
        assert_eq!(vp.view_rect(), Rect::new(0.0, 0.0, 0.0, 0.0));
    }

    #[test]
    fn grid_spacing_handles_non_finite_base_2d() {
        let vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));

        let spacing = vp.suggest_grid_spacing(f64::INFINITY);
        assert!(spacing.is_finite());
        assert!(spacing > 0.0);

        let spacing = vp.suggest_grid_spacing(f64::NAN);
        assert!(spacing.is_finite());
        assert!(spacing > 0.0);
    }

    #[test]
    fn extreme_fit_inputs_do_not_poison_state_2d() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));
        vp.set_zoom_limits(1e6, 1e6);
        let before = vp.debug_info();

        vp.fit_rect(Rect::new(
            f64::MAX / 2.0,
            f64::MAX / 2.0,
            f64::MAX,
            f64::MAX,
        ));

        let after = vp.debug_info();
        assert_eq!(after.view_rect, before.view_rect);
        assert_eq!(after.world_bounds, before.world_bounds);
        assert_eq!(after.visible_world_rect, before.visible_world_rect);
        assert_eq!(after.zoom, before.zoom);
        assert_eq!(after.pan, before.pan);
        assert_eq!(after.min_zoom, before.min_zoom);
        assert_eq!(after.max_zoom, before.max_zoom);
        assert_eq!(after.clamp_mode, before.clamp_mode);
        assert_eq!(after.fit_mode, before.fit_mode);
    }

    #[test]
    fn zoom_limit_getters_work_in_2d() {
        let mut vp = Viewport2D::new(Rect::new(0.0, 0.0, 100.0, 100.0));
        vp.set_zoom_limits(0.25, 8.0);

        assert_eq!(vp.min_zoom(), 0.25);
        assert_eq!(vp.max_zoom(), 8.0);
        assert_eq!(vp.zoom_limits(), (0.25, 8.0));
    }
}
