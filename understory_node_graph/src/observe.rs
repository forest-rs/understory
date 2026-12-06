// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Observer hooks for node-graph derived-state rebuilds.

use crate::invalidation::{GraphInvalidationCause, InvalidationTarget};

/// Major derived-state phases.
///
/// These are the coarse units that [`GraphComputed`](crate::GraphComputed)
/// reports to observers. They are intentionally higher level than individual
/// cache tables so hosts can log or profile rebuild work without coupling to
/// internal storage.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum DerivePhase {
    /// Recompute node bounds.
    NodeBounds,
    /// Recompute port anchors.
    PortAnchors,
    /// Recompute edge routes.
    EdgeRouting,
    /// Recompute visibility sets.
    Visibility,
    /// Recompute edge-creation preview state.
    Preview,
}

/// Whether a derive phase rebuilt everything or updated only a targeted subset.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum DeriveMode {
    /// Rebuilt the full phase across the graph.
    #[default]
    Full,
    /// Recomputed only the dirty neighborhood affected by recent edits.
    Targeted,
}

/// Lightweight derive metrics for one rebuild phase.
///
/// Counts report the entities actually touched during that phase, together with
/// whether the phase ran in [`DeriveMode::Full`] or [`DeriveMode::Targeted`]
/// mode.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DeriveMetrics {
    /// Whether this phase ran as a full rebuild or targeted incremental update.
    pub mode: DeriveMode,
    /// Number of nodes touched by this phase.
    pub nodes: usize,
    /// Number of ports touched by this phase.
    pub ports: usize,
    /// Number of edges touched by this phase.
    pub edges: usize,
}

/// Observer for invalidation and derived-state rebuild activity.
///
/// Pass an implementation to [`GraphComputed::rebuild`](crate::GraphComputed::rebuild)
/// when a host wants instrumentation without baking logging or tracing into
/// this `no_std` crate. The default method bodies do nothing, so observers can
/// implement only the callbacks they need.
pub trait GraphDeriveObserver {
    /// Called once for each pending invalidation target before derive phases run.
    fn invalidated(&mut self, _cause: GraphInvalidationCause, _target: InvalidationTarget) {}

    /// Called before a derive phase begins.
    fn derive_begin(&mut self, _phase: DerivePhase) {}

    /// Called after a derive phase completes.
    fn derive_end(&mut self, _phase: DerivePhase, _metrics: DeriveMetrics) {}
}

/// No-op observer for callers that do not need instrumentation.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoopGraphDeriveObserver;

impl GraphDeriveObserver for NoopGraphDeriveObserver {}
