// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use understory_timing::TimerDuration;

use crate::math::{cos, exp, sin, sqrt};

const NANOS_PER_SECOND: f64 = 1_000_000_000.0;
const CRITICAL_DAMPING_EPSILON: f64 = 1.0e-6;

/// Physical spring parameters for stateless one-dimensional sampling.
///
/// Use a spring when a scalar value follows a stable target and may overshoot.
/// Obtain common direct-manipulation parameters with [`Self::snappy`] or tune
/// them with [`Self::new`]. A host retains segment state and obtains each
/// [`SpringSample`] from [`Self::sample_scalar`].
///
/// To retarget continuously, sample the old segment at the handoff time, then
/// start the replacement segment from that value and velocity with elapsed
/// time zero. The spring does not own a clock, target lifecycle, or frame
/// scheduling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring {
    /// Spring stiffness coefficient.
    pub stiffness: f64,
    /// Damping coefficient. Zero allows the spring to oscillate indefinitely.
    pub damping: f64,
    /// Simulated mass.
    pub mass: f64,
    /// Velocity below which the spring may be considered at rest.
    pub rest_speed: f64,
    /// Distance below which the spring may be considered at rest.
    pub rest_delta: f64,
}

impl Spring {
    /// Creates spring parameters.
    #[must_use]
    pub const fn new(
        stiffness: f64,
        damping: f64,
        mass: f64,
        rest_speed: f64,
        rest_delta: f64,
    ) -> Self {
        assert!(
            stiffness.is_finite() && stiffness > 0.0,
            "spring stiffness must be finite and > 0"
        );
        assert!(
            damping.is_finite() && damping >= 0.0,
            "spring damping must be finite and >= 0"
        );
        assert!(
            mass.is_finite() && mass > 0.0,
            "spring mass must be finite and > 0"
        );
        assert!(
            rest_speed.is_finite() && rest_speed >= 0.0,
            "spring rest speed must be finite and >= 0"
        );
        assert!(
            rest_delta.is_finite() && rest_delta >= 0.0,
            "spring rest delta must be finite and >= 0"
        );
        Self {
            stiffness,
            damping,
            mass,
            rest_speed,
            rest_delta,
        }
    }

    /// A responsive default for direct manipulation and UI feedback.
    #[must_use]
    pub const fn snappy() -> Self {
        Self::new(520.0, 38.0, 1.0, 0.01, 0.01)
    }

    /// Samples scalar spring motion at `elapsed` nanoseconds.
    ///
    /// `from` and `to` are position values. `initial_velocity` is expressed in
    /// value units per second. When `elapsed` is zero, the returned value and
    /// velocity preserve the bits of `from` and `initial_velocity`, including
    /// signed zero. Later samples are subject to floating-point rounding.
    ///
    /// # Panics
    ///
    /// Panics if either endpoint or the initial velocity is non-finite, even
    /// at elapsed time zero.
    #[must_use]
    pub fn sample_scalar(
        self,
        from: f64,
        to: f64,
        initial_velocity: f64,
        elapsed: TimerDuration,
    ) -> SpringSample {
        assert!(
            from.is_finite() && to.is_finite(),
            "spring endpoints must be finite"
        );
        assert!(
            initial_velocity.is_finite(),
            "spring initial velocity must be finite"
        );
        if elapsed == 0 {
            return SpringSample {
                value: from,
                velocity: initial_velocity,
            };
        }

        let seconds = seconds(elapsed);
        let displacement = from - to;
        let natural = sqrt(self.stiffness / self.mass);
        let damping_ratio = self.damping / (2.0 * sqrt(self.stiffness * self.mass));
        let (offset, velocity) = solve_damped_oscillator(
            displacement,
            initial_velocity,
            seconds,
            natural,
            damping_ratio,
        );

        SpringSample {
            value: to + offset,
            velocity,
        }
    }

    /// Returns whether `sample` is close enough to the target to stop.
    ///
    /// Once this returns `true`, hosts should store the exact target, clear
    /// velocity, and stop requesting samples.
    #[must_use]
    pub fn is_at_rest(self, sample: SpringSample, target: f64) -> bool {
        (sample.velocity.abs() <= self.rest_speed)
            && ((sample.value - target).abs() <= self.rest_delta)
    }
}

impl Default for Spring {
    fn default() -> Self {
        Self::snappy()
    }
}

/// A scalar value and velocity obtained from [`Spring::sample_scalar`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringSample {
    /// Sampled scalar value.
    pub value: f64,
    /// Sampled velocity in value units per second.
    pub velocity: f64,
}

