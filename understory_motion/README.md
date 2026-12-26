<div align="center">

# Understory Motion

**Renderer-neutral motion primitives**

[![Latest published version.](https://img.shields.io/crates/v/understory_motion.svg)](https://crates.io/crates/understory_motion)
[![Documentation build status.](https://img.shields.io/docsrs/understory_motion.svg)](https://docs.rs/understory_motion)
[![Apache 2.0 or MIT license.](https://img.shields.io/badge/license-Apache--2.0_OR_MIT-blue.svg)](#license)
\
[![GitHub Actions CI status.](https://img.shields.io/github/actions/workflow/status/forest-rs/understory/ci.yml?logo=github&label=CI)](https://github.com/forest-rs/understory/actions)

</div>

<!-- We use cargo-rdme to update the README with the contents of lib.rs.
To edit the following section, update it in lib.rs, then run:
cargo rdme --workspace-project=understory_motion --heading-base-level=0
Full documentation at https://github.com/orium/cargo-rdme -->

<!-- Intra-doc links used in lib.rs may be evaluated here. -->

<!-- cargo-rdme start -->

Renderer-neutral motion primitives.

This crate owns value interpolation, easing, color interpolation,
single-value transitions, decomposed transform data, and basic physics
sampling. It explicitly does not own UI elements, dependency properties,
style resolution, invalidation, layout, or composition backends.

Use this crate when an animation, transition, or gesture recognizer needs
pure value math without taking a dependency on a renderer or UI runtime.
The caller owns the clock, current segment or clip, frame scheduling, and
application of each sampled value.

## Choosing a primitive

| Need | Use | Obtain it with |
| --- | --- | --- |
| Interpolate two values directly | [`Interpolate`] | Use a built-in implementation or implement the trait for a custom value |
| Put a typed value in a [`Transition`] or effect stack | [`AnimatableValue`] | Use a built-in implementation or implement the trait and choose its velocity representation |
| Shape normalized progress | [`TimingFunction`] | [`TimingFunction::LINEAR`] or [`TimingFunction::cubic_bezier`] |
| Move once between fixed endpoints | [`Transition`] | [`Transition::new`] |
| Choose color space, hue, and alpha interpolation | [`ColorInterpolation`] | [`ColorInterpolation::SRGB`], [`ColorInterpolation::OKLAB`], or [`ColorInterpolation::new`] |
| Transition between colors with an explicit policy | [`ColorTransition`] | [`ColorTransition::new`] |
| Animate 2D transform channels before matrix lowering | [`Transform2d`] | [`Transform2d::identity`], [`Transform2d::translated`], [`Transform2d::scaled`], or [`Transform2d::rotated`] |
| Follow a stable target with physical overshoot | [`Spring`] | [`Spring::snappy`], [`Spring::default`], or [`Spring::new`] |
| Continue from release velocity toward an asymptote | [`Decay`] | [`Decay::pointer_inertia`], [`Decay::default`], or [`Decay::new`] |

## Fixed-duration transition

A [`Transition`] stores absolute start time and duration. Pass the current
time to [`Transition::sample`]. The host requests frames and applies the
sampled values.

```rust
use understory_motion::{TimingFunction, Transition, millis};

let transition = Transition::new(
    0.0_f64,
    10.0,
    millis(20),
    millis(100),
    TimingFunction::LINEAR,
);

assert_eq!(transition.sample(millis(45)), 2.5);
assert!(!transition.is_complete(millis(45)));
```

## Spring sampling and retargeting

[`Spring`] stores the physical parameters. Keep the segment's
start value, target, initial velocity, and start time in the host. To
retarget without a position or velocity jump, sample the old segment at the
handoff time and use that [`SpringSample`] as the new segment's start.

```rust
use understory_motion::{Spring, millis};

let spring = Spring::snappy();
let handoff = spring.sample_scalar(0.0, 100.0, 0.0, millis(80));
let replacement = spring.sample_scalar(handoff.value, -40.0, handoff.velocity, 0);

assert_eq!(replacement.value, handoff.value);
assert_eq!(replacement.velocity, handoff.velocity);
```

Measure subsequent samples from the handoff time. When [`Spring::is_at_rest`]
becomes true, snap to the exact target, clear the velocity, and stop
requesting samples. With zero damping the spring can oscillate indefinitely.

## Decay sampling

Use [`Decay`] when motion should continue from a release velocity without a
target, such as inertial panning. Keep the release value, velocity, and
time in the host.

```rust
use understory_motion::{Decay, millis};

let decay = Decay::pointer_inertia();
let sample = decay.sample_scalar(12.0, 240.0, millis(100));

assert!(sample.value > 12.0);
assert!(sample.velocity < 240.0);
```

## Time and velocity units

`understory_timing::TimerDuration` and
`understory_timing::TimerInstant` are host-unit `u64` aliases. [`Transition`]
only requires its start time, duration, and sample time to use the same
unit. The physics functions [`Spring::sample_scalar`],
[`Decay::sample_scalar`], and [`Decay::new`] interpret durations as
nanoseconds, and [`millis`] converts to that convention. Convert a host's
timestamps before physics sampling if its clock uses another unit.

Spring and decay velocities are value units per second. Sampling is
analytical and accepts the full elapsed value. Hosts decide how suspension,
large gaps, pause, and reduced motion affect their retained state.

## Boundary

`understory_motion` treats durations, colors, transforms, and scalar
values as already chosen by a higher-level system. It does not resolve
style, store properties, drive frame clocks, interpret input events, or
submit renderer commands.

This crate is `no_std` by default. The default `libm` feature enables local
libm-backed floating point helpers and forwards to dependent math and color
crates so ordinary builds work without `std`. Enable the `std` feature when
an application wants standard-library support instead.

<!-- cargo-rdme end -->

[`AnimatableValue`]: https://docs.rs/understory_motion/latest/understory_motion/trait.AnimatableValue.html
[`ColorInterpolation`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorInterpolation.html
[`ColorInterpolation::new`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorInterpolation.html#method.new
[`ColorInterpolation::OKLAB`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorInterpolation.html#associatedconstant.OKLAB
[`ColorInterpolation::SRGB`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorInterpolation.html#associatedconstant.SRGB
[`ColorTransition`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorTransition.html
[`ColorTransition::new`]: https://docs.rs/understory_motion/latest/understory_motion/struct.ColorTransition.html#method.new
[`Decay`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Decay.html
[`Decay::default`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Decay.html#method.default
[`Decay::new`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Decay.html#method.new
[`Decay::pointer_inertia`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Decay.html#method.pointer_inertia
[`Decay::sample_scalar`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Decay.html#method.sample_scalar
[`Interpolate`]: https://docs.rs/understory_motion/latest/understory_motion/trait.Interpolate.html
[`millis`]: https://docs.rs/understory_motion/latest/understory_motion/fn.millis.html
[`Spring`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html
[`Spring::default`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html#method.default
[`Spring::is_at_rest`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html#method.is_at_rest
[`Spring::new`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html#method.new
[`Spring::sample_scalar`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html#method.sample_scalar
[`Spring::snappy`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Spring.html#method.snappy
[`SpringSample`]: https://docs.rs/understory_motion/latest/understory_motion/struct.SpringSample.html
[`TimingFunction`]: https://docs.rs/understory_motion/latest/understory_motion/struct.TimingFunction.html
[`TimingFunction::cubic_bezier`]: https://docs.rs/understory_motion/latest/understory_motion/struct.TimingFunction.html#method.cubic_bezier
[`TimingFunction::LINEAR`]: https://docs.rs/understory_motion/latest/understory_motion/struct.TimingFunction.html#associatedconstant.LINEAR
[`Transform2d`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transform2d.html
[`Transform2d::identity`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transform2d.html#method.identity
[`Transform2d::rotated`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transform2d.html#method.rotated
[`Transform2d::scaled`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transform2d.html#method.scaled
[`Transform2d::translated`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transform2d.html#method.translated
[`Transition`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transition.html
[`Transition::new`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transition.html#method.new
[`Transition::sample`]: https://docs.rs/understory_motion/latest/understory_motion/struct.Transition.html#method.sample

## Minimum supported Rust Version (MSRV)

This crate has been verified to compile with **Rust 1.88** and later.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE] or <http://www.apache.org/licenses/LICENSE-2.0>), or
- MIT license ([LICENSE-MIT] or <http://opensource.org/licenses/MIT>),

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you,
as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Contribution

Contributions are welcome by pull request. The [Rust code of conduct] applies.
Please feel free to add your name to the [AUTHORS] file in any substantive pull request.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the work by you,
as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

[LICENSE-APACHE]: https://github.com/forest-rs/understory/blob/main/LICENSE-APACHE
[LICENSE-MIT]: https://github.com/forest-rs/understory/blob/main/LICENSE-MIT
[Rust code of conduct]: https://www.rust-lang.org/policies/code-of-conduct
[AUTHORS]: https://github.com/forest-rs/understory/blob/main/AUTHORS
