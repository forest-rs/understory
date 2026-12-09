// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Derived node-graph geometry, visibility, and preview state.

use alloc::vec::Vec;
use core::cmp::Ordering;

use hashbrown::{HashMap, HashSet};
use kurbo::{Insets, Point, Rect, Vec2};

use crate::compatibility::{AllowAllPortConnections, CompatibilityDecision, PortCompatibility};
use crate::element::HitTarget;
use crate::graph::{DocChange, GraphDoc, PortDirection};
use crate::ids::{EdgeId, NodeId, PortId};
use crate::invalidation::{GraphInvalidation, GraphInvalidationCause, InvalidationTarget};
use crate::observe::{DeriveMetrics, DeriveMode, DerivePhase, GraphDeriveObserver};
use crate::projection::{GraphProjection, ProjectionChange};
use crate::revision::{ChangeDelta, Revision};
use crate::routing::{EdgeRouter, RouteContext, RoutedEdge};
use crate::session::{GraphSession, InteractionState};

const DEFAULT_PORT_HIT_RADIUS: f64 = 8.0;
const DEFAULT_EDGE_HIT_TOLERANCE: f64 = 6.0;
const DEFAULT_TARGETED_REBUILD_LIMIT: usize = 128;

/// Picking tolerances in the same view units as the pointer position.
///
/// Use this with [`GraphComputed::hit_test_view_with_options`] when ports and
/// wires should keep a consistent hit area across zoom levels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewHitTestOptions {
    /// Radius around every pickable port, in view units.
    pub port_radius: f64,
    /// Maximum distance from an edge route, in view units.
    pub edge_tolerance: f64,
}

impl Default for ViewHitTestOptions {
    /// Uses a port radius of 8 and an edge tolerance of 6 view units.
    fn default() -> Self {
        Self {
            port_radius: DEFAULT_PORT_HIT_RADIUS,
            edge_tolerance: DEFAULT_EDGE_HIT_TOLERANCE,
        }
    }
}

/// Derived geometry, visibility, and preview state for one graph view.
///
/// `GraphComputed` is intentionally explicit. Hosts call [`GraphComputed::rebuild`]
/// after mutating the graph document, projection, session, or routing policy.
/// It reads the durable [`GraphDoc`], the current [`GraphProjection`], and the
/// active [`GraphSession`], then caches the data a renderer or interaction layer
/// usually wants immediately:
/// - node bounds + port anchors,
/// - edge routes,
/// - visible node/edge sets,
/// - edge-creation preview routes,
/// - and hit-test surfaces.
///
/// `GraphComputed` tracks structural/spatial revisions separately from metadata
/// and `z_index` revisions. Metadata-only updates refresh compatibility for
/// snapped edge previews without rerouting. Edits to `z_index` refresh visibility
/// and order. Localized structural or spatial edits recompute only the affected
/// neighborhood, falling back to a full rebuild when the dirty set exceeds
/// [`GraphComputed::targeted_rebuild_limit`] or a source change log overflows.
///
/// `GraphComputed` is a cache, not an owner. If the document, projection, or
/// session changes, call `rebuild` before using query or hit-test results.
#[derive(Clone, Debug)]
pub struct GraphComputed {
    node_bounds: HashMap<NodeId, Rect>,
    port_anchors: HashMap<PortId, Point>,
    edge_routes: HashMap<EdgeId, RoutedEdge>,
    visible_nodes: Vec<NodeId>,
    visible_edges: Vec<EdgeId>,
    preview: Option<EdgePreview>,
    revision: Revision,
    initialized: bool,
    doc_topology_revision: Revision,
    doc_meta_revision: Revision,
    projection_geometry_revision: Revision,
    projection_order_revision: Revision,
    session_revision: Revision,
    targeted_rebuild_limit: usize,
    viewport_overscan: Insets,
    overscan_dirty: bool,
}

/// Derived edge-creation preview geometry.
///
/// This appears while [`InteractionState::CreateEdge`] is active. A renderer can
/// draw the route exactly like a normal edge while styling the target according
/// to whether a hovered port is compatible, and optionally displaying
/// [`EdgePreview::compatibility_reason`] when rejected.
#[derive(Clone, Debug)]
pub struct EdgePreview {
    /// Port that started the edge-creation gesture (either output or input).
    pub from: PortId,
    /// Target endpoint for the preview.
    pub target: EdgePreviewTarget,
    /// Realized route geometry for the preview edge, routed canonically from
    /// output to input.
    pub route: RoutedEdge,
    compatibility_decision: Option<CompatibilityDecision>,
}

impl EdgePreview {
    /// Returns the compatibility decision for the currently snapped candidate
    /// port, or `None` when the preview is following the pointer unsnapped.
    #[must_use]
    pub fn compatibility_decision(&self) -> Option<&CompatibilityDecision> {
        self.compatibility_decision.as_ref()
    }

    /// Returns the diagnostic rejection reason when the preview is snapped to
    /// an incompatible candidate port and the compatibility policy supplied a
    /// reason.
    #[must_use]
    pub fn compatibility_reason(&self) -> Option<&str> {
        self.compatibility_decision
            .as_ref()
            .and_then(CompatibilityDecision::reason)
    }

    /// Resolves the canonical `(output, input)` port pair when the preview is
    /// snapped to a candidate port, regardless of whether the gesture started
    /// from an output or an input port.
    ///
    /// Returns `None` when the preview is unsnapped or either port is no longer
    /// live in `doc`.
    #[must_use]
    pub fn resolved_endpoints<N, P, E>(&self, doc: &GraphDoc<N, P, E>) -> Option<(PortId, PortId)> {
        let EdgePreviewTarget::Port {
            port: candidate, ..
        } = self.target
        else {
            return None;
        };
        let from_data = doc.port(self.from)?;
        let candidate_data = doc.port(candidate)?;
        match (from_data.direction, candidate_data.direction) {
            (PortDirection::Output, PortDirection::Input) => Some((self.from, candidate)),
            (PortDirection::Input, PortDirection::Output) => Some((candidate, self.from)),
            _ => None,
        }
    }
}

/// Target endpoint for an edge-creation preview.
///
/// The preview either follows the pointer directly or snaps to a hovered input
/// port. Snapped previews carry compatibility so the UI can show allowed and
/// rejected targets without committing an edge.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum EdgePreviewTarget {
    /// Preview extends toward the current pointer in world space.
    Pointer(Point),
    /// Preview snapped to a candidate port, with compatibility status.
    Port {
        /// Candidate target port.
        port: PortId,
        /// Whether the current compatibility policy would allow connecting to this port.
        compatible: bool,
    },
}

#[derive(Clone, Debug)]
enum GeometryRebuild {
    Full,
    Targeted(TargetedGeometry),
}

#[derive(Clone, Debug, Default)]
struct TargetedGeometry {
    bounds_nodes: HashSet<NodeId>,
    anchor_nodes: HashSet<NodeId>,
    removed_ports: HashSet<PortId>,
    edges: HashSet<EdgeId>,
}

impl TargetedGeometry {
    fn is_empty(&self) -> bool {
        self.bounds_nodes.is_empty()
            && self.anchor_nodes.is_empty()
            && self.removed_ports.is_empty()
            && self.edges.is_empty()
    }

    fn total_targets(&self) -> usize {
        self.bounds_nodes.len()
            + self.anchor_nodes.len()
            + self.removed_ports.len()
            + self.edges.len()
    }

    fn include_node<N, P, E>(&mut self, doc: &GraphDoc<N, P, E>, node: NodeId) {
        self.bounds_nodes.insert(node);
        self.include_node_ports(doc, node);
    }

    fn include_node_ports<N, P, E>(&mut self, doc: &GraphDoc<N, P, E>, node: NodeId) {
        self.anchor_nodes.insert(node);
        if let Some(ports) = doc.node_ports(node) {
            for port in ports.iter().copied() {
                if let Some(edges) = doc.port_edges(port) {
                    self.edges.extend(edges.iter().copied());
                }
            }
        }
    }

    fn include_port<N, P, E>(&mut self, doc: &GraphDoc<N, P, E>, port: PortId) {
        if let Some(port_data) = doc.port(port) {
            self.anchor_nodes.insert(port_data.owner);
        } else {
            self.removed_ports.insert(port);
        }
        if let Some(edges) = doc.port_edges(port) {
            self.edges.extend(edges.iter().copied());
        }
    }

    fn include_removed_port<N, P, E>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        port: PortId,
        owner: NodeId,
    ) {
        self.removed_ports.insert(port);
        self.include_node_ports(doc, owner);
    }
}

impl Default for GraphComputed {
    fn default() -> Self {
        Self {
            node_bounds: HashMap::new(),
            port_anchors: HashMap::new(),
            edge_routes: HashMap::new(),
            visible_nodes: Vec::new(),
            visible_edges: Vec::new(),
            preview: None,
            revision: Revision::new(),
            initialized: false,
            doc_topology_revision: Revision::new(),
            doc_meta_revision: Revision::new(),
            projection_geometry_revision: Revision::new(),
            projection_order_revision: Revision::new(),
            session_revision: Revision::new(),
            targeted_rebuild_limit: DEFAULT_TARGETED_REBUILD_LIMIT,
            viewport_overscan: Insets::ZERO,
            overscan_dirty: false,
        }
    }
}

impl GraphComputed {
    /// Creates an empty computed-state cache.
    ///
    /// The first [`GraphComputed::rebuild`] performs a full derivation even when
    /// no explicit invalidation has been marked.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures viewport overscan in world units for visibility culling and
    /// returns `self`.
    ///
    /// Overscan expands the session's visible world rectangle on each side when
    /// computing [`GraphComputed::visible_nodes`] and
    /// [`GraphComputed::visible_edges`], allowing hosts to lazily materialize
    /// thumbnails, live previews, or off-screen widgets before they scroll into
    /// view. Negative or non-finite inset sides are clamped to `0.0`.
    #[must_use]
    pub fn with_viewport_overscan(mut self, overscan: Insets) -> Self {
        self.set_viewport_overscan(overscan);
        self
    }

    /// Returns the configured viewport overscan in world units.
    #[must_use]
    pub fn viewport_overscan(&self) -> Insets {
        self.viewport_overscan
    }

    /// Sets the viewport overscan in world units used by visibility culling.
    ///
    /// Negative or non-finite inset sides are clamped to `0.0`. Changing the
    /// overscan marks visibility dirty for the next [`GraphComputed::rebuild`].
    pub fn set_viewport_overscan(&mut self, overscan: Insets) {
        let sanitized = sanitize_overscan(overscan);
        if self.viewport_overscan != sanitized {
            self.viewport_overscan = sanitized;
            self.overscan_dirty = true;
        }
    }

