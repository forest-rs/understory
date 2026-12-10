// Copyright 2025 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use core::ops::Range;

use kurbo::Point;

use crate::modes::{ClampMode, FitMode, shift_to_overlap};
use crate::validation::{
    nice_grid_spacing, normalize_zoom_limits, sanitize_zoom_value, view_span_is_valid,
    world_range_is_valid,
};

/// 1D viewport over a world-space axis.
///
/// `Viewport1D` tracks a span in view/device coordinates and a uniform pan+zoom
/// transform along a single world axis. It is conventionally used for the
/// horizontal (X) axis in time/timeline views or scroll regions where only the
/// X dimension is zoomed.
#[derive(Clone, Debug)]
pub struct Viewport1D {
    view_span: Range<f64>,
    world_bounds: Option<Range<f64>>,
    zoom: f64,
    pan: f64,
    min_zoom: f64,
    max_zoom: f64,
    clamp_mode: ClampMode,
    min_visible_extent: f64,
    fit_mode: FitMode,
}

impl Viewport1D {
    /// Creates a new 1D viewport over the given view span.
    ///
    /// - `view_span` is expressed in view/device units (typically pixels).
    /// - Initial zoom is `1.0`.
    /// - Initial pan is zero (world origin maps to `view_span.start`).
    /// - Zoom is clamped to the range `[1e-6, 1e6]` by default.
    /// - Non-finite or reversed spans are treated as an empty `0.0..0.0` span.
    #[must_use]
    pub fn new(view_span: Range<f64>) -> Self {
        let view_span = if view_span_is_valid(&view_span) {
            view_span
        } else {
            0.0..0.0
        };
        Self {
            view_span,
            world_bounds: None,
            zoom: 1.0,
            pan: 0.0,
            min_zoom: 1e-6,
            max_zoom: 1e6,
            clamp_mode: ClampMode::default(),
            min_visible_extent: 0.0,
            fit_mode: FitMode::default(),
        }
    }

    /// Returns the current view span in device coordinates.
    #[must_use]
    pub fn view_span(&self) -> Range<f64> {
        self.view_span.clone()
    }

    /// Sets the view span in device coordinates.
    ///
    /// Zoom is preserved and world bounds may adjust the pan. Invalid spans
    /// and changes that produce an unrepresentable mapping are ignored.
    pub fn set_view_span(&mut self, span: Range<f64>) {
        if !view_span_is_valid(&span) {
            return;
        }
        if self.view_span != span && self.update_mapping(span, self.zoom, self.pan) {
            self.clamp_to_bounds();
        }
    }

    /// Sets optional world bounds used for clamping and view fitting.
    ///
    /// Non-finite or empty bounds are ignored. Pass `None` to clear existing
    /// bounds.
    pub fn set_world_bounds(&mut self, bounds: Option<Range<f64>>) {
        if let Some(bounds) = &bounds
            && !world_range_is_valid(bounds)
        {
            return;
        }
        if self.world_bounds_is_eq(&bounds) {
            return;
        }
        self.world_bounds = bounds;
        self.clamp_to_bounds();
    }

