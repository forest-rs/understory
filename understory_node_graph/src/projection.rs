// Copyright 2026 the Understory Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Per-view graph projection state.

use hashbrown::HashMap;
use kurbo::{Point, Rect, Size, Vec2};

use crate::graph::GraphDoc;
use crate::ids::{EdgeId, NodeId, PortId};
use crate::revision::{ChangeDelta, ChangeLog, Revision};

const DEFAULT_COLLAPSED_HEIGHT: f64 = 32.0;

/// Per-node presentation data for one projection.
///
/// `NodeView` answers the spatial questions that [`GraphDoc`](crate::GraphDoc)
/// deliberately leaves open: where a node is, how large it is, and how it
/// should participate in drawing and hit testing for this view. Keep semantic
/// node data in [`NodeData`](crate::NodeData); use `meta` here for
/// view-specific state such as theme variants or layout hints.
#[derive(Clone, Debug)]
pub struct NodeView<M = ()> {
    /// Top-left node origin in world space.
    pub origin: Point,
    /// Expanded node size in world units.
    pub size: Size,
    /// Draw and hit-test order hint.
    ///
    /// Larger values are considered above smaller values when hit testing node
    /// bodies. Equal values fall back to stable ids for deterministic results.
    pub z_index: i32,
    /// Whether the node is collapsed in this projection.
    ///
    /// When `true`, [`GraphComputed`](crate::GraphComputed) derives bounds from
    /// [`NodeView::effective_rect`], folds input/output port anchors onto the
    /// collapsed node's left/right vertical midpoint so connected edges attach
    /// cleanly, and skips folded ports during port hit testing so clicking hits
    /// the collapsed node body.
    pub collapsed: bool,
    /// Optional explicit size in world units used while [`Self::collapsed`] is `true`.
    ///
    /// When `None`, collapsing preserves [`Self::size`]'s width and clamps
    /// height to at most `32.0` world units.
    pub collapsed_size: Option<Size>,
    /// Host-defined view metadata for this projection.
    pub meta: M,
}

impl<M> NodeView<M> {
    /// Creates a node view at `origin` with `size` and host metadata.
    ///
    /// The created view has `z_index` set to `0`, is not collapsed, and has no
    /// custom `collapsed_size`. Adjust fields directly when a projection needs
    /// a different ordering or collapsed dimensions.
    #[must_use]
    pub fn new(origin: Point, size: Size, meta: M) -> Self {
        Self {
            origin,
            size,
            z_index: 0,
            collapsed: false,
            collapsed_size: None,
            meta,
        }
    }

    /// Returns the expanded node rectangle in world coordinates.
    #[must_use]
    pub fn rect(&self) -> Rect {
        Rect::from_origin_size(self.origin, self.size)
    }

    /// Returns the effective node size in world coordinates, honoring
    /// [`Self::collapsed`] and [`Self::collapsed_size`].
    #[must_use]
    pub fn effective_size(&self) -> Size {
        if !self.collapsed {
            return self.size;
        }
        self.collapsed_size.unwrap_or_else(|| {
            Size::new(
                self.size.width,
                self.size.height.min(DEFAULT_COLLAPSED_HEIGHT),
            )
        })
    }

    /// Returns the effective node rectangle in world coordinates, honoring
    /// [`Self::collapsed`] and [`Self::collapsed_size`].
    #[must_use]
    pub fn effective_rect(&self) -> Rect {
        Rect::from_origin_size(self.origin, self.effective_size())
    }
}

/// Per-port presentation data for one projection.
///
/// Ports inherit their default anchor placement from their owning node and
/// direction. `PortView` lets a projection nudge that anchor and choose the
/// interaction radius without changing the semantic port.
#[derive(Clone, Debug)]
pub struct PortView<M = ()> {
    /// Additive world-space offset applied after automatic anchor placement.
    pub anchor_offset: Vec2,
    /// Hit radius used by the default hit-test surface.
    ///
    /// This is in world units because hit testing is performed after converting
    /// the pointer from view space into world space.
    pub hit_radius: f64,
    /// Host-defined view metadata for this projection.
    pub meta: M,
}