/// Parameters for stateless one-dimensional exponential decay.
///
/// Use decay for release inertia that has an initial velocity but no target.
/// Obtain conservative pointer parameters with [`Self::pointer_inertia`] or
/// tune them with [`Self::new`]. A host retains release state and obtains each
/// [`DecaySample`] from [`Self::sample_scalar`].
///
/// Decay approaches `from + initial_velocity * time_constant` (with the time
/// constant expressed in seconds) and does not clamp or snap automatically.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decay {
    /// Nanosecond time constant controlling how quickly velocity fades.
    pub time_constant: TimerDuration,
    /// Velocity below which the decay may be considered at rest.
    pub rest_speed: f64,
}

impl Decay {
    /// Creates decay parameters.
    #[must_use]
    pub const fn new(time_constant: TimerDuration, rest_speed: f64) -> Self {
        assert!(time_constant > 0, "decay time constant must be > 0");
        assert!(
            rest_speed.is_finite() && rest_speed >= 0.0,
            "decay rest speed must be finite and >= 0"
        );
        Self {
            time_constant,
            rest_speed,
        }
    }

    /// A conservative default suitable for pointer-release inertia.
    #[must_use]
    pub const fn pointer_inertia() -> Self {
        Self::new(325_000_000, 0.01)
    }

    /// Samples scalar decay at `elapsed` nanoseconds.
    ///
    /// `initial_velocity` is expressed in value units per second.
    /// At zero elapsed time the value and velocity preserve the bits of
    /// `from` and `initial_velocity`, including signed zero.
    ///
    /// # Panics
    ///
    /// Panics if the start value or initial velocity is non-finite, even
    /// at elapsed time zero.
    #[must_use]
    pub fn sample_scalar(
        self,
        from: f64,
        initial_velocity: f64,
        elapsed: TimerDuration,
    ) -> DecaySample {
        assert!(from.is_finite(), "decay start value must be finite");
        assert!(
            initial_velocity.is_finite(),
            "decay initial velocity must be finite"
        );
        if elapsed == 0 {
            return DecaySample {
                value: from,
                velocity: initial_velocity,
            };
        }

        let tau = seconds(self.time_constant);
        let t = seconds(elapsed);
        let decay = exp(-t / tau);
        DecaySample {
            value: from + (initial_velocity * tau * (1.0 - decay)),
            velocity: initial_velocity * decay,
        }
    }

    /// Returns whether `sample` is slow enough to stop.
    ///
    /// The host decides whether to keep the sampled value or apply an external
    /// boundary/snap policy when motion stops.
    #[must_use]
    pub fn is_at_rest(self, sample: DecaySample) -> bool {
        sample.velocity.abs() <= self.rest_speed
    }
}

impl Default for Decay {
    fn default() -> Self {
        Self::pointer_inertia()
    }
}

/// A scalar value and velocity obtained from [`Decay::sample_scalar`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecaySample {
    /// Sampled scalar value.
    pub value: f64,
    /// Sampled velocity in value units per second.
    pub velocity: f64,
}

fn solve_damped_oscillator(
    displacement: f64,
    velocity: f64,
    seconds: f64,
    natural: f64,
    damping_ratio: f64,
) -> (f64, f64) {
    if damping_ratio < 1.0 - CRITICAL_DAMPING_EPSILON {
        let damped = natural * sqrt(1.0 - damping_ratio * damping_ratio);
        let envelope = exp(-damping_ratio * natural * seconds);
        let a = displacement;
        let b = (velocity + (damping_ratio * natural * displacement)) / damped;
        let cos_value = cos(damped * seconds);
        let sin_value = sin(damped * seconds);
        let offset = envelope * ((a * cos_value) + (b * sin_value));
        let velocity = envelope
            * ((-damping_ratio * natural * ((a * cos_value) + (b * sin_value)))
                + ((-a * damped * sin_value) + (b * damped * cos_value)));
        (offset, velocity)
    } else if damping_ratio <= 1.0 + CRITICAL_DAMPING_EPSILON {
        let envelope = exp(-natural * seconds);
        let b = velocity + (natural * displacement);
        let offset = envelope * (displacement + (b * seconds));
        let velocity = envelope * (b - (natural * (displacement + (b * seconds))));
        (offset, velocity)
    } else {
        let root = sqrt(damping_ratio * damping_ratio - 1.0);
        let r1 = -natural * (damping_ratio - root);
        let r2 = -natural * (damping_ratio + root);
        let c1 = (velocity - (r2 * displacement)) / (r1 - r2);
        let c2 = displacement - c1;
        let e1 = exp(r1 * seconds);
        let e2 = exp(r2 * seconds);
        ((c1 * e1) + (c2 * e2), (c1 * r1 * e1) + (c2 * r2 * e2))
    }
}