    /// Returns the maximum combined dirty target count allowed before falling
    /// back to a full geometry rebuild.
    #[must_use]
    pub fn targeted_rebuild_limit(&self) -> usize {
        self.targeted_rebuild_limit
    }

    /// Sets the maximum combined dirty target count allowed before falling back
    /// to a full geometry rebuild.
    ///
    /// Setting this to `0` forces full geometry rebuilds whenever any geometry
    /// change occurs.
    pub fn set_targeted_rebuild_limit(&mut self, limit: usize) {
        self.targeted_rebuild_limit = limit;
    }

    /// Returns the current computed-state revision.
    ///
    /// The revision changes only when a rebuild actually runs at least one
    /// derived phase.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns the realized world-space bounds for `node`.
    ///
    /// Bounds exist only for live document nodes that also have a node view in
    /// the projection used for the most recent rebuild.
    #[must_use]
    pub fn node_bounds(&self, node: NodeId) -> Option<Rect> {
        self.node_bounds.get(&node).copied()
    }

    /// Returns the realized world-space anchor position for `port`.
    ///
    /// Anchors are derived from the owning node's rectangle, the port direction,
    /// sibling port order, and optional [`PortView`](crate::PortView) offset.
    #[must_use]
    pub fn port_anchor(&self, port: PortId) -> Option<Point> {
        self.port_anchors.get(&port).copied()
    }

    /// Returns the realized route geometry for `edge`.
    ///
    /// Hidden edges and edges with missing endpoint anchors do not have routes.
    #[must_use]
    pub fn edge_route(&self, edge: EdgeId) -> Option<&RoutedEdge> {
        self.edge_routes.get(&edge)
    }

    /// Routes an ephemeral overlay edge between two live port anchors without
    /// mutating [`GraphDoc`].
    ///
    /// Returns `None` if either port does not currently have a computed anchor.
    /// This calls [`EdgeRouter::route`] with `edge: None`, making it suitable
    /// for host-rendered overlays such as provisional links, dynamic
    /// dependencies, or provenance paths.
    #[must_use]
    pub fn route_ephemeral_edge<R>(
        &self,
        output: PortId,
        input: PortId,
        router: &R,
    ) -> Option<RoutedEdge>
    where
        R: EdgeRouter,
    {
        let output_anchor = self.port_anchor(output)?;
        let input_anchor = self.port_anchor(input)?;
        Some(router.route(
            None,
            &RouteContext {
                output_anchor,
                input_anchor,
            },
        ))
    }

    /// Returns the currently visible nodes in back-to-front draw order
    /// (`z_index`, then stable [`NodeId`]).
    ///
    /// Visibility is derived from intersection with the session viewport
    /// expanded by [`GraphComputed::viewport_overscan`]. The ordering matches
    /// painter's order so the last node in the slice is topmost for hit
    /// testing.
    #[must_use]
    pub fn visible_nodes(&self) -> &[NodeId] {
        &self.visible_nodes
    }

    /// Returns the currently visible edges in back-to-front draw order
    /// (`z_index`, then stable [`EdgeId`]).
    ///
    /// Edges are visible when their routed bounds intersect the session
    /// viewport expanded by [`GraphComputed::viewport_overscan`]. The ordering
    /// matches painter's order so the last edge in the slice is topmost for
    /// equal-distance hit testing.
    #[must_use]
    pub fn visible_edges(&self) -> &[EdgeId] {
        &self.visible_edges
    }

    /// Returns the current edge-creation preview, if any.
    ///
    /// The preview is rebuilt from session interaction and hover state. It is
    /// `None` outside an edge-creation gesture or when the source port no longer
    /// has a computed anchor.
    #[must_use]
    pub fn preview(&self) -> Option<&EdgePreview> {
        self.preview.as_ref()
    }