impl<M> PortView<M> {
    /// Creates a port view with zero offset and a default hit radius.
    ///
    /// Use this when the default side-of-node anchor placement is sufficient
    /// and only host metadata needs to be attached.
    #[must_use]
    pub fn new(meta: M) -> Self {
        Self {
            anchor_offset: Vec2::ZERO,
            hit_radius: 8.0,
            meta,
        }
    }
}

/// Per-edge presentation data for one projection.
///
/// The semantic edge always remains in [`GraphDoc`](crate::GraphDoc). `EdgeView`
/// controls how that edge participates in one projection: whether it is hidden,
/// where it sits in hit-test ordering, and any host-defined drawing metadata.
#[derive(Clone, Debug)]
pub struct EdgeView<M = ()> {
    /// Draw and hit-test order hint.
    ///
    /// Larger values are considered above smaller values for edge hit testing.
    pub z_index: i32,
    /// Whether the edge is hidden in this projection.
    ///
    /// Hidden edges are omitted from routed edge geometry and visibility sets.
    pub hidden: bool,
    /// Host-defined view metadata for this projection.
    pub meta: M,
}

impl<M> EdgeView<M> {
    /// Creates a visible edge view with default ordering.
    #[must_use]
    pub fn new(meta: M) -> Self {
        Self {
            z_index: 0,
            hidden: false,
            meta,
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProjectionChange {
    Node(NodeId),
    Port(PortId),
    Edge(EdgeId),
}

/// One spatial/view projection of a graph document.
///
/// A projection is an overlay on top of [`GraphDoc`](crate::GraphDoc). It stores
/// positions, sizes, visibility choices, and view metadata for a particular
/// editor, viewer, minimap, or layout mode. Multiple projections can point at
/// the same document, and a projection can contain stale entries while a host is
/// reconciling document changes; [`GraphComputed`](crate::GraphComputed)
/// ignores entries that no longer match live document ids.
#[derive(Clone, Debug)]
pub struct GraphProjection<NV = (), PV = (), EV = ()> {
    node_views: HashMap<NodeId, NodeView<NV>>,
    port_views: HashMap<PortId, PortView<PV>>,
    edge_views: HashMap<EdgeId, EdgeView<EV>>,
    revision: Revision,
    geometry_changes: ChangeLog<ProjectionChange>,
    order_revision: Revision,
    style_revision: Revision,
}

impl<NV, PV, EV> Default for GraphProjection<NV, PV, EV> {
    fn default() -> Self {
        Self {
            node_views: HashMap::new(),
            port_views: HashMap::new(),
            edge_views: HashMap::new(),
            revision: Revision::new(),
            geometry_changes: ChangeLog::default(),
            order_revision: Revision::new(),
            style_revision: Revision::new(),
        }
    }
}

impl<NV, PV, EV> GraphProjection<NV, PV, EV> {
    /// Creates an empty projection.
    ///
    /// Add node views for every document node that should produce bounds,
    /// anchors, routes, visibility, or hit-test results.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current overall projection revision.
    ///
    /// The revision changes after any successful view insertion, mutation, or
    /// removal. Use [`GraphProjection::geometry_revision`] to watch only spatial
    /// changes, [`GraphProjection::order_revision`] for `z_index` changes, or
    /// [`GraphProjection::style_revision`] for metadata/styling edits.
    #[must_use]
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// Returns the spatial/geometry revision of this projection.
    ///
    /// This changes only when node origins/sizes/collapsed state, port anchor
    /// offsets, edge hidden flags, or node-view membership change. Edits that
    /// touch only `z_index`, `hit_radius`, or host view `meta` leave this
    /// revision unchanged so [`GraphComputed`](crate::GraphComputed) can skip
    /// geometry and edge-routing work.
    #[must_use]
    pub fn geometry_revision(&self) -> Revision {
        self.geometry_changes.revision()
    }

    /// Returns the draw/hit-order revision of this projection.
    ///
    /// This changes when a node or edge view's `z_index` changes (or when a
    /// node view is added/removed, or an edge view with non-zero `z_index` is
    /// removed).
    #[must_use]
    pub fn order_revision(&self) -> Revision {
        self.order_revision
    }

    /// Returns the style/metadata revision of this projection.
    ///
    /// This changes when view metadata, hit radii, or `z_index` values are
    /// updated without necessarily affecting node bounds or edge routes.
    #[must_use]
    pub fn style_revision(&self) -> Revision {
        self.style_revision
    }

    pub(crate) fn geometry_changes_since(
        &self,
        since: Revision,
    ) -> ChangeDelta<'_, ProjectionChange> {
        self.geometry_changes.changes_since(since)
    }

    /// Sets the view state for a node and returns the previous view, if any.
    ///
    /// This does not check that the node exists in a document. That separation
    /// lets hosts build or update projections before document reconciliation.
    pub fn set_node_view(&mut self, node: NodeId, view: NodeView<NV>) -> Option<NodeView<NV>> {
        let (geometry_changed, order_changed) = match self.node_views.get(&node) {
            None => (true, true),
            Some(prev) => (
                prev.origin != view.origin
                    || prev.size != view.size
                    || prev.collapsed != view.collapsed
                    || prev.collapsed_size != view.collapsed_size,
                prev.z_index != view.z_index,
            ),
        };
        let previous = self.node_views.insert(node, view);
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Node(node));
        }
        if order_changed {
            self.order_revision.bump();
        }
        previous
    }

