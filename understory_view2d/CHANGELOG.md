<!-- Instructions

This changelog follows the patterns described here: <https://keepachangelog.com/en/>.

Subheadings to categorize changes are `added, changed, deprecated, removed, fixed, security`.

-->

# Changelog

The latest published Understory View 2D release is [0.1.0](#010-2026-05-17) which was released on 2026-05-17.
You can find its changes [documented below](#010-2026-05-17).

## [Unreleased]

### Added

- Convert 2D displacements between world and view units. ([#234][] by [@waywardmonkeys][])
- Compare the 2D camera mapping and visible world region independently. ([#235][] by [@waywardmonkeys][])
- Fit 2D selections within view-space insets. ([#236][] by [@waywardmonkeys][])
- Capture and restore a 2D camera pose using its world-space center and zoom.
- Configure minimum visible overlap in view units and report applied pan
  deltas in 1D and 2D.
- Add 1D camera poses, comparable snapshots, displacement conversions, and
  view-space fit insets.

### Fixed

- Preserve finite camera mappings across extreme zoom, pan, and resize requests.
  Reject updates whose transforms or visible world extents cannot be represented.
- Declare the workspace MSRV in the crate manifest.
- Respect the view span's origin when fitting a 1D range.

## [0.1.0][] (2026-05-17)

This release has an [MSRV][] of 1.88.

This is the initial release of Understory View 2D, a `no_std` crate for
headless 1D and 2D viewport state.

[Unreleased]: https://github.com/forest-rs/understory/compare/understory_view2d-v0.1.0...HEAD
[0.1.0]: https://github.com/forest-rs/understory/releases/tag/understory_view2d-v0.1.0

[MSRV]: README.md#minimum-supported-rust-version-msrv

[#234]: https://github.com/forest-rs/understory/pull/234
[#235]: https://github.com/forest-rs/understory/pull/235
[#236]: https://github.com/forest-rs/understory/pull/236
[@waywardmonkeys]: https://github.com/waywardmonkeys