    /// Rebuilds derived state when source revisions or invalidation changed.
    ///
    /// This uses [`AllowAllPortConnections`] for edge-preview compatibility. It
    /// is appropriate for viewers or editors that validate connections later.
    /// Editors that need live type/socket feedback should use
    /// [`GraphComputed::rebuild_with_compatibility`].
    ///
    /// Returns `true` when any derived phase ran. When work runs, the relevant
    /// invalidation causes are cleared from `invalidation`.
    pub fn rebuild<N, P, E, NV, PV, EV, R, O>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        session: &GraphSession,
        invalidation: &mut GraphInvalidation,
        router: &R,
        observer: &mut O,
    ) -> bool
    where
        R: EdgeRouter,
        O: GraphDeriveObserver,
    {
        self.rebuild_with_compatibility(
            doc,
            projection,
            session,
            invalidation,
            router,
            &AllowAllPortConnections,
            observer,
        )
    }

    /// Rebuilds derived state using a host-defined connection compatibility policy.
    ///
    /// The compatibility policy is used only for edge-preview snapping. Semantic
    /// edge insertion remains explicit through [`GraphDoc::add_edge_with`].
    /// This split lets a host show rejected targets during a drag without
    /// mutating the document.
    ///
    /// The observer receives invalidation notifications before any derive phase
    /// runs, then phase begin/end callbacks for phases that actually rebuild.
    pub fn rebuild_with_compatibility<N, P, E, NV, PV, EV, R, C, O>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        session: &GraphSession,
        invalidation: &mut GraphInvalidation,
        router: &R,
        compatibility: &C,
        observer: &mut O,
    ) -> bool
    where
        R: EdgeRouter,
        C: PortCompatibility<N, P, E>,
        O: GraphDeriveObserver,
    {
        for cause in [
            GraphInvalidationCause::Graph,
            GraphInvalidationCause::Projection,
            GraphInvalidationCause::Session,
            GraphInvalidationCause::Viewport,
            GraphInvalidationCause::Routing,
            GraphInvalidationCause::Visibility,
            GraphInvalidationCause::Presentation,
        ] {
            for target in invalidation.iter(cause) {
                observer.invalidated(cause, target);
            }
        }

        let geometry_plan = self.geometry_rebuild_plan(doc, invalidation, projection);
        let geometry_dirty = geometry_plan.is_some();
        let order_dirty = self.projection_order_revision != projection.order_revision();
        let visibility_dirty = geometry_dirty
            || order_dirty
            || self.overscan_dirty
            || !self.initialized
            || self.session_revision != session.revision()
            || invalidation.has_cause(GraphInvalidationCause::Session)
            || invalidation.has_cause(GraphInvalidationCause::Viewport)
            || invalidation.has_cause(GraphInvalidationCause::Visibility);
        let preview_route_dirty = visibility_dirty
            && (self.preview.is_some()
                || matches!(session.interaction(), InteractionState::CreateEdge { .. }));
        let doc_meta_revision = doc.meta_revision();
        let preview_compatibility_dirty = self.doc_meta_revision != doc_meta_revision
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| matches!(preview.target, EdgePreviewTarget::Port { .. }));
        let preview_dirty = preview_route_dirty || preview_compatibility_dirty;

        if let Some(geometry_plan) = geometry_plan {
            match &geometry_plan {
                GeometryRebuild::Full => {
                    observer.derive_begin(DerivePhase::NodeBounds);
                    let touched_nodes = self.rebuild_node_bounds(doc, projection);
                    observer.derive_end(
                        DerivePhase::NodeBounds,
                        DeriveMetrics {
                            mode: DeriveMode::Full,
                            nodes: touched_nodes,
                            ports: 0,
                            edges: 0,
                        },
                    );

                    observer.derive_begin(DerivePhase::PortAnchors);
                    let (touched_nodes, touched_ports) = self.rebuild_port_anchors(doc, projection);
                    observer.derive_end(
                        DerivePhase::PortAnchors,
                        DeriveMetrics {
                            mode: DeriveMode::Full,
                            nodes: touched_nodes,
                            ports: touched_ports,
                            edges: 0,
                        },
                    );

                    observer.derive_begin(DerivePhase::EdgeRouting);
                    let touched_edges = self.rebuild_edge_routes(doc, projection, router);
                    observer.derive_end(
                        DerivePhase::EdgeRouting,
                        DeriveMetrics {
                            mode: DeriveMode::Full,
                            nodes: 0,
                            ports: 0,
                            edges: touched_edges,
                        },
                    );
                }
                GeometryRebuild::Targeted(targets) => {
                    if !targets.bounds_nodes.is_empty() {
                        observer.derive_begin(DerivePhase::NodeBounds);
                        let touched_nodes =
                            self.rebuild_node_bounds_targeted(doc, projection, targets);
                        observer.derive_end(
                            DerivePhase::NodeBounds,
                            DeriveMetrics {
                                mode: DeriveMode::Targeted,
                                nodes: touched_nodes,
                                ports: 0,
                                edges: 0,
                            },
                        );
                    }

                    if !targets.anchor_nodes.is_empty() || !targets.removed_ports.is_empty() {
                        observer.derive_begin(DerivePhase::PortAnchors);
                        let (touched_nodes, touched_ports) =
                            self.rebuild_port_anchors_targeted(doc, projection, targets);
                        observer.derive_end(
                            DerivePhase::PortAnchors,
                            DeriveMetrics {
                                mode: DeriveMode::Targeted,
                                nodes: touched_nodes,
                                ports: touched_ports,
                                edges: 0,
                            },
                        );
                    }

                    if !targets.edges.is_empty() {
                        observer.derive_begin(DerivePhase::EdgeRouting);
                        let touched_edges =
                            self.rebuild_edge_routes_targeted(doc, projection, router, targets);
                        observer.derive_end(
                            DerivePhase::EdgeRouting,
                            DeriveMetrics {
                                mode: DeriveMode::Targeted,
                                nodes: 0,
                                ports: 0,
                                edges: touched_edges,
                            },
                        );
                    }
                }
            }
        }

        if visibility_dirty {
            observer.derive_begin(DerivePhase::Visibility);
            self.rebuild_visibility(projection, session);
            self.overscan_dirty = false;
            observer.derive_end(
                DerivePhase::Visibility,
                DeriveMetrics {
                    mode: DeriveMode::Full,
                    nodes: self.node_bounds.len(),
                    ports: 0,
                    edges: self.edge_routes.len(),
                },
            );
        }

        if preview_dirty {
            observer.derive_begin(DerivePhase::Preview);
            let preview_metrics = if preview_route_dirty {
                self.rebuild_preview(doc, session, router, compatibility)
            } else {
                self.refresh_preview_compatibility(doc, compatibility)
            };
            observer.derive_end(DerivePhase::Preview, preview_metrics);
        }
        self.doc_meta_revision = doc_meta_revision;

        let rebuilt = geometry_dirty || visibility_dirty || preview_dirty;
        if rebuilt {
            self.initialized = true;
            self.doc_topology_revision = doc.topology_revision();
            self.projection_geometry_revision = projection.geometry_revision();
            self.projection_order_revision = projection.order_revision();
            self.session_revision = session.revision();
            self.revision.bump();
        }

        if geometry_dirty {
            invalidation.clear(GraphInvalidationCause::Graph);
            invalidation.clear(GraphInvalidationCause::Projection);
            invalidation.clear(GraphInvalidationCause::Routing);
        }
        if visibility_dirty {
            invalidation.clear(GraphInvalidationCause::Session);
            invalidation.clear(GraphInvalidationCause::Viewport);
            invalidation.clear(GraphInvalidationCause::Visibility);
        }
        rebuilt
    }

    fn geometry_rebuild_plan<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        invalidation: &GraphInvalidation,
        projection: &GraphProjection<NV, PV, EV>,
    ) -> Option<GeometryRebuild> {
        if !self.initialized {
            return Some(GeometryRebuild::Full);
        }

        let mut targets = TargetedGeometry::default();
        let mut any_change = false;

        match doc.topology_changes_since(self.doc_topology_revision) {
            ChangeDelta::Unchanged => {}
            ChangeDelta::Overflow => return Some(GeometryRebuild::Full),
            ChangeDelta::Changes(changes) => {
                any_change = true;
                for (_, change) in changes {
                    match *change {
                        DocChange::Node(node) => targets.include_node(doc, node),
                        DocChange::NodePorts(node) => targets.include_node_ports(doc, node),
                        DocChange::PortRemoved { port, owner } => {
                            targets.include_removed_port(doc, port, owner);
                        }
                        DocChange::Edge(edge) => {
                            targets.edges.insert(edge);
                        }
                    }
                }
            }
        }

        match projection.geometry_changes_since(self.projection_geometry_revision) {
            ChangeDelta::Unchanged => {}
            ChangeDelta::Overflow => return Some(GeometryRebuild::Full),
            ChangeDelta::Changes(changes) => {
                any_change = true;
                for (_, change) in changes {
                    match *change {
                        ProjectionChange::Node(node) => targets.include_node(doc, node),
                        ProjectionChange::Port(port) => targets.include_port(doc, port),
                        ProjectionChange::Edge(edge) => {
                            targets.edges.insert(edge);
                        }
                    }
                }
            }
        }

        let has_geometry_cause = invalidation.has_cause(GraphInvalidationCause::Graph)
            || invalidation.has_cause(GraphInvalidationCause::Projection)
            || invalidation.has_cause(GraphInvalidationCause::Routing);
        if has_geometry_cause {
            any_change = true;
            if !Self::collect_targeted_geometry(doc, invalidation, &mut targets) {
                return Some(GeometryRebuild::Full);
            }
        }

        if !any_change {
            return None;
        }

        if targets.is_empty() || targets.total_targets() > self.targeted_rebuild_limit {
            Some(GeometryRebuild::Full)
        } else {
            Some(GeometryRebuild::Targeted(targets))
        }
    }

    fn collect_targeted_geometry<N, P, E>(
        doc: &GraphDoc<N, P, E>,
        invalidation: &GraphInvalidation,
        targets: &mut TargetedGeometry,
    ) -> bool {
        for cause in [
            GraphInvalidationCause::Graph,
            GraphInvalidationCause::Projection,
            GraphInvalidationCause::Routing,
        ] {
            for target in invalidation.iter(cause) {
                match target {
                    InvalidationTarget::Graph
                    | InvalidationTarget::Projection
                    | InvalidationTarget::Session
                    | InvalidationTarget::Viewport => return false,
                    InvalidationTarget::Node(node) => {
                        targets.include_node(doc, node);
                    }
                    InvalidationTarget::Port(port) => {
                        targets.include_port(doc, port);
                    }
                    InvalidationTarget::Edge(edge) => {
                        targets.edges.insert(edge);
                    }
                }
            }
        }
        true
    }

    /// Returns the topmost hit target at `world_point`, if any.
    ///
    /// Use this when pointer coordinates have already been converted into graph
    /// world space, or when testing generated geometry without a viewport.
    ///
    /// Hit precedence is:
    /// - ports, ordered by nearest anchor then highest stable id,
    /// - nodes, ordered by highest `z_index` then highest stable id,
    /// - edges, ordered by highest `z_index`, nearest route, then highest stable id.
    #[must_use]
    pub fn hit_test_world<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        world_point: Point,
    ) -> Option<HitTarget> {
        self.hit_test_with_radii_squared(
            doc,
            projection,
            world_point,
            None,
            DEFAULT_EDGE_HIT_TOLERANCE * DEFAULT_EDGE_HIT_TOLERANCE,
        )
    }

    /// Returns the topmost hit target at `view_point`, if any.
    ///
    /// This converts `view_point` through [`GraphSession::viewport`] and then
    /// delegates to [`GraphComputed::hit_test_world`].
    #[must_use]
    pub fn hit_test_view<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        session: &GraphSession,
        view_point: Point,
    ) -> Option<HitTarget> {
        let world_point = session.viewport().view_to_world_point(view_point);
        self.hit_test_world(doc, projection, world_point)
    }

    /// Picks at `view_point` with distances measured in view units.
    ///
    /// Uses the supplied uniform port radius and edge tolerance with the same
    /// hit precedence as [`GraphComputed::hit_test_world`]. Node body hits use
    /// the projected bounds. Use [`GraphComputed::hit_test_view`] to pick with
    /// per-port radii from the projection in world units.
    ///
    /// Returns `None` for non-finite coordinates, negative tolerances, or
    /// tolerances that cannot be represented as finite squared distances in
    /// world space.
    #[must_use]
    pub fn hit_test_view_with_options<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        session: &GraphSession,
        view_point: Point,
        options: ViewHitTestOptions,
    ) -> Option<HitTarget> {
        if options.port_radius < 0.0 || options.edge_tolerance < 0.0 {
            return None;
        }
        let viewport = session.viewport();
        let world_point = viewport.view_to_world_point(view_point);
        let world_radii =
            viewport.view_to_world_vec(Vec2::new(options.port_radius, options.edge_tolerance));
        let port_radius_squared = world_radii.x * world_radii.x;
        let edge_tolerance_squared = world_radii.y * world_radii.y;
        if !world_point.is_finite()
            || !port_radius_squared.is_finite()
            || !edge_tolerance_squared.is_finite()
        {
            return None;
        }
        self.hit_test_with_radii_squared(
            doc,
            projection,
            world_point,
            Some(port_radius_squared),
            edge_tolerance_squared,
        )
    }

    fn hit_test_with_radii_squared<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        world_point: Point,
        port_radius_squared: Option<f64>,
        edge_tolerance_squared: f64,
    ) -> Option<HitTarget> {
        self.hit_test_port(doc, projection, world_point, port_radius_squared)
            .or_else(|| self.hit_test_node(projection, world_point))
            .or_else(|| self.hit_test_edge(projection, world_point, edge_tolerance_squared))
    }

    fn rebuild_node_bounds<N, P, E, NV, PV, EV>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
    ) -> usize {
        self.node_bounds.clear();
        let mut touched_nodes = 0_usize;
        for (node, _) in doc.iter_nodes() {
            touched_nodes += 1;
            if let Some(view) = projection.node_view(node) {
                self.node_bounds.insert(node, view.effective_rect());
            }
        }
        touched_nodes
    }

    fn rebuild_node_bounds_targeted<N, P, E, NV, PV, EV>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        targets: &TargetedGeometry,
    ) -> usize {
        let mut touched_nodes = 0_usize;
        for node in targets.bounds_nodes.iter().copied() {
            touched_nodes += 1;
            if !doc.contains_node(node) {
                self.node_bounds.remove(&node);
                continue;
            }
            match projection.node_view(node) {
                Some(view) => {
                    self.node_bounds.insert(node, view.effective_rect());
                }
                None => {
                    self.node_bounds.remove(&node);
                }
            }
        }
        touched_nodes
    }

    fn rebuild_port_anchors<N, P, E, NV, PV, EV>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
    ) -> (usize, usize) {
        self.port_anchors.clear();
        let mut touched_nodes = 0_usize;
        let mut touched_ports = 0_usize;

        for (node, _) in doc.iter_nodes() {
            touched_nodes += 1;
            touched_ports += self.update_port_anchors_for_node(doc, projection, node);
        }
        (touched_nodes, touched_ports)
    }

    fn rebuild_port_anchors_targeted<N, P, E, NV, PV, EV>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        targets: &TargetedGeometry,
    ) -> (usize, usize) {
        let mut touched_ports = 0_usize;
        for port in &targets.removed_ports {
            if self.port_anchors.remove(port).is_some() {
                touched_ports += 1;
            }
        }
        let mut touched_nodes = 0_usize;
        for node in targets.anchor_nodes.iter().copied() {
            touched_nodes += 1;
            touched_ports += self.update_port_anchors_for_node(doc, projection, node);
        }
        (touched_nodes, touched_ports)
    }

    fn rebuild_edge_routes<N, P, E, NV, PV, EV, R>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        router: &R,
    ) -> usize
    where
        R: EdgeRouter,
    {
        self.edge_routes.clear();
        let mut touched_edges = 0_usize;
        for (edge, edge_data) in doc.iter_edges() {
            touched_edges += 1;
            if matches!(projection.edge_view(edge), Some(view) if view.hidden) {
                continue;
            }
            let Some(output_anchor) = self.port_anchors.get(&edge_data.output).copied() else {
                continue;
            };
            let Some(input_anchor) = self.port_anchors.get(&edge_data.input).copied() else {
                continue;
            };
            let route = router.route(
                Some(edge),
                &RouteContext {
                    output_anchor,
                    input_anchor,
                },
            );
            self.edge_routes.insert(edge, route);
        }
        touched_edges
    }

    fn rebuild_edge_routes_targeted<N, P, E, NV, PV, EV, R>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        router: &R,
        targets: &TargetedGeometry,
    ) -> usize
    where
        R: EdgeRouter,
    {
        let mut touched_edges = 0_usize;
        for edge in targets.edges.iter().copied() {
            touched_edges += 1;
            self.update_edge_route(doc, projection, router, edge);
        }
        touched_edges
    }

    fn rebuild_visibility<NV, PV, EV>(
        &mut self,
        projection: &GraphProjection<NV, PV, EV>,
        session: &GraphSession,
    ) {
        let visible_world = expand_rect(session.visible_world_rect(), self.viewport_overscan);

        self.visible_nodes.clear();
        self.visible_nodes.extend(
            self.node_bounds
                .iter()
                .filter_map(|(node, bounds)| intersects(*bounds, visible_world).then_some(*node)),
        );
        self.visible_nodes.sort_by_key(|node| {
            let z_index = projection.node_view(*node).map_or(0, |view| view.z_index);
            (z_index, *node)
        });

        self.visible_edges.clear();
        self.visible_edges.extend(
            self.edge_routes.iter().filter_map(|(edge, route)| {
                intersects(route.bounds, visible_world).then_some(*edge)
            }),
        );
        self.visible_edges.sort_by_key(|edge| {
            let z_index = projection.edge_view(*edge).map_or(0, |view| view.z_index);
            (z_index, *edge)
        });
    }

    fn update_port_anchors_for_node<N, P, E, NV, PV, EV>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        node: NodeId,
    ) -> usize {
        let Some(ports) = doc.node_ports(node) else {
            return 0;
        };
        let Some(node_view) = projection.node_view(node) else {
            let mut removed = 0_usize;
            for port in ports {
                if self.port_anchors.remove(port).is_some() {
                    removed += 1;
                }
            }
            return removed;
        };

        if node_view.collapsed {
            let rect = node_view.effective_rect();
            let mid_y = rect.y0 + rect.height() * 0.5;
            let mut touched_ports = 0_usize;
            for port in ports.iter().copied() {
                let Some(port_data) = doc.port(port) else {
                    if self.port_anchors.remove(&port).is_some() {
                        touched_ports += 1;
                    }
                    continue;
                };
                let x = match port_data.direction {
                    PortDirection::Input => rect.x0,
                    PortDirection::Output => rect.x1,
                };
                self.port_anchors.insert(port, Point::new(x, mid_y));
                touched_ports += 1;
            }
            return touched_ports;
        }

        let input_count = ports
            .iter()
            .filter(|port| matches!(doc.port(**port), Some(data) if data.direction == PortDirection::Input))
            .count();
        let output_count = ports
            .iter()
            .filter(|port| matches!(doc.port(**port), Some(data) if data.direction == PortDirection::Output))
            .count();
        let mut input_index = 0_usize;
        let mut output_index = 0_usize;
        let mut touched_ports = 0_usize;

        for port in ports.iter().copied() {
            let Some(port_data) = doc.port(port) else {
                if self.port_anchors.remove(&port).is_some() {
                    touched_ports += 1;
                }
                continue;
            };
            let port_view = projection.port_view(port);
            let offset = port_view.map_or(Vec2::ZERO, |view| view.anchor_offset);
            let (count, index, x) = match port_data.direction {
                PortDirection::Input => {
                    input_index += 1;
                    (input_count, input_index, node_view.origin.x)
                }
                PortDirection::Output => {
                    output_index += 1;
                    (
                        output_count,
                        output_index,
                        node_view.origin.x + node_view.size.width,
                    )
                }
            };
            let y = distributed_edge(node_view.origin.y, node_view.size.height, index, count);
            self.port_anchors.insert(port, Point::new(x, y) + offset);
            touched_ports += 1;
        }
        touched_ports
    }

    fn update_edge_route<N, P, E, NV, PV, EV, R>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        router: &R,
        edge: EdgeId,
    ) where
        R: EdgeRouter,
    {
        if matches!(projection.edge_view(edge), Some(view) if view.hidden) {
            self.edge_routes.remove(&edge);
            return;
        }
        let Some(edge_data) = doc.edge(edge) else {
            self.edge_routes.remove(&edge);
            return;
        };
        let Some(output_anchor) = self.port_anchors.get(&edge_data.output).copied() else {
            self.edge_routes.remove(&edge);
            return;
        };
        let Some(input_anchor) = self.port_anchors.get(&edge_data.input).copied() else {
            self.edge_routes.remove(&edge);
            return;
        };
        let route = router.route(
            Some(edge),
            &RouteContext {
                output_anchor,
                input_anchor,
            },
        );
        self.edge_routes.insert(edge, route);
    }

    fn hit_test_port<N, P, E, NV, PV, EV>(
        &self,
        doc: &GraphDoc<N, P, E>,
        projection: &GraphProjection<NV, PV, EV>,
        world_point: Point,
        port_radius_squared: Option<f64>,
    ) -> Option<HitTarget> {
        let mut best: Option<(PortId, f64)> = None;

        for (port, anchor) in &self.port_anchors {
            if let Some(port_data) = doc.port(*port)
                && projection
                    .node_view(port_data.owner)
                    .is_some_and(|view| view.collapsed)
            {
                continue;
            }
            let radius_squared = port_radius_squared.unwrap_or_else(|| {
                let radius = projection
                    .port_view(*port)
                    .map_or(DEFAULT_PORT_HIT_RADIUS, |view| view.hit_radius);
                radius * radius
            });
            let distance_sq = distance_sq(world_point, *anchor);
            if distance_sq > radius_squared {
                continue;
            }

            match best {
                Some((best_port, best_distance_sq))
                    if !port_hit_precedes(*port, distance_sq, best_port, best_distance_sq) => {}
                _ => best = Some((*port, distance_sq)),
            }
        }

        best.map(|(port, _)| {
            debug_assert!(
                doc.contains_port(port),
                "computed port hit must refer to a live port"
            );
            HitTarget::Port(port)
        })
    }

    fn hit_test_node<NV, PV, EV>(
        &self,
        projection: &GraphProjection<NV, PV, EV>,
        world_point: Point,
    ) -> Option<HitTarget> {
        let mut best: Option<(NodeId, i32)> = None;

        for (node, bounds) in &self.node_bounds {
            if !bounds.contains(world_point) {
                continue;
            }
            let z_index = projection.node_view(*node).map_or(0, |view| view.z_index);
            match best {
                Some((best_node, best_z)) if (z_index, *node) <= (best_z, best_node) => {}
                _ => best = Some((*node, z_index)),
            }
        }

        best.map(|(node, _)| HitTarget::Node(node))
    }

    fn hit_test_edge<NV, PV, EV>(
        &self,
        projection: &GraphProjection<NV, PV, EV>,
        world_point: Point,
        edge_tolerance_squared: f64,
    ) -> Option<HitTarget> {
        let mut best: Option<(EdgeId, i32, f64)> = None;

        for (edge, route) in &self.edge_routes {
            let distance_sq = polyline_distance_sq(world_point, &route.points);
            if distance_sq > edge_tolerance_squared {
                continue;
            }

            let z_index = projection.edge_view(*edge).map_or(0, |view| view.z_index);
            match best {
                Some((best_edge, best_z, best_distance_sq))
                    if !edge_hit_precedes(
                        *edge,
                        z_index,
                        distance_sq,
                        best_edge,
                        best_z,
                        best_distance_sq,
                    ) => {}
                _ => best = Some((*edge, z_index, distance_sq)),
            }
        }

        best.map(|(edge, _, _)| HitTarget::Edge(edge))
    }

    fn rebuild_preview<N, P, E, R, C>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        session: &GraphSession,
        router: &R,
        compatibility: &C,
    ) -> DeriveMetrics
    where
        R: EdgeRouter,
        C: PortCompatibility<N, P, E>,
    {
        let &InteractionState::CreateEdge { from, pointer } = session.interaction() else {
            self.preview = None;
            return DeriveMetrics {
                mode: DeriveMode::Targeted,
                nodes: 0,
                ports: 0,
                edges: 0,
            };
        };

        let Some(from_data) = doc.port(from) else {
            self.preview = None;
            return DeriveMetrics {
                mode: DeriveMode::Targeted,
                nodes: 0,
                ports: 0,
                edges: 0,
            };
        };

        let Some(from_anchor) = self.port_anchors.get(&from).copied() else {
            self.preview = None;
            return DeriveMetrics {
                mode: DeriveMode::Targeted,
                nodes: 0,
                ports: 0,
                edges: 0,
            };
        };

        let pointer_world = session.viewport().view_to_world_point(pointer);
        let snapped_target = match session.hover() {
            Some(HitTarget::Port(port)) if port != from => {
                self.preview_target(doc, from, from_data.direction, port, compatibility)
            }
            _ => None,
        };

        let (target, other_anchor, compatibility_decision, touched_ports) = match snapped_target {
            Some((port, decision)) => {
                let compatible = decision.is_compatible();
                let anchor = self
                    .port_anchors
                    .get(&port)
                    .copied()
                    .unwrap_or(pointer_world);
                (
                    EdgePreviewTarget::Port { port, compatible },
                    anchor,
                    Some(decision),
                    2,
                )
            }
            None => (
                EdgePreviewTarget::Pointer(pointer_world),
                pointer_world,
                None,
                1,
            ),
        };

        let (output_anchor, input_anchor) = match from_data.direction {
            PortDirection::Output => (from_anchor, other_anchor),
            PortDirection::Input => (other_anchor, from_anchor),
        };

        let route = router.route(
            None,
            &RouteContext {
                output_anchor,
                input_anchor,
            },
        );
        self.preview = Some(EdgePreview {
            from,
            target,
            route,
            compatibility_decision,
        });
        DeriveMetrics {
            mode: DeriveMode::Targeted,
            nodes: 0,
            ports: touched_ports,
            edges: 1,
        }
    }

    fn preview_target<N, P, E, C>(
        &self,
        doc: &GraphDoc<N, P, E>,
        from: PortId,
        from_direction: PortDirection,
        port: PortId,
        compatibility: &C,
    ) -> Option<(PortId, CompatibilityDecision)>
    where
        C: PortCompatibility<N, P, E>,
    {
        let candidate = doc.port(port)?;
        let (output, input) = match (from_direction, candidate.direction) {
            (PortDirection::Output, PortDirection::Input) => (from, port),
            (PortDirection::Input, PortDirection::Output) => (port, from),
            _ => return None,
        };
        let decision = doc.check_connect_with(output, input, compatibility).ok()?;
        Some((port, decision))
    }

    fn refresh_preview_compatibility<N, P, E, C>(
        &mut self,
        doc: &GraphDoc<N, P, E>,
        compatibility: &C,
    ) -> DeriveMetrics
    where
        C: PortCompatibility<N, P, E>,
    {
        let mut metrics = DeriveMetrics {
            mode: DeriveMode::Targeted,
            ..DeriveMetrics::default()
        };
        if let Some(preview) = &mut self.preview
            && let Some((output, input)) = preview.resolved_endpoints(doc)
            && let EdgePreviewTarget::Port { compatible, .. } = &mut preview.target
            && let Ok(decision) = doc.check_connect_with(output, input, compatibility)
        {
            *compatible = decision.is_compatible();
            preview.compatibility_decision = Some(decision);
            metrics.ports = 2;
        }
        metrics
    }
}