    /// Mutates the view state for `node` in place.
    ///
    /// Returns `None` and leaves projection revisions unchanged when `node`
    /// does not have a stored view.
    pub fn update_node_view<R>(
        &mut self,
        node: NodeId,
        update: impl FnOnce(&mut NodeView<NV>) -> R,
    ) -> Option<R> {
        let view = self.node_views.get_mut(&node)?;
        let prev_origin = view.origin;
        let prev_size = view.size;
        let prev_collapsed = view.collapsed;
        let prev_collapsed_size = view.collapsed_size;
        let prev_z = view.z_index;
        let result = update(view);
        let geometry_changed = view.origin != prev_origin
            || view.size != prev_size
            || view.collapsed != prev_collapsed
            || view.collapsed_size != prev_collapsed_size;
        let order_changed = view.z_index != prev_z;
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Node(node));
        }
        if order_changed {
            self.order_revision.bump();
        }
        Some(result)
    }

    /// Moves the projected node by `delta` in world coordinates.
    ///
    /// Returns `true` when the node view existed. Leaves revisions unchanged
    /// when `delta` produces no origin change.
    pub fn translate_node(&mut self, node: NodeId, delta: Vec2) -> bool {
        let Some(view) = self.node_views.get_mut(&node) else {
            return false;
        };
        let prev_origin = view.origin;
        view.origin += delta;
        if view.origin != prev_origin {
            self.revision.bump();
            self.geometry_changes.record(ProjectionChange::Node(node));
        }
        true
    }

    /// Sets the projected node origin in world coordinates.
    ///
    /// Returns the previous origin when the node view exists. Leaves revisions
    /// unchanged when `origin` equals the current origin.
    pub fn set_node_origin(&mut self, node: NodeId, origin: Point) -> Option<Point> {
        let view = self.node_views.get_mut(&node)?;
        let previous = view.origin;
        if previous != origin {
            view.origin = origin;
            self.revision.bump();
            self.geometry_changes.record(ProjectionChange::Node(node));
        }
        Some(previous)
    }

    /// Sets the view state for a port and returns the previous view, if any.
    ///
    /// Port views are optional. Without one, computed anchors still exist when
    /// the owning node has a [`NodeView`], using a zero offset and the default
    /// hit radius.
    pub fn set_port_view(&mut self, port: PortId, view: PortView<PV>) -> Option<PortView<PV>> {
        let prev_offset = self
            .port_views
            .get(&port)
            .map_or(Vec2::ZERO, |prev| prev.anchor_offset);
        let geometry_changed = prev_offset != view.anchor_offset;
        let previous = self.port_views.insert(port, view);
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Port(port));
        }
        previous
    }

    /// Mutates the view state for `port` in place.
    ///
    /// Returns `None` and leaves projection revisions unchanged when `port`
    /// does not have a stored view.
    pub fn update_port_view<R>(
        &mut self,
        port: PortId,
        update: impl FnOnce(&mut PortView<PV>) -> R,
    ) -> Option<R> {
        let view = self.port_views.get_mut(&port)?;
        let prev_offset = view.anchor_offset;
        let result = update(view);
        let geometry_changed = view.anchor_offset != prev_offset;
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Port(port));
        }
        Some(result)
    }

    /// Sets the view state for an edge and returns the previous view, if any.
    ///
    /// Edge views are optional. Without one, live edges are routed visibly with
    /// default hit ordering.
    pub fn set_edge_view(&mut self, edge: EdgeId, view: EdgeView<EV>) -> Option<EdgeView<EV>> {
        let (prev_hidden, prev_z) = self
            .edge_views
            .get(&edge)
            .map_or((false, 0), |prev| (prev.hidden, prev.z_index));
        let geometry_changed = prev_hidden != view.hidden;
        let order_changed = prev_z != view.z_index;
        let previous = self.edge_views.insert(edge, view);
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Edge(edge));
        }
        if order_changed {
            self.order_revision.bump();
        }
        previous
    }

    /// Mutates the view state for `edge` in place.
    ///
    /// Returns `None` and leaves projection revisions unchanged when `edge`
    /// does not have a stored view.
    pub fn update_edge_view<R>(
        &mut self,
        edge: EdgeId,
        update: impl FnOnce(&mut EdgeView<EV>) -> R,
    ) -> Option<R> {
        let view = self.edge_views.get_mut(&edge)?;
        let prev_hidden = view.hidden;
        let prev_z = view.z_index;
        let result = update(view);
        let geometry_changed = view.hidden != prev_hidden;
        let order_changed = view.z_index != prev_z;
        self.revision.bump();
        self.style_revision.bump();
        if geometry_changed {
            self.geometry_changes.record(ProjectionChange::Edge(edge));
        }
        if order_changed {
            self.order_revision.bump();
        }
        Some(result)
    }

    /// Removes a node view and returns it when present.
    ///
    /// Removing a node view also prevents that node's port anchors and edge
    /// routes from being produced on the next computed rebuild.
    pub fn remove_node_view(&mut self, node: NodeId) -> Option<NodeView<NV>> {
        let removed = self.node_views.remove(&node);
        if removed.is_some() {
            self.revision.bump();
            self.style_revision.bump();
            self.order_revision.bump();
            self.geometry_changes.record(ProjectionChange::Node(node));
        }
        removed
    }

    /// Removes a port view and returns it when present.
    ///
    /// The port can still have a computed anchor through default placement.
    pub fn remove_port_view(&mut self, port: PortId) -> Option<PortView<PV>> {
        let removed = self.port_views.remove(&port);
        if let Some(ref view) = removed {
            self.revision.bump();
            self.style_revision.bump();
            if view.anchor_offset != Vec2::ZERO {
                self.geometry_changes.record(ProjectionChange::Port(port));
            }
        }
        removed
    }

    /// Removes an edge view and returns it when present.
    ///
    /// The edge can still be routed visibly if its document endpoints and port
    /// anchors are live.
    pub fn remove_edge_view(&mut self, edge: EdgeId) -> Option<EdgeView<EV>> {
        let removed = self.edge_views.remove(&edge);
        if let Some(ref view) = removed {
            self.revision.bump();
            self.style_revision.bump();
            if view.hidden {
                self.geometry_changes.record(ProjectionChange::Edge(edge));
            }
            if view.z_index != 0 {
                self.order_revision.bump();
            }
        }
        removed
    }

    /// Removes all node, port, and edge views whose ids are no longer live in `doc`.
    ///
    /// Returns `true` when at least one stale view was removed. Because
    /// [`GraphComputed`](crate::GraphComputed) already ignores entries absent
    /// from `doc`, pruning stale views bumps [`GraphProjection::revision`] and
    /// [`GraphProjection::style_revision`] without triggering a geometry or
    /// draw-order rebuild.
    pub fn prune_stale<N, P, E>(&mut self, doc: &GraphDoc<N, P, E>) -> bool {
        let before = self.node_views.len() + self.port_views.len() + self.edge_views.len();
        self.node_views.retain(|node, _| doc.contains_node(*node));
        self.port_views.retain(|port, _| doc.contains_port(*port));
        self.edge_views.retain(|edge, _| doc.contains_edge(*edge));
        let after = self.node_views.len() + self.port_views.len() + self.edge_views.len();
        if after != before {
            self.revision.bump();
            self.style_revision.bump();
            true
        } else {
            false
        }
    }

    /// Returns the projection data for `node`.
    #[must_use]
    pub fn node_view(&self, node: NodeId) -> Option<&NodeView<NV>> {
        self.node_views.get(&node)
    }

    /// Returns the optional projection data for `port`.
    #[must_use]
    pub fn port_view(&self, port: PortId) -> Option<&PortView<PV>> {
        self.port_views.get(&port)
    }

    /// Returns the optional projection data for `edge`.
    #[must_use]
    pub fn edge_view(&self, edge: EdgeId) -> Option<&EdgeView<EV>> {
        self.edge_views.get(&edge)
    }

    /// Iterates over stored node views.
    ///
    /// The iterator includes any stale entries still present in the projection.
    pub fn iter_node_views(&self) -> impl Iterator<Item = (NodeId, &NodeView<NV>)> {
        self.node_views.iter().map(|(id, view)| (*id, view))
    }

    /// Iterates over stored port views.
    ///
    /// The iterator includes any stale entries still present in the projection.
    pub fn iter_port_views(&self) -> impl Iterator<Item = (PortId, &PortView<PV>)> {
        self.port_views.iter().map(|(id, view)| (*id, view))
    }

    /// Iterates over stored edge views.
    ///
    /// The iterator includes any stale entries still present in the projection.
    pub fn iter_edge_views(&self) -> impl Iterator<Item = (EdgeId, &EdgeView<EV>)> {
        self.edge_views.iter().map(|(id, view)| (*id, view))
    }
}

