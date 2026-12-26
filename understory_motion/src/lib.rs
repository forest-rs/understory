// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

#![cfg_attr(not(feature = "std"), no_std)]

//! Renderer-neutral motion primitives.
//!
//! This crate owns value interpolation, easing, color interpolation,
//! single-value transitions, decomposed transform data, and basic physics
//! sampling. It explicitly does not own UI elements, dependency properties,
//! style resolution, invalidation, layout, or composition backends.
//!
//! Use this crate when an animation, transition, or gesture recognizer needs
//! pure value math without taking a dependency on a renderer or UI runtime.
//! The caller owns the clock, current segment or clip, frame scheduling, and
//! application of each sampled value.
//!
//! ## Choosing a primitive
//!
//! | Need | Use | Obtain it with |
//! | --- | --- | --- |
//! | Interpolate two values directly | [`Interpolate`] | Use a built-in implementation or implement the trait for a custom value |
//! | Put a typed value in a [`Transition`] or effect stack | [`AnimatableValue`] | Use a built-in implementation or implement the trait and choose its velocity representation |
//! | Shape normalized progress | [`TimingFunction`] | [`TimingFunction::LINEAR`] or [`TimingFunction::cubic_bezier`] |
//! | Move once between fixed endpoints | [`Transition`] | [`Transition::new`] |
//! | Choose color space, hue, and alpha interpolation | [`ColorInterpolation`] | [`ColorInterpolation::SRGB`], [`ColorInterpolation::OKLAB`], or [`ColorInterpolation::new`] |
//! | Transition between colors with an explicit policy | [`ColorTransition`] | [`ColorTransition::new`] |
//! | Animate 2D transform channels before matrix lowering | [`Transform2d`] | [`Transform2d::identity`], [`Transform2d::translated`], [`Transform2d::scaled`], or [`Transform2d::rotated`] |
//! | Follow a stable target with physical overshoot | [`Spring`] | [`Spring::snappy`], [`Spring::default`], or [`Spring::new`] |
//! | Continue from release velocity toward an asymptote | [`Decay`] | [`Decay::pointer_inertia`], [`Decay::default`], or [`Decay::new`] |
//!
//! ## Fixed-duration transition
//!
//! A [`Transition`] stores absolute start time and duration. Pass the current
//! time to [`Transition::sample`]. The host requests frames and applies the
//! sampled values.
//!
//! ```rust
//! use understory_motion::{TimingFunction, Transition, millis};
//!
//! let transition = Transition::new(
//!     0.0_f64,
//!     10.0,
//!     millis(20),
//!     millis(100),
//!     TimingFunction::LINEAR,
//! );
//!
//! assert_eq!(transition.sample(millis(45)), 2.5);
//! assert!(!transition.is_complete(millis(45)));
//! ```
//!
//! ## Spring sampling and retargeting
//!
//! [`Spring`] stores the physical parameters. Keep the segment's
//! start value, target, initial velocity, and start time in the host. To
//! retarget without a position or velocity jump, sample the old segment at the
//! handoff time and use that [`SpringSample`] as the new segment's start.
//!
//! ```rust
//! use understory_motion::{Spring, millis};
//!
//! let spring = Spring::snappy();
//! let handoff = spring.sample_scalar(0.0, 100.0, 0.0, millis(80));
//! let replacement = spring.sample_scalar(handoff.value, -40.0, handoff.velocity, 0);
//!
//! assert_eq!(replacement.value, handoff.value);
//! assert_eq!(replacement.velocity, handoff.velocity);
//! ```
//!
//! Measure subsequent samples from the handoff time. When [`Spring::is_at_rest`]
//! becomes true, snap to the exact target, clear the velocity, and stop
//! requesting samples. With zero damping the spring can oscillate indefinitely.
//!
//! ## Decay sampling
//!
//! Use [`Decay`] when motion should continue from a release velocity without a
//! target, such as inertial panning. Keep the release value, velocity, and
//! time in the host.
//!
//! ```rust
//! use understory_motion::{Decay, millis};
//!
//! let decay = Decay::pointer_inertia();
//! let sample = decay.sample_scalar(12.0, 240.0, millis(100));
//!
//! assert!(sample.value > 12.0);
//! assert!(sample.velocity < 240.0);
//! ```
//!
//! ## Time and velocity units
//!
//! `understory_timing::TimerDuration` and
//! `understory_timing::TimerInstant` are host-unit `u64` aliases. [`Transition`]
//! only requires its start time, duration, and sample time to use the same
//! unit. The physics functions [`Spring::sample_scalar`],
//! [`Decay::sample_scalar`], and [`Decay::new`] interpret durations as
//! nanoseconds, and [`millis`] converts to that convention. Convert a host's
//! timestamps before physics sampling if its clock uses another unit.
//!
//! Spring and decay velocities are value units per second. Sampling is
//! analytical and accepts the full elapsed value. Hosts decide how suspension,
//! large gaps, pause, and reduced motion affect their retained state.
//!
//! ## Boundary
//!
//! `understory_motion` treats durations, colors, transforms, and scalar
//! values as already chosen by a higher-level system. It does not resolve
//! style, store properties, drive frame clocks, interpret input events, or
//! submit renderer commands.
//!
//! This crate is `no_std` by default. The default `libm` feature enables local
//! libm-backed floating point helpers and forwards to dependent math and color
//! crates so ordinary builds work without `std`. Enable the `std` feature when
//! an application wants standard-library support instead.

#[cfg(test)]
extern crate std;

mod color;
mod easing;
mod math;
mod physics;
mod transform;
mod transition;
mod value;

pub use color::{ColorInterpolation, ColorTransition};
pub use easing::TimingFunction;
pub use physics::{Decay, DecaySample, Spring, SpringSample};
pub use transform::Transform2d;
pub use transition::{Transition, millis, normalized_progress};
pub use value::{AnimatableValue, Interpolate};