fn sanitize_overscan_side(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

fn sanitize_overscan(overscan: Insets) -> Insets {
    Insets::new(
        sanitize_overscan_side(overscan.x0),
        sanitize_overscan_side(overscan.y0),
        sanitize_overscan_side(overscan.x1),
        sanitize_overscan_side(overscan.y1),
    )
}

fn expand_rect(rect: Rect, overscan: Insets) -> Rect {
    Rect::new(
        rect.x0 - overscan.x0,
        rect.y0 - overscan.y0,
        rect.x1 + overscan.x1,
        rect.y1 + overscan.y1,
    )
}

fn intersects(a: Rect, b: Rect) -> bool {
    a.x0 <= b.x1 && a.x1 >= b.x0 && a.y0 <= b.y1 && a.y1 >= b.y0
}

fn distributed_edge(origin: f64, extent: f64, index: usize, count: usize) -> f64 {
    if count == 0 {
        return origin + extent * 0.5;
    }
    let step = extent / (count as f64 + 1.0);
    origin + step * index as f64
}

fn distance_sq(a: Point, b: Point) -> f64 {
    let delta = a - b;
    delta.x * delta.x + delta.y * delta.y
}

fn polyline_distance_sq(point: Point, points: &[Point]) -> f64 {
    match points {
        [] => f64::INFINITY,
        [only] => distance_sq(point, *only),
        _ => points
            .windows(2)
            .map(|segment| segment_distance_sq(point, segment[0], segment[1]))
            .fold(f64::INFINITY, f64::min),
    }
}

fn segment_distance_sq(point: Point, start: Point, end: Point) -> f64 {
    let segment = end - start;
    let to_point = point - start;
    let length_sq = segment.x * segment.x + segment.y * segment.y;
    if length_sq <= f64::EPSILON {
        return distance_sq(point, start);
    }
    let t = ((to_point.x * segment.x) + (to_point.y * segment.y)) / length_sq;
    let t = t.clamp(0.0, 1.0);
    let closest = start + segment * t;
    distance_sq(point, closest)
}

fn edge_hit_precedes(
    edge: EdgeId,
    z_index: i32,
    distance_sq: f64,
    best_edge: EdgeId,
    best_z: i32,
    best_distance_sq: f64,
) -> bool {
    if z_index != best_z {
        return z_index > best_z;
    }
    match distance_sq.total_cmp(&best_distance_sq) {
        Ordering::Less => true,
        Ordering::Equal => edge > best_edge,
        Ordering::Greater => false,
    }
}

fn port_hit_precedes(
    port: PortId,
    distance_sq: f64,
    best_port: PortId,
    best_distance_sq: f64,
) -> bool {
    match distance_sq.total_cmp(&best_distance_sq) {
        Ordering::Less => true,
        Ordering::Equal => port > best_port,
        Ordering::Greater => false,
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec;
    use core::cell::Cell;

    use kurbo::{Point, Rect, Size, Vec2};

    use super::{EdgePreviewTarget, GraphComputed, ViewHitTestOptions};
    use crate::compatibility::{ConnectionContext, PortCompatibility};
    use crate::element::HitTarget;
    use crate::graph::{GraphDoc, NodeData, PortDirection};
    use crate::invalidation::{GraphInvalidation, GraphInvalidationCause, InvalidationTarget};
    use crate::observe::NoopGraphDeriveObserver;
    use crate::projection::{EdgeView, GraphProjection, NodeView, PortView};
    use crate::routing::{EdgeRouter, RouteContext, RoutedEdge, StraightEdgeRouter};
    use crate::session::GraphSession;

    struct CountingRouter {
        calls: Cell<usize>,
    }

    impl CountingRouter {
        fn new() -> Self {
            Self {
                calls: Cell::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.get()
        }
    }

    impl EdgeRouter for CountingRouter {
        fn route(&self, edge: Option<crate::ids::EdgeId>, cx: &RouteContext) -> RoutedEdge {
            self.calls.set(self.calls.get() + 1);
            StraightEdgeRouter.route(edge, cx)
        }
    }

    #[test]
    fn rebuilds_geometry_visibility_and_hit_testing() {
        let mut doc = GraphDoc::<&'static str, &'static str, ()>::new();
        let left = doc.add_node(NodeData { meta: "left" });
        let right = doc.add_node(NodeData { meta: "right" });

        let left_out = doc
            .add_port(left, PortDirection::Output, "out")
            .expect("node exists");
        let right_in = doc
            .add_port(right, PortDirection::Input, "in")
            .expect("node exists");
        let edge = doc
            .add_edge(left_out, right_in, ())
            .expect("directions match");

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            left,
            NodeView::new(Point::new(20.0, 20.0), Size::new(100.0, 60.0), ()),
        );
        projection.set_node_view(
            right,
            NodeView::new(Point::new(220.0, 20.0), Size::new(100.0, 60.0), ()),
        );
        let mut right_in_view = PortView::new(());
        right_in_view.anchor_offset = Vec2::new(0.0, -6.0);
        projection.set_port_view(right_in, right_in_view);

        let session = GraphSession::new(Rect::new(0.0, 0.0, 180.0, 120.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let mut observer = NoopGraphDeriveObserver;

        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(computed.visible_nodes(), &[left]);
        assert_eq!(computed.visible_edges(), &[edge]);

        let left_bounds = computed.node_bounds(left).expect("node view exists");
        assert_eq!(
            left_bounds,
            Rect::from_origin_size((20.0, 20.0), (100.0, 60.0))
        );

        let left_out_anchor = computed.port_anchor(left_out).expect("anchor exists");
        assert_eq!(left_out_anchor, Point::new(120.0, 50.0));
        let right_in_anchor = computed.port_anchor(right_in).expect("anchor exists");
        assert_eq!(right_in_anchor, Point::new(220.0, 44.0));

        let route = computed.edge_route(edge).expect("route exists");
        assert_eq!(route.points, vec![left_out_anchor, right_in_anchor]);

        assert_eq!(
            computed.hit_test_world(&doc, &projection, left_out_anchor),
            Some(HitTarget::Port(left_out))
        );
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(30.0, 30.0)),
            Some(HitTarget::Node(left))
        );
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(170.0, 47.0)),
            Some(HitTarget::Edge(edge))
        );
    }

    #[test]
    fn unmarked_projection_changes_are_tracked_incrementally() {
        let mut doc = GraphDoc::<(), (), ()>::new();
        let a = doc.add_node(NodeData { meta: () });
        let b = doc.add_node(NodeData { meta: () });
        let c = doc.add_node(NodeData { meta: () });
        let d = doc.add_node(NodeData { meta: () });
        let e = doc.add_node(NodeData { meta: () });

        let a_out = doc.add_port(a, PortDirection::Output, ()).unwrap();
        let b_in = doc.add_port(b, PortDirection::Input, ()).unwrap();
        let b_out = doc.add_port(b, PortDirection::Output, ()).unwrap();
        let c_in = doc.add_port(c, PortDirection::Input, ()).unwrap();
        let d_out = doc.add_port(d, PortDirection::Output, ()).unwrap();
        let e_in = doc.add_port(e, PortDirection::Input, ()).unwrap();

        let ab = doc.add_edge(a_out, b_in, ()).unwrap();
        let bc = doc.add_edge(b_out, c_in, ()).unwrap();
        let de = doc.add_edge(d_out, e_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            a,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            b,
            NodeView::new(Point::new(140.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            c,
            NodeView::new(Point::new(280.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            d,
            NodeView::new(Point::new(0.0, 120.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            e,
            NodeView::new(Point::new(180.0, 120.0), Size::new(80.0, 60.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 500.0, 240.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let mut observer = NoopGraphDeriveObserver;
        let router = CountingRouter::new();

        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(router.calls(), 3, "full rebuild should route all edges");

        let moved_a = {
            let mut view = projection.node_view(a).cloned().unwrap();
            view.origin = Point::new(12.0, 18.0);
            view
        };
        projection.set_node_view(a, moved_a);
        let moved = {
            let mut view = projection.node_view(b).cloned().unwrap();
            view.origin = Point::new(160.0, 24.0);
            view
        };
        projection.set_node_view(b, moved);
        invalidation.mark(
            GraphInvalidationCause::Projection,
            InvalidationTarget::Node(b),
        );

        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(
            router.calls(),
            5,
            "only edges incident to moved nodes a and b should reroute, leaving de untouched"
        );
        assert_eq!(
            computed.node_bounds(a),
            Some(Rect::from_origin_size((12.0, 18.0), (80.0, 60.0))),
            "unmarked projection changes must not be hidden by targeted invalidation"
        );

        assert!(computed.edge_route(ab).is_some());
        assert!(computed.edge_route(bc).is_some());
        assert!(computed.edge_route(de).is_some());
    }

    #[test]
    fn targeted_routing_invalidation_recomputes_only_affected_route() {
        let mut doc = GraphDoc::<(), (), ()>::new();
        let a = doc.add_node(NodeData { meta: () });
        let b = doc.add_node(NodeData { meta: () });
        let c = doc.add_node(NodeData { meta: () });
        let d = doc.add_node(NodeData { meta: () });

        let a_out = doc.add_port(a, PortDirection::Output, ()).unwrap();
        let b_in = doc.add_port(b, PortDirection::Input, ()).unwrap();
        let c_out = doc.add_port(c, PortDirection::Output, ()).unwrap();
        let d_in = doc.add_port(d, PortDirection::Input, ()).unwrap();

        let ab = doc.add_edge(a_out, b_in, ()).unwrap();
        let cd = doc.add_edge(c_out, d_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            a,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            b,
            NodeView::new(Point::new(140.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            c,
            NodeView::new(Point::new(0.0, 120.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            d,
            NodeView::new(Point::new(140.0, 120.0), Size::new(80.0, 60.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 500.0, 240.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let mut observer = NoopGraphDeriveObserver;
        let router = CountingRouter::new();

        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(router.calls(), 2, "full rebuild should route both edges");

        invalidation.mark_routing_edge(ab);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(router.calls(), 3, "only the targeted edge should reroute");
        assert!(computed.edge_route(ab).is_some());
        assert!(computed.edge_route(cd).is_some());
    }

    #[test]
    fn create_edge_preview_snaps_and_reports_compatibility() {
        struct NamesMustMatch;

        impl<N, E> PortCompatibility<N, &'static str, E> for NamesMustMatch {
            fn can_connect(&self, cx: ConnectionContext<'_, N, &'static str, E>) -> bool {
                cx.output_port().meta == cx.input_port().meta
            }
        }

        let mut doc = GraphDoc::<(), &'static str, ()>::new();
        let source = doc.add_node(NodeData { meta: () });
        let good_target = doc.add_node(NodeData { meta: () });
        let bad_target = doc.add_node(NodeData { meta: () });

        let from = doc
            .add_port(source, PortDirection::Output, "signal")
            .expect("node exists");
        let good_input = doc
            .add_port(good_target, PortDirection::Input, "signal")
            .expect("node exists");
        let bad_input = doc
            .add_port(bad_target, PortDirection::Input, "other")
            .expect("node exists");

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            source,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            good_target,
            NodeView::new(Point::new(180.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            bad_target,
            NodeView::new(Point::new(180.0, 100.0), Size::new(80.0, 60.0), ()),
        );

        let mut session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 240.0));
        session.set_hover(Some(HitTarget::Port(good_input)));
        session.set_interaction(crate::session::InteractionState::CreateEdge {
            from,
            pointer: Point::new(210.0, 28.0),
        });

        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let mut observer = NoopGraphDeriveObserver;

        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &NamesMustMatch,
            &mut observer,
        ));
        assert!(matches!(
            computed.preview().map(|preview| preview.target),
            Some(EdgePreviewTarget::Port {
                port,
                compatible: true
            }) if port == good_input
        ));

        session.set_hover(Some(HitTarget::Port(bad_input)));
        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &NamesMustMatch,
            &mut observer,
        ));
        assert!(matches!(
            computed.preview().map(|preview| preview.target),
            Some(EdgePreviewTarget::Port {
                port,
                compatible: false
            }) if port == bad_input
        ));

        session.set_hover(None);
        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &NamesMustMatch,
            &mut observer,
        ));
        assert!(matches!(
            computed.preview().map(|preview| preview.target),
            Some(EdgePreviewTarget::Pointer(_))
        ));
    }

    #[test]
    fn port_metadata_refreshes_only_preview_compatibility() {
        use alloc::vec::Vec;

        use crate::observe::{DeriveMetrics, DeriveMode, DerivePhase, GraphDeriveObserver};

        struct MatchingPortTypes;

        impl PortCompatibility<(), &str, ()> for MatchingPortTypes {
            fn can_connect(&self, cx: ConnectionContext<'_, (), &str, ()>) -> bool {
                cx.output_port().meta == cx.input_port().meta
            }
        }

        #[derive(Default)]
        struct RecordingObserver(Vec<(DerivePhase, DeriveMetrics)>);

        impl GraphDeriveObserver for RecordingObserver {
            fn derive_end(&mut self, phase: DerivePhase, metrics: DeriveMetrics) {
                self.0.push((phase, metrics));
            }
        }

        let mut doc = GraphDoc::<(), &str, ()>::new();
        let source = doc.add_node(NodeData { meta: () });
        let destination = doc.add_node(NodeData { meta: () });
        let output = doc
            .add_port(source, PortDirection::Output, "signal")
            .unwrap();
        let input = doc
            .add_port(destination, PortDirection::Input, "signal")
            .unwrap();
        doc.add_edge(output, input, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        for (node, x) in [(source, 0.0), (destination, 180.0)] {
            projection.set_node_view(
                node,
                NodeView::new(Point::new(x, 0.0), Size::new(80.0, 60.0), ()),
            );
        }
        let mut session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 240.0));
        session.set_interaction(crate::session::InteractionState::CreateEdge {
            from: output,
            pointer: Point::new(180.0, 30.0),
        });
        session.set_hover(Some(HitTarget::Port(input)));

        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let router = CountingRouter::new();
        let mut observer = RecordingObserver::default();
        let mut rebuild = |computed: &mut GraphComputed,
                           doc: &GraphDoc<(), &'static str, ()>,
                           observer: &mut RecordingObserver| {
            computed.rebuild_with_compatibility(
                doc,
                &projection,
                &session,
                &mut invalidation,
                &router,
                &MatchingPortTypes,
                observer,
            )
        };

        assert!(rebuild(&mut computed, &doc, &mut observer));
        assert_eq!(router.calls(), 2);
        assert_eq!(
            computed.preview().unwrap().target,
            EdgePreviewTarget::Port {
                port: input,
                compatible: true
            },
        );

        doc.update_port_meta(input, |meta| *meta = "other").unwrap();
        observer.0.clear();
        assert!(rebuild(&mut computed, &doc, &mut observer));
        let preview = computed.preview().unwrap();
        assert_eq!(
            preview.target,
            EdgePreviewTarget::Port {
                port: input,
                compatible: false
            }
        );
        assert_eq!(
            preview.compatibility_decision(),
            Some(&crate::CompatibilityDecision::incompatible()),
        );
        assert_eq!(router.calls(), 2);
        assert_eq!(
            observer.0,
            [(
                DerivePhase::Preview,
                DeriveMetrics {
                    mode: DeriveMode::Targeted,
                    nodes: 0,
                    ports: 2,
                    edges: 0
                }
            )],
        );
        observer.0.clear();
        assert!(!rebuild(&mut computed, &doc, &mut observer));
        assert!(observer.0.is_empty());
    }

    #[test]
    fn view_hit_testing_keeps_port_and_edge_tolerances_at_each_zoom() {
        let mut doc = GraphDoc::<(), (), ()>::new();
        let source = doc.add_node(NodeData { meta: () });
        let sink = doc.add_node(NodeData { meta: () });
        let output = doc.add_port(source, PortDirection::Output, ()).unwrap();
        let input = doc.add_port(sink, PortDirection::Input, ()).unwrap();
        let edge = doc.add_edge(output, input, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        for (node, x) in [(source, 0.0), (sink, 160.0)] {
            projection.set_node_view(
                node,
                NodeView::new(Point::new(x, 0.0), Size::new(40.0, 40.0), ()),
            );
        }
        let mut session = GraphSession::new(Rect::new(10.0, 20.0, 810.0, 620.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let options = ViewHitTestOptions {
            port_radius: 7.0,
            edge_tolerance: 4.0,
        };
        for zoom in [0.25, 4.0] {
            session.update_viewport(|viewport| viewport.set_zoom(zoom));
            computed.rebuild(
                &doc,
                &projection,
                &session,
                &mut invalidation,
                &StraightEdgeRouter,
                &mut NoopGraphDeriveObserver,
            );
            let pick = |point| {
                computed.hit_test_view_with_options(&doc, &projection, &session, point, options)
            };
            let port_view = session
                .viewport()
                .world_to_view_point(Point::new(40.0, 20.0));
            let edge_view = session
                .viewport()
                .world_to_view_point(Point::new(100.0, 20.0));

            assert_eq!(
                pick(port_view + Vec2::new(0.0, 6.0)),
                Some(HitTarget::Port(output))
            );
            assert_eq!(pick(port_view + Vec2::new(0.0, 8.0)), None);
            assert_eq!(
                pick(edge_view + Vec2::new(0.0, 3.0)),
                Some(HitTarget::Edge(edge))
            );
            assert_eq!(pick(edge_view + Vec2::new(0.0, 5.0)), None);
            assert_eq!(
                computed.hit_test_view(
                    &doc,
                    &projection,
                    &session,
                    port_view + Vec2::new(0.0, 8.0),
                ),
                (zoom > 1.0).then_some(HitTarget::Port(output)),
            );
        }
    }

    #[test]
    fn hit_testing_ties_are_deterministic() {
        let mut doc = GraphDoc::<(), (), ()>::new();
        let older = doc.add_node(NodeData { meta: () });
        let newer = doc.add_node(NodeData { meta: () });

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            older,
            NodeView::new(Point::new(20.0, 20.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            newer,
            NodeView::new(Point::new(20.0, 20.0), Size::new(80.0, 60.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 300.0, 160.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let mut observer = NoopGraphDeriveObserver;
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(40.0, 40.0)),
            Some(HitTarget::Node(newer))
        );

        let mut older_view = projection.node_view(older).cloned().unwrap();
        older_view.z_index = 1;
        projection.set_node_view(older, older_view);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(40.0, 40.0)),
            Some(HitTarget::Node(older))
        );

        let source = doc.add_node(NodeData { meta: () });
        let sink = doc.add_node(NodeData { meta: () });
        let output = doc.add_port(source, PortDirection::Output, ()).unwrap();
        let input = doc.add_port(sink, PortDirection::Input, ()).unwrap();
        let first_edge = doc.add_edge(output, input, ()).unwrap();
        let second_edge = doc.add_edge(output, input, ()).unwrap();
        projection.set_node_view(
            source,
            NodeView::new(Point::new(0.0, 100.0), Size::new(20.0, 20.0), ()),
        );
        projection.set_node_view(
            sink,
            NodeView::new(Point::new(100.0, 100.0), Size::new(20.0, 20.0), ()),
        );
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(60.0, 110.0)),
            Some(HitTarget::Edge(second_edge))
        );

        let mut first_edge_view = EdgeView::new(());
        first_edge_view.z_index = 1;
        projection.set_edge_view(first_edge, first_edge_view);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(60.0, 110.0)),
            Some(HitTarget::Edge(first_edge))
        );

        let port_node = doc.add_node(NodeData { meta: () });
        let older_port = doc.add_port(port_node, PortDirection::Output, ()).unwrap();
        let newer_port = doc.add_port(port_node, PortDirection::Output, ()).unwrap();
        projection.set_node_view(
            port_node,
            NodeView::new(Point::new(200.0, 100.0), Size::new(40.0, 30.0), ()),
        );
        let mut older_port_view = PortView::new(());
        older_port_view.anchor_offset = Vec2::new(0.0, 5.0);
        projection.set_port_view(older_port, older_port_view);
        let mut newer_port_view = PortView::new(());
        newer_port_view.anchor_offset = Vec2::new(0.0, -5.0);
        projection.set_port_view(newer_port, newer_port_view);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut observer,
        ));
        assert_eq!(
            computed.port_anchor(older_port),
            computed.port_anchor(newer_port),
            "test setup should make both port anchors overlap"
        );
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(240.0, 115.0)),
            Some(HitTarget::Port(newer_port))
        );
    }

    #[test]
    fn targeted_rebuilds_report_exact_metrics_and_skip_metadata_or_z_geometry() {
        use alloc::vec::Vec;

        use crate::observe::{DeriveMetrics, DeriveMode, DerivePhase, GraphDeriveObserver};

        #[derive(Default)]
        struct RecordingObserver {
            phases: Vec<(DerivePhase, DeriveMetrics)>,
        }

        impl GraphDeriveObserver for RecordingObserver {
            fn derive_end(&mut self, phase: DerivePhase, metrics: DeriveMetrics) {
                self.phases.push((phase, metrics));
            }
        }

        let mut doc = GraphDoc::<&'static str, &'static str, &'static str>::new();
        let a = doc.add_node(NodeData { meta: "a" });
        let b = doc.add_node(NodeData { meta: "b" });
        let c = doc.add_node(NodeData { meta: "c" });
        let d = doc.add_node(NodeData { meta: "d" });

        let a_out = doc.add_port(a, PortDirection::Output, "out").unwrap();
        let b_in = doc.add_port(b, PortDirection::Input, "in").unwrap();
        let c_out = doc.add_port(c, PortDirection::Output, "out").unwrap();
        let d_in = doc.add_port(d, PortDirection::Input, "in").unwrap();
        let ab = doc.add_edge(a_out, b_in, "ab").unwrap();

        let mut projection = GraphProjection::<&'static str, &'static str, &'static str>::new();
        for (node, origin) in [
            (a, Point::new(0.0, 0.0)),
            (b, Point::new(140.0, 0.0)),
            (c, Point::new(0.0, 120.0)),
            (d, Point::new(140.0, 120.0)),
        ] {
            projection.set_node_view(node, NodeView::new(origin, Size::new(80.0, 60.0), "card"));
        }
        projection.set_edge_view(ab, EdgeView::new("normal"));

        let mut session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 300.0));
        let mut computed = GraphComputed::new();
        let mut secondary_computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let router = CountingRouter::new();
        let mut observer = RecordingObserver::default();

        // Initial rebuild is Full.
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert!(secondary_computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut GraphInvalidation::new(),
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(router.calls(), 1);
        assert_eq!(
            observer.phases,
            vec![
                (
                    DerivePhase::NodeBounds,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 4,
                        ports: 0,
                        edges: 0,
                    }
                ),
                (
                    DerivePhase::PortAnchors,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 4,
                        ports: 4,
                        edges: 0,
                    }
                ),
                (
                    DerivePhase::EdgeRouting,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 0,
                        ports: 0,
                        edges: 1,
                    }
                ),
                (
                    DerivePhase::Visibility,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 4,
                        ports: 0,
                        edges: 1,
                    }
                ),
            ]
        );

        // Metadata-only doc and projection edits perform zero rebuild work.
        observer.phases.clear();
        doc.update_node_meta(a, |m| *m = "a-updated");
        doc.update_port_meta(a_out, |m| *m = "out-updated");
        doc.update_edge_meta(ab, |m| *m = "ab-updated");
        projection.update_node_view(a, |v| v.meta = "card-live");
        projection.update_edge_view(ab, |v| v.meta = "active");
        assert!(
            !computed.rebuild(
                &doc,
                &projection,
                &session,
                &mut invalidation,
                &router,
                &mut observer,
            ),
            "metadata-only edits should not trigger any derived rebuild"
        );
        assert!(observer.phases.is_empty());
        assert_eq!(router.calls(), 1);

        // z_index-only edit runs Visibility without any geometry/routing phases.
        observer.phases.clear();
        projection.update_node_view(a, |v| v.z_index = 10);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(
            observer.phases,
            vec![(
                DerivePhase::Visibility,
                DeriveMetrics {
                    mode: DeriveMode::Full,
                    nodes: 4,
                    ports: 0,
                    edges: 1,
                }
            )]
        );
        assert_eq!(router.calls(), 1);

        // Adding 1 edge skips NodeBounds and PortAnchors and routes only that edge.
        observer.phases.clear();
        let cd = doc.add_edge(c_out, d_in, "cd").unwrap();
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(router.calls(), 2);
        assert_eq!(
            observer.phases,
            vec![
                (
                    DerivePhase::EdgeRouting,
                    DeriveMetrics {
                        mode: DeriveMode::Targeted,
                        nodes: 0,
                        ports: 0,
                        edges: 1,
                    }
                ),
                (
                    DerivePhase::Visibility,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 4,
                        ports: 0,
                        edges: 2,
                    }
                ),
            ]
        );
        assert!(computed.edge_route(cd).is_some());

        // Resizing 1 node updates only that node, its 1 port, and its 1 incident edge.
        observer.phases.clear();
        projection.update_node_view(a, |v| v.size = Size::new(120.0, 90.0));
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(router.calls(), 3);
        assert_eq!(
            observer.phases,
            vec![
                (
                    DerivePhase::NodeBounds,
                    DeriveMetrics {
                        mode: DeriveMode::Targeted,
                        nodes: 1,
                        ports: 0,
                        edges: 0,
                    }
                ),
                (
                    DerivePhase::PortAnchors,
                    DeriveMetrics {
                        mode: DeriveMode::Targeted,
                        nodes: 1,
                        ports: 1,
                        edges: 0,
                    }
                ),
                (
                    DerivePhase::EdgeRouting,
                    DeriveMetrics {
                        mode: DeriveMode::Targeted,
                        nodes: 0,
                        ports: 0,
                        edges: 1,
                    }
                ),
                (
                    DerivePhase::Visibility,
                    DeriveMetrics {
                        mode: DeriveMode::Full,
                        nodes: 4,
                        ports: 0,
                        edges: 2,
                    }
                ),
            ]
        );

        // A second independent GraphComputed catches up incrementally from the same doc/projection.
        let mut secondary_observer = RecordingObserver::default();
        assert!(secondary_computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut GraphInvalidation::new(),
            &StraightEdgeRouter,
            &mut secondary_observer,
        ));
        assert_eq!(
            secondary_computed.node_bounds(a),
            Some(Rect::from_origin_size((0.0, 0.0), (120.0, 90.0)))
        );
        assert!(secondary_computed.edge_route(cd).is_some());
        assert_eq!(secondary_observer.phases[0].1.mode, DeriveMode::Targeted);

        // Preview phase fires when CreateEdge starts and when it ends.
        observer.phases.clear();
        session.set_interaction(crate::session::InteractionState::CreateEdge {
            from: a_out,
            pointer: Point::new(160.0, 40.0),
        });
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(
            observer.phases.last().copied(),
            Some((
                DerivePhase::Preview,
                DeriveMetrics {
                    mode: DeriveMode::Targeted,
                    nodes: 0,
                    ports: 1,
                    edges: 1,
                }
            ))
        );

        observer.phases.clear();
        session.set_interaction(crate::session::InteractionState::Idle);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(
            observer.phases.last().copied(),
            Some((
                DerivePhase::Preview,
                DeriveMetrics {
                    mode: DeriveMode::Targeted,
                    nodes: 0,
                    ports: 0,
                    edges: 0,
                }
            ))
        );

        // Fallback to Full mode when dirty count exceeds targeted_rebuild_limit.
        observer.phases.clear();
        computed.set_targeted_rebuild_limit(1);
        projection.translate_node(a, Vec2::new(5.0, 0.0));
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut observer,
        ));
        assert_eq!(observer.phases[0].0, DerivePhase::NodeBounds);
        assert_eq!(observer.phases[0].1.mode, DeriveMode::Full);
        assert_eq!(observer.phases[0].1.nodes, 4);
    }

    #[test]
    fn presentation_invalidation_skips_derive_phases_and_stays_pending_for_host() {
        use alloc::vec::Vec;

        use crate::observe::{DeriveMetrics, DerivePhase, GraphDeriveObserver};

        #[derive(Default)]
        struct Observer {
            invalidated: Vec<(GraphInvalidationCause, InvalidationTarget)>,
            phases: Vec<DerivePhase>,
        }

        impl GraphDeriveObserver for Observer {
            fn invalidated(&mut self, cause: GraphInvalidationCause, target: InvalidationTarget) {
                self.invalidated.push((cause, target));
            }

            fn derive_end(&mut self, phase: DerivePhase, _metrics: DeriveMetrics) {
                self.phases.push(phase);
            }
        }

        let mut doc = GraphDoc::<(), (), ()>::new();
        let a = doc.add_node(NodeData { meta: () });
        let b = doc.add_node(NodeData { meta: () });
        let a_out = doc.add_port(a, PortDirection::Output, ()).unwrap();
        let b_in = doc.add_port(b, PortDirection::Input, ()).unwrap();
        let edge = doc.add_edge(a_out, b_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            a,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            b,
            NodeView::new(Point::new(140.0, 0.0), Size::new(80.0, 60.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 300.0, 200.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let router = CountingRouter::new();
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(router.calls(), 1);

        invalidation.mark_presentation_node(a);
        invalidation.mark_presentation_port(a_out);
        invalidation.mark_presentation_edge(edge);

        let mut observer = Observer::default();
        assert!(
            !computed.rebuild(
                &doc,
                &projection,
                &session,
                &mut invalidation,
                &router,
                &mut observer,
            ),
            "presentation-only invalidation must not run computed derive phases"
        );
        assert!(observer.phases.is_empty());
        assert_eq!(router.calls(), 1);
        let invalidated_set: hashbrown::HashSet<_> = observer.invalidated.into_iter().collect();
        assert_eq!(invalidated_set.len(), 3);
        assert!(invalidated_set.contains(&(
            GraphInvalidationCause::Presentation,
            InvalidationTarget::Node(a)
        )));
        assert!(invalidated_set.contains(&(
            GraphInvalidationCause::Presentation,
            InvalidationTarget::Port(a_out)
        )));
        assert!(invalidated_set.contains(&(
            GraphInvalidationCause::Presentation,
            InvalidationTarget::Edge(edge)
        )));
        assert!(
            invalidation.has_cause(GraphInvalidationCause::Presentation),
            "host renderer should retain Presentation cause until it clears it"
        );
        invalidation.clear(GraphInvalidationCause::Presentation);
        assert!(invalidation.is_empty());
    }

    #[test]
    fn viewport_overscan_and_draw_ordered_visibility() {
        use kurbo::Insets;

        let mut doc = GraphDoc::<(), (), ()>::new();
        let back = doc.add_node(NodeData { meta: () });
        let front = doc.add_node(NodeData { meta: () });
        let offscreen = doc.add_node(NodeData { meta: () });

        let back_out = doc.add_port(back, PortDirection::Output, ()).unwrap();
        let front_in = doc.add_port(front, PortDirection::Input, ()).unwrap();
        let e1 = doc.add_edge(back_out, front_in, ()).unwrap();
        let e2 = doc.add_edge(back_out, front_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        let mut back_view = NodeView::new(Point::new(10.0, 10.0), Size::new(60.0, 40.0), ());
        back_view.z_index = 5;
        projection.set_node_view(back, back_view);
        projection.set_node_view(
            front,
            NodeView::new(Point::new(20.0, 10.0), Size::new(60.0, 40.0), ()),
        );
        projection.set_node_view(
            offscreen,
            NodeView::new(Point::new(250.0, 10.0), Size::new(60.0, 40.0), ()),
        );

        let mut e1_view = EdgeView::new(());
        e1_view.z_index = 3;
        projection.set_edge_view(e1, e1_view);

        let session = GraphSession::new(Rect::new(0.0, 0.0, 200.0, 100.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let router = CountingRouter::new();

        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(
            computed.visible_nodes(),
            &[front, back],
            "visible_nodes should be sorted back-to-front by (z_index, id)"
        );
        assert_eq!(
            computed.visible_edges(),
            &[e2, e1],
            "visible_edges should be sorted back-to-front by (z_index, id)"
        );

        // Enabling overscan pulls offscreen into visible_nodes without rerouting edges.
        computed.set_viewport_overscan(Insets::new(-10.0, f64::NAN, 60.0, 0.0));
        assert_eq!(
            computed.viewport_overscan(),
            Insets::new(0.0, 0.0, 60.0, 0.0)
        );
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(router.calls(), 2, "overscan change must not reroute edges");
        assert_eq!(computed.visible_nodes(), &[front, offscreen, back]);

        // Reordering z_index updates visible_nodes order without rerouting.
        projection.update_node_view(front, |v| v.z_index = 10);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(router.calls(), 2);
        assert_eq!(computed.visible_nodes(), &[offscreen, back, front]);
    }

    #[test]
    fn collapsed_node_updates_bounds_folds_anchors_and_skips_port_hits() {
        let mut doc = GraphDoc::<(), (), ()>::new();
        let a = doc.add_node(NodeData { meta: () });
        let b = doc.add_node(NodeData { meta: () });
        let a_in1 = doc.add_port(a, PortDirection::Input, ()).unwrap();
        let a_in2 = doc.add_port(a, PortDirection::Input, ()).unwrap();
        let a_out1 = doc.add_port(a, PortDirection::Output, ()).unwrap();
        let a_out2 = doc.add_port(a, PortDirection::Output, ()).unwrap();
        let b_in = doc.add_port(b, PortDirection::Input, ()).unwrap();
        let edge = doc.add_edge(a_out2, b_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            a,
            NodeView::new(Point::new(10.0, 20.0), Size::new(120.0, 100.0), ()),
        );
        projection.set_node_view(
            b,
            NodeView::new(Point::new(220.0, 20.0), Size::new(100.0, 100.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 200.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_ne!(computed.port_anchor(a_in1), computed.port_anchor(a_in2));
        assert_ne!(computed.port_anchor(a_out1), computed.port_anchor(a_out2));

        // Collapse with default collapsed height (32.0).
        projection.update_node_view(a, |view| view.collapsed = true);
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(
            computed.node_bounds(a),
            Some(Rect::from_origin_size((10.0, 20.0), (120.0, 32.0)))
        );
        let folded_in = Point::new(10.0, 36.0);
        let folded_out = Point::new(130.0, 36.0);
        assert_eq!(computed.port_anchor(a_in1), Some(folded_in));
        assert_eq!(computed.port_anchor(a_in2), Some(folded_in));
        assert_eq!(computed.port_anchor(a_out1), Some(folded_out));
        assert_eq!(computed.port_anchor(a_out2), Some(folded_out));
        assert_eq!(computed.edge_route(edge).unwrap().points[0], folded_out);

        // Clicking below collapsed header misses the node; clicking on folded anchor hits the node, not a folded port.
        assert_eq!(
            computed.hit_test_world(&doc, &projection, Point::new(50.0, 90.0)),
            None
        );
        assert_eq!(
            computed.hit_test_world(&doc, &projection, folded_in),
            Some(HitTarget::Node(a))
        );

        // Custom collapsed_size is honored.
        projection.update_node_view(a, |view| {
            view.collapsed_size = Some(Size::new(90.0, 24.0));
        });
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(
            computed.node_bounds(a),
            Some(Rect::from_origin_size((10.0, 20.0), (90.0, 24.0)))
        );
        assert_eq!(computed.port_anchor(a_out1), Some(Point::new(100.0, 32.0)));
    }

    #[test]
    fn ephemeral_routing_bidirectional_create_edge_and_compatibility_reasons() {
        use crate::compatibility::CompatibilityDecision;
        use crate::routing::OrthogonalEdgeRouter;

        struct TypedWithReason;

        impl<N, E> PortCompatibility<N, &'static str, E> for TypedWithReason {
            fn can_connect(&self, cx: ConnectionContext<'_, N, &'static str, E>) -> bool {
                cx.output_port().meta == cx.input_port().meta
            }

            fn check_connection(
                &self,
                cx: ConnectionContext<'_, N, &'static str, E>,
            ) -> CompatibilityDecision {
                if self.can_connect(cx) {
                    CompatibilityDecision::Compatible
                } else {
                    CompatibilityDecision::incompatible_with_reason("port types do not match")
                }
            }
        }

        struct InspectEdgeIdRouter {
            saw_none: Cell<usize>,
            saw_some: Cell<usize>,
        }

        impl EdgeRouter for InspectEdgeIdRouter {
            fn route(&self, edge: Option<crate::ids::EdgeId>, cx: &RouteContext) -> RoutedEdge {
                if edge.is_some() {
                    self.saw_some.set(self.saw_some.get() + 1);
                } else {
                    self.saw_none.set(self.saw_none.get() + 1);
                }
                OrthogonalEdgeRouter::default().route(edge, cx)
            }
        }

        let mut doc = GraphDoc::<(), &'static str, ()>::new();
        let src = doc.add_node(NodeData { meta: () });
        let dst = doc.add_node(NodeData { meta: () });
        let out_float = doc.add_port(src, PortDirection::Output, "f32").unwrap();
        let out_img = doc.add_port(src, PortDirection::Output, "image").unwrap();
        let in_float = doc.add_port(dst, PortDirection::Input, "f32").unwrap();
        let existing = doc.add_edge(out_float, in_float, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            src,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 90.0), ()),
        );
        projection.set_node_view(
            dst,
            NodeView::new(Point::new(200.0, 0.0), Size::new(80.0, 90.0), ()),
        );

        let mut session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 200.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        let router = InspectEdgeIdRouter {
            saw_none: Cell::new(0),
            saw_some: Cell::new(0),
        };

        // Start CreateEdge from an INPUT port and hover an incompatible OUTPUT port.
        session.set_interaction(crate::session::InteractionState::CreateEdge {
            from: in_float,
            pointer: Point::new(80.0, 60.0),
        });
        session.set_hover(Some(HitTarget::Port(out_img)));

        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &TypedWithReason,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(router.saw_some.get(), 1, "durable edge passes Some(edge)");
        assert_eq!(router.saw_none.get(), 1, "preview edge passes None");

        let preview = computed.preview().expect("preview should exist");
        assert_eq!(
            preview.target,
            EdgePreviewTarget::Port {
                port: out_img,
                compatible: false,
            }
        );
        assert_eq!(
            preview.compatibility_reason(),
            Some("port types do not match")
        );
        assert_eq!(
            preview.resolved_endpoints(&doc),
            Some((out_img, in_float)),
            "endpoints resolve in canonical (output, input) order"
        );
        assert_eq!(
            preview.route.points.first().copied(),
            computed.port_anchor(out_img),
            "preview route starts at output anchor even when dragging from input"
        );
        assert_eq!(
            preview.route.points.last().copied(),
            computed.port_anchor(in_float),
            "preview route ends at input anchor"
        );

        // Hovering compatible output port reports Compatible with no rejection reason.
        session.set_hover(Some(HitTarget::Port(out_float)));
        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &TypedWithReason,
            &mut NoopGraphDeriveObserver,
        ));
        let preview = computed.preview().expect("preview should exist");
        assert_eq!(
            preview.target,
            EdgePreviewTarget::Port {
                port: out_float,
                compatible: true,
            }
        );
        assert_eq!(
            preview.compatibility_decision(),
            Some(&CompatibilityDecision::Compatible)
        );
        assert_eq!(preview.compatibility_reason(), None);
        assert_eq!(
            preview.resolved_endpoints(&doc),
            Some((out_float, in_float))
        );

        // Built-in SingleInputConnections surfaces its rejection reason on occupied input.
        invalidation.mark_session();
        assert!(computed.rebuild_with_compatibility(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &router,
            &crate::SingleInputConnections,
            &mut NoopGraphDeriveObserver,
        ));
        let preview = computed.preview().expect("preview should exist");
        assert_eq!(
            preview.compatibility_reason(),
            Some("connection already exists")
        );
        assert!(computed.edge_route(existing).is_some());

        // Host can route an ephemeral overlay edge without mutating GraphDoc.
        let before_edges = doc.edge_count();
        let overlay = computed
            .route_ephemeral_edge(out_img, in_float, &router)
            .expect("both anchors exist");
        assert_eq!(doc.edge_count(), before_edges);
        assert_eq!(
            overlay.points.first().copied(),
            computed.port_anchor(out_img)
        );
        assert_eq!(
            overlay.points.last().copied(),
            computed.port_anchor(in_float)
        );
    }

    #[test]
    fn reordering_ports_updates_anchors_and_reroutes_incident_edges_incrementally() {
        let mut doc = GraphDoc::<(), &'static str, ()>::new();
        let left = doc.add_node(NodeData { meta: () });
        let right = doc.add_node(NodeData { meta: () });
        let p_a = doc.add_port(left, PortDirection::Output, "a").unwrap();
        let p_b = doc.add_port(left, PortDirection::Output, "b").unwrap();
        let r_in = doc.add_port(right, PortDirection::Input, "in").unwrap();
        let edge = doc.add_edge(p_a, r_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            left,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 90.0), ()),
        );
        projection.set_node_view(
            right,
            NodeView::new(Point::new(180.0, 0.0), Size::new(80.0, 90.0), ()),
        );

        let session = GraphSession::new(Rect::new(0.0, 0.0, 400.0, 200.0));
        let mut computed = GraphComputed::new();
        let mut invalidation = GraphInvalidation::new();
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(computed.port_anchor(p_a), Some(Point::new(80.0, 30.0)));
        assert_eq!(computed.port_anchor(p_b), Some(Point::new(80.0, 60.0)));

        assert!(doc.reorder_ports(left, &[p_b, p_a]));
        assert!(computed.rebuild(
            &doc,
            &projection,
            &session,
            &mut invalidation,
            &StraightEdgeRouter,
            &mut NoopGraphDeriveObserver,
        ));
        assert_eq!(computed.port_anchor(p_b), Some(Point::new(80.0, 30.0)));
        assert_eq!(computed.port_anchor(p_a), Some(Point::new(80.0, 60.0)));
        assert_eq!(
            computed.edge_route(edge).unwrap().points[0],
            Point::new(80.0, 60.0)
        );
    }
}