    /// Returns the current world bounds, if any.
    #[must_use]
    pub fn world_bounds(&self) -> Option<Range<f64>> {
        self.world_bounds.clone()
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
            if !self.update_mapping(self.view_span.clone(), zoom, self.pan) {
                return;
            }
            self.clamp_to_bounds();
        }
        self.min_zoom = min_zoom;
        self.max_zoom = max_zoom;
    }

    /// Sets the zoom factor, clamping it into the configured zoom range.
    ///
    /// Non-finite, zero, negative, or subnormal zoom values are ignored.
    pub fn set_zoom(&mut self, zoom: f64) {
        let Some(zoom) = sanitize_zoom_value(zoom) else {
            return;
        };
        let clamped = zoom.clamp(self.min_zoom, self.max_zoom);
        if self.zoom != clamped && self.update_mapping(self.view_span.clone(), clamped, self.pan) {
            self.clamp_to_bounds();
        }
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

    /// Returns the configured minimum visible extent in view units.
    #[must_use]
    pub fn min_visible_extent(&self) -> f64 {
        self.min_visible_extent
    }

    /// Sets the minimum overlap with world bounds in view units.
    ///
    /// Applies when [`ClampMode::KeepSomeVisible`] is active. The effective
    /// minimum is limited by the view and the bounds. A zero extent allows the
    /// view to touch the bounds. Negative and non-finite inputs are ignored.
    pub fn set_min_visible_extent(&mut self, extent: f64) {
        if extent.is_finite() && extent >= 0.0 && self.min_visible_extent != extent {
            self.min_visible_extent = extent;
            self.clamp_to_bounds();
        }
    }

    /// Sets how fitted content should be positioned inside the view span.
    pub fn set_fit_mode(&mut self, mode: FitMode) {
        self.fit_mode = mode;
    }

    /// Returns the current fit mode.
    #[must_use]
    pub fn fit_mode(&self) -> FitMode {
        self.fit_mode
    }

    /// Pans the view by a delta in view/device space.
    ///
    /// This adjusts the pan offset and then applies clamping relative to world
    /// bounds if configured. Non-finite deltas are ignored.
    pub fn pan_by_view(&mut self, delta: f64) {
        let _ = self.pan_by_view_with_feedback(delta);
    }

    /// Pans by a view-space delta and returns the applied delta in view units.
    ///
    /// The returned displacement includes the effect of world bounds. A
    /// nested gesture handler can pass the difference between the requested
    /// and applied deltas to another view. Non-finite requests return zero.
    #[must_use]
    pub fn pan_by_view_with_feedback(&mut self, delta: f64) -> f64 {
        if delta == 0.0 || !delta.is_finite() {
            return 0.0;
        }
        let previous = self.pan;
        if self.update_mapping(self.view_span.clone(), self.zoom, previous + delta) {
            self.clamp_to_bounds();
        }
        self.pan - previous
    }

    /// Zooms around a given anchor point in view/device coordinates.
    ///
    /// The anchor point remains fixed in view space as much as possible under
    /// the new zoom level. Non-finite anchors or factors are ignored.
    pub fn zoom_about_view_point(&mut self, anchor_view_x: f64, factor: f64) {
        if !anchor_view_x.is_finite() || !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old_zoom = self.zoom;
        let new_zoom = (old_zoom * factor).clamp(self.min_zoom, self.max_zoom);
        if new_zoom == old_zoom {
            return;
        }

        let old_world = self.view_to_world_x(anchor_view_x);
        if !old_world.is_finite() {
            return;
        }
        let pan = (anchor_view_x - self.view_span.start) - new_zoom * old_world;
        if self.update_mapping(self.view_span.clone(), new_zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Fits the entire world bounds into the view span.
    ///
    /// If no world bounds are set, this is a no-op.
    pub fn fit_world(&mut self) {
        if let Some(bounds) = self.world_bounds.clone() {
            self.fit_range(bounds);
        }
    }

    /// Fits the given world-space range exactly into the view span.
    ///
    /// Non-finite or empty ranges are ignored.
    pub fn fit_range(&mut self, world_range: Range<f64>) {
        self.set_visible_world_range(world_range);
    }

    /// Fits the given world-space range plus symmetric world-space padding into the view span.
    ///
    /// `padding` is interpreted in world units on each side of the range.
    /// Negative or non-finite padding is treated as zero. Non-finite or empty
    /// ranges are ignored.
    pub fn fit_range_with_padding(&mut self, world_range: Range<f64>, padding: f64) {
        let padding = if padding.is_finite() {
            padding.max(0.0)
        } else {
            0.0
        };
        self.set_visible_world_range((world_range.start - padding)..(world_range.end + padding));
    }

    /// Fits a world-space range with leading and trailing margins in view units.
    ///
    /// [`FitMode`] positions the range within the inset span, subject to zoom
    /// limits and world clamping. The viewport retains its full view span.
    /// Empty or non-finite world ranges, negative or non-finite insets, and
    /// insets that leave no usable view span are ignored.
    pub fn fit_range_with_insets(
        &mut self,
        world_range: Range<f64>,
        start_inset: f64,
        end_inset: f64,
    ) {
        if !start_inset.is_finite()
            || !end_inset.is_finite()
            || start_inset < 0.0
            || end_inset < 0.0
        {
            return;
        }
        let fit_span = (self.view_span.start + start_inset)..(self.view_span.end - end_inset);
        self.fit_range_in_span(world_range, fit_span);
    }

    /// Sets the exact world-space range that should be visible through the current view span.
    ///
    /// This updates zoom and pan so that [`Self::visible_world_range`] matches
    /// `world_range`, subject to zoom limits and optional clamping. Non-finite
    /// or empty ranges are ignored.
    pub fn set_visible_world_range(&mut self, world_range: Range<f64>) {
        self.fit_range_in_span(world_range, self.view_span.clone());
    }

    fn fit_range_in_span(&mut self, world_range: Range<f64>, fit_span: Range<f64>) {
        if !world_range_is_valid(&world_range) || !world_range_is_valid(&fit_span) {
            return;
        }

        let w_len = world_range.end - world_range.start;
        let v_len = fit_span.end - fit_span.start;
        let target_zoom = v_len / w_len.max(f64::MIN_POSITIVE);
        let zoom = target_zoom.clamp(self.min_zoom, self.max_zoom);
        let leading = fit_span.start - self.view_span.start;
        let pan = leading
            + match self.fit_mode {
                FitMode::Center => {
                    let world_center = world_range.start.midpoint(world_range.end);
                    v_len * 0.5 - world_center * zoom
                }
                FitMode::AlignMin => -world_range.start * zoom,
            };
        if self.update_mapping(self.view_span.clone(), zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Centers the view on the given world-space coordinate.
    ///
    /// Non-finite coordinates are ignored.
    pub fn center_on(&mut self, world_x: f64) {
        self.set_pose(Viewport1DPose {
            center: world_x,
            zoom: self.zoom,
        });
    }

    /// Returns the current world-space center and zoom.
    #[must_use]
    pub fn pose(&self) -> Viewport1DPose {
        let visible = self.visible_world_range();
        Viewport1DPose {
            center: visible.start.midpoint(visible.end),
            zoom: self.zoom,
        }
    }

    /// Sets the zoom and centers the viewport on the given world coordinate together.
    ///
    /// The zoom is limited by the configured zoom range and world bounds may
    /// adjust the resulting center. Invalid or unrepresentable poses leave
    /// the previous mapping in place.
    pub fn set_pose(&mut self, pose: Viewport1DPose) {
        let Some(zoom) = sanitize_zoom_value(pose.zoom) else {
            return;
        };
        if !pose.center.is_finite() {
            return;
        }
        let zoom = zoom.clamp(self.min_zoom, self.max_zoom);
        let half_size = (self.view_span.end - self.view_span.start) * 0.5;
        let pan = half_size - pose.center * zoom;
        if self.update_mapping(self.view_span.clone(), zoom, pan) {
            self.clamp_to_bounds();
        }
    }

    /// Returns the visible world-space range.
    #[must_use]
    pub fn visible_world_range(&self) -> Range<f64> {
        let start = self.view_to_world_x(self.view_span.start);
        let end = self.view_to_world_x(self.view_span.end);
        if start <= end { start..end } else { end..start }
    }

    /// Converts a world-space X coordinate into view/device coordinates.
    #[must_use]
    pub fn world_to_view_x(&self, x: f64) -> f64 {
        self.view_span.start + self.pan + self.zoom * x
    }

    /// Converts a view/device-space X coordinate into world coordinates.
    #[must_use]
    pub fn view_to_world_x(&self, x: f64) -> f64 {
        (x - self.view_span.start - self.pan) / self.zoom
    }

    /// Converts a world-space displacement into view units using the current zoom.
    #[must_use]
    pub fn world_to_view_delta(&self, delta: f64) -> f64 {
        delta * self.zoom
    }

    /// Converts a view-space displacement into world units using the current zoom.
    #[must_use]
    pub fn view_to_world_delta(&self, delta: f64) -> f64 {
        delta / self.zoom
    }

    /// Convenience conversion from a `Point`, using its X coordinate.
    ///
    /// This helper ignores the point's Y coordinate and uses only `pt.x`. It is
    /// intended for timelines and other horizontal 1D views where the X axis is
    /// the world axis of interest.
    #[must_use]
    pub fn view_to_world_point_x(&self, pt: Point) -> f64 {
        self.view_to_world_x(pt.x)
    }

    /// Returns the current world-units-per-pixel ratio along the X axis.
    #[must_use]
    pub fn world_units_per_pixel_x(&self) -> f64 {
        1.0 / self.zoom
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

    /// Captures the effective mapping and visible world range.
    ///
    /// Compare the zoom and offset to detect changes to view positions. The
    /// visible range can be compared independently to detect changes to culling.
    #[must_use]
    pub fn snapshot(&self) -> Viewport1DSnapshot {
        Viewport1DSnapshot {
            zoom: self.zoom,
            world_to_view_offset: self.view_span.start + self.pan,
            visible_world_range: self.visible_world_range(),
        }
    }

    /// Snapshot of the current 1D viewport state for debugging and inspection.
    #[must_use]
    pub fn debug_info(&self) -> Viewport1DDebugInfo {
        Viewport1DDebugInfo {
            view_span: self.view_span.clone(),
            world_bounds: self.world_bounds.clone(),
            visible_world_range: self.visible_world_range(),
            zoom: self.zoom,
            pan: self.pan,
            min_zoom: self.min_zoom,
            max_zoom: self.max_zoom,
            clamp_mode: self.clamp_mode,
            fit_mode: self.fit_mode,
        }
    }

    fn world_bounds_is_eq(&self, other: &Option<Range<f64>>) -> bool {
        match (&self.world_bounds, other) {
            (None, None) => true,
            (Some(a), Some(b)) => a.start == b.start && a.end == b.end,
            _ => false,
        }
    }

    fn update_mapping(&mut self, view_span: Range<f64>, zoom: f64, pan: f64) -> bool {
        let extent = view_span.end - view_span.start;
        let visible = (-pan / zoom)..((extent - pan) / zoom);
        if !(view_span.start + pan).is_finite() || !view_span_is_valid(&visible) {
            return false;
        }
        self.view_span = view_span;
        self.zoom = zoom;
        self.pan = pan;
        true
    }

    fn clamp_to_bounds(&mut self) {
        if self.clamp_mode == ClampMode::None {
            return;
        }
        let bounds = match &self.world_bounds {
            Some(b) if b.end > b.start => b,
            _ => return,
        };

        let visible = self.visible_world_range();
        if !world_range_is_valid(&visible) {
            return;
        }

        let shift = shift_to_overlap(visible, bounds.clone(), self.min_visible_extent / self.zoom);
        if shift != 0.0 {
            let pan = self.pan - shift * self.zoom;
            self.update_mapping(self.view_span.clone(), self.zoom, pan);
        }
    }
}

/// A restorable camera position for a [`Viewport1D`].
///
/// The center refers to world coordinates and can be restored in a different
/// view span.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport1DPose {
    /// World coordinate at the center of the view.
    pub center: f64,
    /// View units per world unit.
    pub zoom: f64,
}

/// The effective mapping and visible world range of a [`Viewport1D`].
#[derive(Clone, Debug, PartialEq)]
pub struct Viewport1DSnapshot {
    /// View units per world unit.
    pub zoom: f64,
    /// View coordinate of the world origin.
    pub world_to_view_offset: f64,
    /// World-space range visible through the view.
    pub visible_world_range: Range<f64>,
}

/// Debug snapshot of a [`Viewport1D`] state.
#[derive(Clone, Debug)]
pub struct Viewport1DDebugInfo {
    /// Current view span in device coordinates.
    pub view_span: Range<f64>,
    /// Optional world bounds for clamping and fitting.
    pub world_bounds: Option<Range<f64>>,
    /// World-space range currently visible through the view.
    pub visible_world_range: Range<f64>,
    /// Current uniform zoom factor.
    pub zoom: f64,
    /// Current pan offset in view coordinates.
    pub pan: f64,
    /// Minimum zoom factor.
    pub min_zoom: f64,
    /// Maximum zoom factor.
    pub max_zoom: f64,
    /// Clamp mode for panning relative to bounds.
    pub clamp_mode: ClampMode,
    /// Fit mode used by [`Viewport1D::fit_world`] / [`Viewport1D::fit_range`].
    pub fit_mode: FitMode,
}

#[cfg(test)]
mod tests {
    use core::ops::Range;

    use kurbo::Point;

    use super::{ClampMode, FitMode, Viewport1D, Viewport1DPose};

    #[test]
    fn world_view_roundtrip_1d() {
        let mut vp = Viewport1D::new(0.0..800.0);
        vp.set_zoom(2.0);
        vp.pan_by_view(10.0);

        let world_x = 123.456;
        let view_x = vp.world_to_view_x(world_x);
        let back = vp.view_to_world_x(view_x);
        assert!((back - world_x).abs() < 1e-9);
    }

    #[test]
    fn zoom_about_anchor_keeps_anchor_fixed_1d() {
        let vp_span = 0.0..800.0;
        let mut vp = Viewport1D::new(vp_span.clone());

        let anchor_view = (vp_span.start + vp_span.end) * 0.5;
        let world_at_anchor_before = vp.view_to_world_x(anchor_view);

        vp.zoom_about_view_point(anchor_view, 3.0);
        let world_at_anchor_after = vp.view_to_world_x(anchor_view);

        assert!((world_at_anchor_after - world_at_anchor_before).abs() < 1e-9);
    }

    #[test]
    fn fit_range_respects_the_view_span_origin() {
        let mut vp = Viewport1D::new(100.0..400.0);
        for mode in [FitMode::Center, FitMode::AlignMin] {
            vp.set_fit_mode(mode);
            vp.fit_range(10.0..110.0);
            assert_eq!(vp.visible_world_range(), 10.0..110.0);
            assert_eq!(vp.world_to_view_x(10.0), 100.0);
        }
    }

    #[test]
    fn fit_range_with_insets_uses_view_units_and_respects_fit_mode() {
        let mut vp = Viewport1D::new(100.0..500.0);
        vp.fit_range_with_insets(10.0..150.0, 40.0, 80.0);
        assert_eq!(vp.zoom(), 2.0);
        assert_eq!(vp.world_to_view_x(10.0), 140.0);
        assert_eq!(vp.world_to_view_x(150.0), 420.0);
        assert_eq!(vp.view_span(), 100.0..500.0);

        vp.set_zoom_limits(0.5, 1.0);
        vp.fit_range_with_insets(10.0..150.0, 40.0, 80.0);
        assert_eq!(vp.world_to_view_x(10.0), 210.0);
        vp.set_fit_mode(FitMode::AlignMin);
        vp.fit_range_with_insets(10.0..150.0, 40.0, 80.0);
        assert_eq!(vp.world_to_view_x(10.0), 140.0);
        assert_eq!(vp.world_to_view_x(150.0), 280.0);

        let before = vp.snapshot();
        for (start, end) in [(f64::INFINITY, 10.0), (20.0, -1.0), (200.0, 200.0)] {
            vp.fit_range_with_insets(10.0..150.0, start, end);
            assert_eq!(vp.snapshot(), before);
        }
    }

    #[test]
    fn pose_and_snapshot_distinguish_world_state_from_view_placement() {
        let pose = Viewport1DPose {
            center: 120.0,
            zoom: 4.0,
        };
        let mut timeline = Viewport1D::new(0.0..800.0);
        timeline.set_pose(pose);
        assert_eq!(timeline.pose(), pose);
        assert_eq!(timeline.world_to_view_delta(3.0), 12.0);
        assert_eq!(timeline.view_to_world_delta(12.0), 3.0);

        let before = timeline.snapshot();
        timeline.set_view_span(100.0..900.0);
        let moved = timeline.snapshot();
        assert_eq!(moved.zoom, before.zoom);
        assert_eq!(moved.visible_world_range, before.visible_world_range);
        assert_eq!(
            moved.world_to_view_offset,
            before.world_to_view_offset + 100.0
        );

        let mut overview = Viewport1D::new(200.0..600.0);
        overview.set_pose(timeline.pose());
        assert_eq!(overview.pose(), pose);
        assert_eq!(overview.world_to_view_x(pose.center), 400.0);
        assert_ne!(overview.visible_world_range(), moved.visible_world_range);
    }

    #[test]
    fn fit_range_center_and_align_min() {
        let view_span = 0.0..200.0;
        let world_range = -50.0..150.0;
        let mut vp = Viewport1D::new(view_span.clone());

        // Center mode.
        vp.set_fit_mode(FitMode::Center);
        vp.fit_range(world_range.clone());
        let world_center = (world_range.start + world_range.end) * 0.5;
        let view_center = (view_span.start + view_span.end) * 0.5;
        let mapped_center = vp.world_to_view_x(world_center);
        assert!((mapped_center - view_center).abs() < 1e-6);

        // AlignMin mode.
        let mut vp = Viewport1D::new(view_span.clone());
        vp.set_fit_mode(FitMode::AlignMin);
        vp.fit_range(world_range.clone());
        let mapped_min = vp.world_to_view_x(world_range.start);
        assert!((mapped_min - view_span.start).abs() < 1e-6);
    }

    #[test]
    fn pan_feedback_reports_applied_movement_with_a_minimum_visible_extent() {
        let mut vp = Viewport1D::new(0.0..100.0);
        vp.set_world_bounds(Some(0.0..50.0));
        assert_eq!(vp.pan_by_view_with_feedback(1_000.0), 100.0);
        assert_eq!(vp.visible_world_range(), -100.0..0.0);

        vp.set_min_visible_extent(10.0);
        assert_eq!(vp.visible_world_range(), -90.0..10.0);
        assert_eq!(vp.pan_by_view_with_feedback(20.0), 0.0);
        assert_eq!(vp.pan_by_view_with_feedback(-250.0), -130.0);
        assert_eq!(vp.visible_world_range(), 40.0..140.0);
        vp.set_min_visible_extent(f64::NAN);
        assert_eq!(vp.min_visible_extent(), 10.0);
    }

    #[test]
    fn clamp_keeps_some_world_visible_1d() {
        let mut vp = Viewport1D::new(0.0..100.0);
        vp.set_clamp_mode(ClampMode::KeepSomeVisible);
        vp.set_world_bounds(Some(0.0..50.0));

        vp.pan_by_view(10_000.0);
        let vis = vp.visible_world_range();
        assert!(vis.end >= 0.0 - 1e-6);
    }

    #[test]
    fn suggest_grid_spacing_and_debug_info_1d() {
        let mut vp = Viewport1D::new(0.0..800.0);
        let base = 0.01;
        let s0 = vp.suggest_grid_spacing(base);
        assert!(s0 >= base);

        vp.set_zoom(10.0);
        let s1 = vp.suggest_grid_spacing(base);
        assert!(s1 <= s0);

        let info = vp.debug_info();
        assert_eq!(
            info.view_span,
            Range {
                start: 0.0,
                end: 800.0
            }
        );
        assert_eq!(info.clamp_mode, ClampMode::KeepSomeVisible);
        assert_eq!(info.fit_mode, FitMode::Center);
    }

    #[test]
    fn view_to_world_point_x_ignores_y_coordinate() {
        let mut vp = Viewport1D::new(0.0..800.0);
        vp.set_zoom(3.0);
        vp.pan_by_view(5.0);

        let world_from_y0 = vp.view_to_world_point_x(Point { x: 100.0, y: 0.0 });
        let world_from_y1 = vp.view_to_world_point_x(Point {
            x: 100.0,
            y: 12345.0,
        });
        assert!((world_from_y0 - world_from_y1).abs() < 1e-9);
    }

    #[test]
    fn invalid_zoom_inputs_are_ignored_in_1d() {
        let mut vp = Viewport1D::new(0.0..100.0);
        let original_visible = vp.visible_world_range();

        vp.set_zoom_limits(0.0, 0.0);
        assert_eq!(vp.zoom(), 1.0);
        assert!(vp.world_units_per_pixel_x().is_finite());
        assert_eq!(vp.visible_world_range(), original_visible);

        vp.set_zoom_limits(f64::NAN, f64::INFINITY);
        assert_eq!(vp.zoom(), 1.0);
        assert!(vp.world_units_per_pixel_x().is_finite());

        vp.set_zoom(f64::NAN);
        vp.set_zoom(0.0);
        vp.set_zoom(-5.0);
        vp.set_zoom(f64::MIN_POSITIVE / 2.0);
        assert_eq!(vp.zoom(), 1.0);

        vp.zoom_about_view_point(50.0, f64::NAN);
        vp.zoom_about_view_point(50.0, f64::INFINITY);
        vp.zoom_about_view_point(f64::NAN, 2.0);
        assert_eq!(vp.zoom(), 1.0);
        assert_eq!(vp.visible_world_range(), original_visible);
    }

    #[test]
    fn invalid_view_inputs_are_ignored_in_1d() {
        let mut vp = Viewport1D::new(0.0..100.0);
        let original_visible = vp.visible_world_range();

        vp.pan_by_view(f64::NAN);
        vp.pan_by_view(f64::INFINITY);
        assert_eq!(vp.visible_world_range(), original_visible);

        vp.set_view_span(f64::NAN..100.0);
        vp.set_view_span(100.0..0.0);
        assert_eq!(vp.view_span(), 0.0..100.0);

        vp.set_world_bounds(Some(0.0..50.0));
        vp.set_world_bounds(Some(50.0..0.0));
        vp.set_world_bounds(Some(0.0..f64::INFINITY));
        assert_eq!(vp.world_bounds(), Some(0.0..50.0));

        vp.set_visible_world_range(f64::NAN..10.0);
        vp.center_on(f64::NAN);
        assert_eq!(vp.visible_world_range(), original_visible);
    }

    #[test]
    fn invalid_constructor_inputs_fall_back_to_empty_span() {
        let vp = Viewport1D::new(f64::NAN..100.0);
        assert_eq!(vp.view_span(), 0.0..0.0);

        let vp = Viewport1D::new(100.0..0.0);
        assert_eq!(vp.view_span(), 0.0..0.0);
    }

    #[test]
    fn grid_spacing_handles_non_finite_base_1d() {
        let vp = Viewport1D::new(0.0..100.0);

        let spacing = vp.suggest_grid_spacing(f64::INFINITY);
        assert!(spacing.is_finite());
        assert!(spacing > 0.0);

        let spacing = vp.suggest_grid_spacing(f64::NAN);
        assert!(spacing.is_finite());
        assert!(spacing > 0.0);
    }

    #[test]
    fn zoom_limits_require_a_finite_visible_range() {
        let mut vp = Viewport1D::new(0.0..100.0);
        let limits = vp.zoom_limits();
        vp.set_zoom_limits(1e-307, 1e-307);
        assert_eq!(vp.zoom_limits(), limits);
        assert_eq!(vp.visible_world_range(), 0.0..100.0);

        vp.set_zoom_limits(1e-210, 1e210);
        for zoom in [1e-200, 2e-200, 1e200] {
            vp.set_zoom(zoom);
            assert_eq!(vp.zoom(), zoom);
            assert!((vp.view_to_world_x(vp.world_to_view_x(3.0)) - 3.0).abs() < 1e-12);
        }
    }

    #[test]
    fn extreme_fit_inputs_do_not_poison_state_1d() {
        let mut vp = Viewport1D::new(0.0..100.0);
        vp.set_zoom_limits(1e6, 1e6);
        let before = vp.debug_info();

        vp.set_visible_world_range((f64::MAX / 2.0)..f64::MAX);

        let after = vp.debug_info();
        assert_eq!(after.view_span, before.view_span);
        assert_eq!(after.world_bounds, before.world_bounds);
        assert_eq!(after.visible_world_range, before.visible_world_range);
        assert_eq!(after.zoom, before.zoom);
        assert_eq!(after.pan, before.pan);
        assert_eq!(after.min_zoom, before.min_zoom);
        assert_eq!(after.max_zoom, before.max_zoom);
        assert_eq!(after.clamp_mode, before.clamp_mode);
        assert_eq!(after.fit_mode, before.fit_mode);
    }

    #[test]
    fn center_on_and_zoom_limit_getters_work_in_1d() {
        let mut vp = Viewport1D::new(0.0..200.0);
        vp.set_zoom_limits(0.5, 4.0);
        vp.set_zoom(2.0);
        vp.center_on(30.0);

        assert_eq!(vp.min_zoom(), 0.5);
        assert_eq!(vp.max_zoom(), 4.0);
        assert_eq!(vp.zoom_limits(), (0.5, 4.0));

        let view_center = (vp.view_span().start + vp.view_span().end) * 0.5;
        let centered = vp.world_to_view_x(30.0);
        assert!((centered - view_center).abs() < 1e-9);
    }

    #[test]
    fn set_visible_world_range_matches_requested_range() {
        let mut vp = Viewport1D::new(0.0..200.0);
        vp.set_visible_world_range(50.0..150.0);

        let visible = vp.visible_world_range();
        assert!((visible.start - 50.0).abs() < 1e-9);
        assert!((visible.end - 150.0).abs() < 1e-9);
    }

    #[test]
    fn fit_range_with_padding_expands_visible_range() {
        let mut vp = Viewport1D::new(0.0..200.0);
        vp.fit_range_with_padding(50.0..150.0, 10.0);

        let visible = vp.visible_world_range();
        assert!((visible.start - 40.0).abs() < 1e-9);
        assert!((visible.end - 160.0).abs() < 1e-9);
    }
}
