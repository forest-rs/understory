// Copyright 2025 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use core::ops::Range;

/// Clamp behavior for panning and fitting relative to optional world bounds.
///
/// This enum is shared by both [`crate::Viewport2D`] and [`crate::Viewport1D`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ClampMode {
    /// Do not apply any clamping; the view may move/zoom freely.
    None,
    /// Clamp to keep the view touching or overlapping the world bounds.
    ///
    /// Set a positive minimum visible extent on the viewport to require
    /// overlap up to the available view and content extent.
    #[default]
    KeepSomeVisible,
}

pub(crate) fn shift_to_overlap(visible: Range<f64>, bounds: Range<f64>, minimum: f64) -> f64 {
    let overlap = minimum
        .min(visible.end - visible.start)
        .min(bounds.end - bounds.start);
    let shift_forward = (bounds.start + overlap) - visible.end;
    if shift_forward > 0.0 {
        shift_forward
    } else {
        ((bounds.end - overlap) - visible.start).min(0.0)
    }
}

/// How fitted content should be positioned inside the view.
///
/// This mode is consulted by [`crate::Viewport2D::fit_world`],
/// [`crate::Viewport2D::fit_rect`] and [`crate::Viewport1D::fit_world`],
/// [`crate::Viewport1D::fit_range`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FitMode {
    /// Center the fitted content within the view extent.
    ///
    /// For [`crate::Viewport2D`] this centers the fitted rectangle in the view
    /// rect; for [`crate::Viewport1D`] this centers the fitted range in the
    /// view span.
    #[default]
    Center,
    /// Align the minimum corner of the fitted content with the view origin.
    ///
    /// For [`crate::Viewport2D`] this aligns the world-space minimum corner with
    /// the view rect origin; for [`crate::Viewport1D`] this aligns the range
    /// minimum with the start of the view span.
    AlignMin,
}