#[cfg(test)]
mod tests {
    use kurbo::{Point, Size, Vec2};

    use super::{EdgeView, GraphProjection, NodeView, PortView};
    use crate::ids::{EdgeId, NodeId, PortId};

    #[test]
    fn node_view_mutation_helpers_update_origin_and_revision() {
        let node = NodeId::from_parts(3, 0);
        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            node,
            NodeView::new(Point::new(10.0, 20.0), Size::new(100.0, 40.0), ()),
        );
        let after_insert = projection.revision();

        assert!(projection.translate_node(node, Vec2::new(5.0, -2.0)));
        assert_eq!(
            projection.node_view(node).unwrap().origin,
            Point::new(15.0, 18.0)
        );
        assert!(projection.revision() > after_insert);

        let previous = projection.set_node_origin(node, Point::new(40.0, 50.0));
        assert_eq!(previous, Some(Point::new(15.0, 18.0)));
        assert_eq!(
            projection.node_view(node).unwrap().origin,
            Point::new(40.0, 50.0)
        );
    }

    #[test]
    fn missing_node_view_mutation_helpers_do_not_bump_revision() {
        let node = NodeId::from_parts(3, 0);
        let port = PortId::from_parts(4, 0);
        let edge = EdgeId::from_parts(5, 0);
        let mut projection = GraphProjection::<(), (), ()>::new();
        let initial = projection.revision();

        assert!(!projection.translate_node(node, Vec2::new(1.0, 0.0)));
        assert_eq!(projection.set_node_origin(node, Point::new(1.0, 2.0)), None);
        assert_eq!(projection.update_port_view(port, |_| ()), None);
        assert_eq!(projection.update_edge_view(edge, |_| ()), None);
        assert_eq!(projection.revision(), initial);
    }

    #[test]
    fn projection_separates_geometry_order_and_style_revisions() {
        let node = NodeId::from_parts(1, 0);
        let port = PortId::from_parts(2, 0);
        let edge = EdgeId::from_parts(3, 0);
        let mut projection = GraphProjection::<&'static str, &'static str, &'static str>::new();

        projection.set_node_view(
            node,
            NodeView::new(Point::new(0.0, 0.0), Size::new(100.0, 60.0), "idle"),
        );
        projection.set_port_view(port, PortView::new("value-0"));
        projection.set_edge_view(edge, EdgeView::new("normal"));

        let geom_rev = projection.geometry_revision();
        let order_rev = projection.order_revision();
        let style_rev = projection.style_revision();

        // Metadata-only updates leave geometry and order revisions untouched.
        projection
            .update_node_view(node, |view| view.meta = "running")
            .expect("node view exists");
        projection
            .update_port_view(port, |view| {
                view.meta = "value-1";
                view.hit_radius = 12.0;
            })
            .expect("port view exists");
        projection
            .update_edge_view(edge, |view| view.meta = "highlighted")
            .expect("edge view exists");

        assert_eq!(
            projection.geometry_revision(),
            geom_rev,
            "metadata and hit_radius edits must not bump geometry_revision"
        );
        assert_eq!(
            projection.order_revision(),
            order_rev,
            "metadata edits must not bump order_revision"
        );
        assert!(
            projection.style_revision() > style_rev,
            "metadata edits must bump style_revision"
        );

        // z_index edits bump order_revision but not geometry_revision.
        projection
            .update_node_view(node, |view| view.z_index = 4)
            .expect("node view exists");
        assert_eq!(
            projection.geometry_revision(),
            geom_rev,
            "z_index edits must not bump geometry_revision"
        );
        assert!(
            projection.order_revision() > order_rev,
            "z_index edits must bump order_revision"
        );

        let order_after_node_z = projection.order_revision();
        projection
            .update_edge_view(edge, |view| view.z_index = 2)
            .expect("edge view exists");
        assert_eq!(projection.geometry_revision(), geom_rev);
        assert!(projection.order_revision() > order_after_node_z);

        // Anchor offset and edge hidden changes bump geometry_revision.
        projection
            .update_port_view(port, |view| view.anchor_offset = Vec2::new(0.0, 4.0))
            .expect("port view exists");
        assert!(projection.geometry_revision() > geom_rev);

        let geom_after_port = projection.geometry_revision();
        projection
            .update_edge_view(edge, |view| view.hidden = true)
            .expect("edge view exists");
        assert!(projection.geometry_revision() > geom_after_port);
    }

    #[test]
    fn prune_stale_removes_dead_views_without_bumping_geometry_or_order_revisions() {
        use crate::graph::{GraphDoc, NodeData, PortDirection};

        let mut doc = GraphDoc::<(), (), ()>::new();
        let live = doc.add_node(NodeData { meta: () });
        let dead = doc.add_node(NodeData { meta: () });
        let live_out = doc.add_port(live, PortDirection::Output, ()).unwrap();
        let dead_in = doc.add_port(dead, PortDirection::Input, ()).unwrap();
        let edge = doc.add_edge(live_out, dead_in, ()).unwrap();

        let mut projection = GraphProjection::<(), (), ()>::new();
        projection.set_node_view(
            live,
            NodeView::new(Point::new(0.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_node_view(
            dead,
            NodeView::new(Point::new(100.0, 0.0), Size::new(80.0, 60.0), ()),
        );
        projection.set_port_view(live_out, PortView::new(()));
        projection.set_port_view(dead_in, PortView::new(()));
        projection.set_edge_view(edge, EdgeView::new(()));

        let _ = doc.remove_node(dead);
        let geom_before = projection.geometry_revision();
        let order_before = projection.order_revision();
        let rev_before = projection.revision();

        assert!(projection.prune_stale(&doc));
        assert!(projection.node_view(live).is_some());
        assert!(projection.node_view(dead).is_none());
        assert!(projection.port_view(live_out).is_some());
        assert!(projection.port_view(dead_in).is_none());
        assert!(projection.edge_view(edge).is_none());
        assert!(projection.revision() > rev_before);
        assert_eq!(projection.geometry_revision(), geom_before);
        assert_eq!(projection.order_revision(), order_before);

        assert!(
            !projection.prune_stale(&doc),
            "second prune with no stale entries should be a no-op"
        );
    }
}