fn seconds(duration: TimerDuration) -> f64 {
    duration as f64 / NANOS_PER_SECOND
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNDERDAMPED: Spring = Spring::new(100.0, 10.0, 1.0, 0.01, 0.01);
    const CRITICALLY_DAMPED: Spring = Spring::new(100.0, 20.0, 1.0, 0.01, 0.01);
    const OVERDAMPED: Spring = Spring::new(100.0, 30.0, 1.0, 0.01, 0.01);
    const DAMPING_REGIMES: [Spring; 3] = [UNDERDAMPED, CRITICALLY_DAMPED, OVERDAMPED];
    const INITIAL_STATES: [(f64, f64); 4] = [
        (-35.0, 17.0),
        (-0.0, 0.0),
        (0.0, -0.0),
        (f64::from_bits(1), -f64::from_bits(1)),
    ];

    #[test]
    fn spring_samples_toward_target_and_rest() {
        let spring = Spring::new(120.0, 28.0, 1.0, 0.01, 0.01);
        let start = spring.sample_scalar(0.0, 100.0, 0.0, 0);
        let later = spring.sample_scalar(0.0, 100.0, 0.0, 1_000_000_000);

        assert_eq!(start.value, 0.0);
        assert!(later.value > 95.0);
        assert!(spring.is_at_rest(spring.sample_scalar(0.0, 100.0, 0.0, 4_000_000_000), 100.0));
    }

    #[test]
    fn spring_preserves_initial_state_bits_at_zero() {
        for spring in DAMPING_REGIMES {
            for (from, velocity) in INITIAL_STATES {
                let sample = spring.sample_scalar(from, 90.0, velocity, 0);

                assert_eq!(sample.value.to_bits(), from.to_bits());
                assert_eq!(sample.velocity.to_bits(), velocity.to_bits());
            }
        }
    }

    #[test]
    #[should_panic(expected = "spring endpoints must be finite")]
    fn spring_validates_the_new_target_at_zero() {
        let _ = Spring::snappy().sample_scalar(1.0, f64::NAN, 2.0, 0);
    }

    #[test]
    fn spring_damping_regimes_remain_finite_and_converge() {
        for spring in DAMPING_REGIMES {
            for elapsed in [1_000_000, 16_666_667, 250_000_000, 1_000_000_000] {
                let sample = spring.sample_scalar(-35.0, 90.0, 17.0, elapsed);
                assert!(sample.value.is_finite());
                assert!(sample.velocity.is_finite());
            }

            let settled = spring.sample_scalar(-35.0, 90.0, 17.0, 8_000_000_000);
            assert!(spring.is_at_rest(settled, 90.0));
        }
    }

    #[test]
    fn spring_is_continuous_across_critical_branch_boundaries() {
        const JUST_OUTSIDE: f64 = 1.0e-9;
        const CRITICAL_DAMPING: f64 = 20.0;
        let ratios = [
            1.0 - CRITICAL_DAMPING_EPSILON - JUST_OUTSIDE,
            1.0 - CRITICAL_DAMPING_EPSILON,
            1.0 + CRITICAL_DAMPING_EPSILON,
            1.0 + CRITICAL_DAMPING_EPSILON + JUST_OUTSIDE,
        ];
        let samples = ratios.map(|ratio| {
            Spring::new(100.0, CRITICAL_DAMPING * ratio, 1.0, 0.01, 0.01).sample_scalar(
                -35.0,
                90.0,
                17.0,
                250_000_000,
            )
        });

        for sample in samples {
            assert!(sample.value.is_finite());
            assert!(sample.velocity.is_finite());
        }
        assert_close(samples[0].value, samples[1].value, 1.0e-3);
        assert_close(samples[0].velocity, samples[1].velocity, 1.0e-3);
        assert_close(samples[2].value, samples[3].value, 1.0e-3);
        assert_close(samples[2].velocity, samples[3].velocity, 1.0e-3);
    }

    #[test]
    fn spring_rebased_sampling_matches_absolute_sampling() {
        const FIRST: TimerDuration = 137_000_000;
        const SECOND: TimerDuration = 289_000_000;

        for spring in DAMPING_REGIMES {
            let absolute = spring.sample_scalar(-35.0, 90.0, 17.0, FIRST + SECOND);
            let handoff = spring.sample_scalar(-35.0, 90.0, 17.0, FIRST);
            let rebased = spring.sample_scalar(handoff.value, 90.0, handoff.velocity, SECOND);

            assert_close(rebased.value, absolute.value, 1.0e-9);
            assert_close(rebased.velocity, absolute.velocity, 1.0e-9);
        }
    }

    #[test]
    fn spring_retarget_handoff_preserves_position_and_velocity() {
        let spring = Spring::snappy();
        let handoff = spring.sample_scalar(0.0, 100.0, 0.0, 80_000_000);
        let replacement = spring.sample_scalar(handoff.value, -40.0, handoff.velocity, 0);

        assert_eq!(replacement, handoff);
    }

    #[test]
    fn spring_maximum_elapsed_time_is_finite_and_at_rest() {
        for spring in DAMPING_REGIMES {
            let sample = spring.sample_scalar(-35.0, 90.0, 17.0, TimerDuration::MAX);

            assert!(sample.value.is_finite());
            assert!(sample.velocity.is_finite());
            assert!(spring.is_at_rest(sample, 90.0));
        }
    }

    #[test]
    #[should_panic(expected = "spring stiffness must be finite and > 0")]
    fn spring_rejects_invalid_parameters() {
        let _ = Spring::new(f64::NAN, 28.0, 1.0, 0.01, 0.01);
    }

    #[test]
    #[should_panic(expected = "spring initial velocity must be finite")]
    fn spring_rejects_invalid_sample_inputs() {
        let _ = Spring::default().sample_scalar(0.0, 100.0, f64::NAN, 1_000_000);
    }

    #[test]
    fn decay_preserves_absolute_time_sampling() {
        let decay = Decay::new(500_000_000, 0.01);
        let start = decay.sample_scalar(0.0, 100.0, 0);
        let later = decay.sample_scalar(0.0, 100.0, 500_000_000);

        assert_eq!(start.value, 0.0);
        assert!(later.value > 0.0);
        assert!(later.velocity < start.velocity);
    }

    #[test]
    fn decay_preserves_initial_state_bits_at_zero() {
        for (from, velocity) in INITIAL_STATES {
            let sample = Decay::pointer_inertia().sample_scalar(from, velocity, 0);

            assert_eq!(sample.value.to_bits(), from.to_bits());
            assert_eq!(sample.velocity.to_bits(), velocity.to_bits());
        }
    }

    #[test]
    #[should_panic(expected = "decay initial velocity must be finite")]
    fn decay_validates_release_velocity_at_zero() {
        let _ = Decay::pointer_inertia().sample_scalar(1.0, f64::INFINITY, 0);
    }

    #[test]
    fn decay_rebased_sampling_matches_absolute_sampling() {
        let decay = Decay::new(500_000_000, 0.01);
        let first = decay.sample_scalar(-35.0, 170.0, 137_000_000);
        let rebased = decay.sample_scalar(first.value, first.velocity, 289_000_000);
        let absolute = decay.sample_scalar(-35.0, 170.0, 426_000_000);

        assert_close(rebased.value, absolute.value, 1.0e-12);
        assert_close(rebased.velocity, absolute.velocity, 1.0e-12);
    }

    #[test]
    fn decay_maximum_elapsed_time_reaches_finite_asymptote() {
        let decay = Decay::new(500_000_000, 0.01);
        let sample = decay.sample_scalar(-35.0, 170.0, TimerDuration::MAX);

        assert_close(sample.value, 50.0, 1.0e-12);
        assert_eq!(sample.velocity, 0.0);
        assert!(decay.is_at_rest(sample));
    }

    #[test]
    #[should_panic(expected = "decay time constant must be > 0")]
    fn decay_rejects_invalid_parameters() {
        let _ = Decay::new(0, 0.01);
    }

    #[test]
    #[should_panic(expected = "decay initial velocity must be finite")]
    fn decay_rejects_invalid_sample_inputs() {
        let _ = Decay::default().sample_scalar(0.0, f64::NAN, 1_000_000);
    }

    fn assert_close(actual: f64, expected: f64, tolerance: f64) {
        assert!(
            (actual - expected).abs() <= tolerance,
            "expected {expected:?}, got {actual:?} (tolerance {tolerance:?})",
        );
    }
}
