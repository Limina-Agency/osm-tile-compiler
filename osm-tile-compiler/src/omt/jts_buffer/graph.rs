//! The planar graph build of `BufferBuilder` and `OverlayOp` with
//! `PolygonBuilder`: edge end order, depths and rings.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};

use geo::Orientation;
use geo_types::{Coord, LineString, MultiPolygon, Polygon};
use smallvec::{SmallVec, smallvec};

use super::noding::{Noded, key, point_order};
use super::{Envelope, Point, orientation, signed_area};

/// Which JTS polygon builder input order a result follows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// `BufferBuilder`: subgraphs from the lowest node, in depth-first order.
    Buffer,
    /// `OverlayOp`: noded edges in input order.
    Overlay,
}

/// The directed edges out of a node, in order; most have two or four.
type Star = SmallVec<[usize; 4]>;

/// JTS `EdgeEnd` order around a node: by quadrant from north-east, then
/// counter-clockwise.
pub(super) fn edge_end_order(origin: Point, a: Point, b: Point) -> std::cmp::Ordering {
    let quadrant = |p: Point| {
        let (dx, dy) = (p[0] - origin[0], p[1] - origin[1]);
        match (dx >= 0.0, dy >= 0.0) {
            (true, true) => 0,
            (false, true) => 1,
            (false, false) => 2,
            (true, false) => 3,
        }
    };
    quadrant(a)
        .cmp(&quadrant(b))
        .then_with(|| match orientation(origin, a, b) {
            Orientation::CounterClockwise => std::cmp::Ordering::Less,
            Orientation::Clockwise => std::cmp::Ordering::Greater,
            Orientation::Collinear => std::cmp::Ordering::Equal,
        })
}

/// Builds polygons from noded edges as JTS's `BufferBuilder` and `OverlayOp`
/// do with `PolygonBuilder`: edges merged when equal, depths propagated
/// around the nodes from the outside of each connected subgraph, the
/// directed edges with depth >= 1 on their right and <= 0 on their left
/// linked into maximal and then minimal rings, and holes assigned to shells.
/// Rings keep JTS's start and orientation. `None` where JTS would throw.
pub(super) fn build(noded: Vec<Noded>, mode: Mode) -> Option<MultiPolygon<f64>> {
    // insertUniqueEdge
    let mut edges = Vec::<(Vec<Point>, i64)>::with_capacity(noded.len());
    // Each edge is looked up by its coordinates in whichever direction
    // orders first, with the direction it was inserted in: by a hash of the
    // start of that sequence of keys, then comparing the sequences of the edges
    // that share the hash (chained through `same_hash`).
    let mut lookup = HashMap::<u64, usize>::default();
    lookup.reserve(noded.len());
    let mut stored_reversed = Vec::<bool>::with_capacity(noded.len());
    let mut same_hash = Vec::<usize>::with_capacity(noded.len());
    fn canonical(points: &[Point], reversed: bool) -> impl Iterator<Item = (u64, u64)> + '_ {
        let n = points.len();
        (0..n).map(move |i| key(points[if reversed { n - 1 - i } else { i }]))
    }
    for Noded { points, delta } in noded {
        if points.len() < 2 || (points.len() == 2 && points[0] == points[1]) {
            continue;
        }
        let reversed = points
            .iter()
            .rev()
            .map(|&p| key(p))
            .lt(points.iter().map(|&p| key(p)));
        let hash = {
            use std::hash::{Hash, Hasher};
            let mut hasher = rustc_hash::FxHasher::default();
            // The first few tell almost all edges apart, and the rest of
            // those they do not is compared below.
            points.len().hash(&mut hasher);
            for k in canonical(&points, reversed).take(4) {
                k.hash(&mut hasher);
            }
            hasher.finish()
        };
        let mut found = None;
        let mut e = lookup.get(&hash).copied().unwrap_or(usize::MAX);
        while e != usize::MAX {
            if edges[e].0.len() == points.len()
                && canonical(&edges[e].0, stored_reversed[e]).eq(canonical(&points, reversed))
            {
                found = Some(e);
                break;
            }
            e = same_hash[e];
        }
        match found {
            Some(e) => {
                if stored_reversed[e] == reversed {
                    edges[e].1 += delta;
                } else {
                    edges[e].1 -= delta;
                }
            }
            None => {
                let index = edges.len();
                same_hash.push(lookup.insert(hash, index).unwrap_or(usize::MAX));
                stored_reversed.push(reversed);
                edges.push((points, delta));
            }
        }
    }
    if edges.is_empty() {
        return Some(MultiPolygon(vec![]));
    }
    let overlay = match mode {
        Mode::Overlay => Some(overlay_depths(&edges)?),
        // The segment graph also rejects an edge with no two distinct
        // coordinates.
        Mode::Buffer => {
            if edges
                .iter()
                .any(|(points, _)| points.windows(2).all(|w| key(w[0]) == key(w[1])))
            {
                return None;
            }
            None
        }
    };
    // JTS directed edges: 2e along the edge, 2e + 1 against it. A JTS
    // result edge has the interior on its right. Appends the points of `d`,
    // without the first unless `first`.
    let extend_edge_points = |out: &mut Vec<Point>, d: usize, first: bool| {
        let points = &edges[d / 2].0;
        let skip = usize::from(!first);
        if d.is_multiple_of(2) {
            out.extend_from_slice(&points[skip..]);
        } else {
            out.extend(points.iter().rev().skip(skip).copied());
        }
    };
    let start_of = |d: usize| {
        key(edges[d / 2].0[if d.is_multiple_of(2) {
            0
        } else {
            edges[d / 2].0.len() - 1
        }])
    };
    let second_of = |d: usize| {
        let points = &edges[d / 2].0;
        if d.is_multiple_of(2) {
            points[1]
        } else {
            points[points.len() - 2]
        }
    };
    // Node stars of the JTS graph.
    let mut nodes = HashMap::<(u64, u64), usize>::default();
    nodes.reserve(edges.len() * 2);
    let mut node_points = Vec::<Point>::new();
    let mut star = Vec::<Star>::new();
    let mut node_index = Vec::with_capacity(edges.len() * 2);
    for d in 0..edges.len() * 2 {
        let k = start_of(d);
        let n = *nodes.entry(k).or_insert_with(|| {
            let points = &edges[d / 2].0;
            node_points.push(if d.is_multiple_of(2) {
                points[0]
            } else {
                points[points.len() - 1]
            });
            star.push(smallvec![]);
            star.len() - 1
        });
        node_index.push(n);
        // EdgeEndStar keeps its ends in a TreeMap: an end in the same
        // direction as an earlier one replaces it.
        let origin = node_points[n];
        let list = &mut star[n];
        match list.binary_search_by(|&e| edge_end_order(origin, second_of(e), second_of(d))) {
            Ok(i) => list[i] = d,
            Err(i) => list.insert(i, d),
        }
    }
    let node_of = |d: usize| node_index[d];
    // JTS edge depth delta of a directed edge: left minus right.
    let edge_delta = |d: usize| {
        if d.is_multiple_of(2) {
            edges[d / 2].1
        } else {
            -edges[d / 2].1
        }
    };
    // createSubgraphs over the node map, sorted by coordinate; each
    // BufferSubgraph collects its nodes' stars depth-first. Subgraphs are
    // then processed by decreasing rightmost x.
    let subgraphs = if mode == Mode::Buffer {
        let mut sorted = (0..node_points.len()).collect::<Vec<_>>();
        sorted.sort_by_cached_key(|&n| point_order(node_points[n]));
        let mut visited = vec![false; node_points.len()];
        let mut subgraphs = Vec::<(f64, Vec<usize>)>::new();
        for &n in &sorted {
            if visited[n] {
                continue;
            }
            let mut list = Vec::new();
            let mut rightmost = f64::NEG_INFINITY;
            let mut stack = vec![n];
            while let Some(node) = stack.pop() {
                visited[node] = true;
                for &d in &star[node] {
                    list.push(d);
                    for p in &edges[d / 2].0 {
                        rightmost = rightmost.max(p[0]);
                    }
                    let other = node_of(d ^ 1);
                    if !visited[other] {
                        stack.push(other);
                    }
                }
            }
            subgraphs.push((rightmost, list));
        }
        subgraphs.sort_by(|a, b| b.0.total_cmp(&a.0));
        subgraphs
    } else {
        vec![]
    };
    // (left, right) depths of each JTS directed edge.
    let mut depths = overlay.unwrap_or_else(|| vec![(None, None); edges.len() * 2]);
    if mode == Mode::Buffer {
        // The y range of each subgraph, which later ones are tested against.
        let spans = if subgraphs.len() > 1 {
            subgraphs
                .iter()
                .map(|(_, list)| y_span(list, &edges))
                .collect()
        } else {
            vec![(f64::NEG_INFINITY, f64::INFINITY); subgraphs.len()]
        };
        for (index, (_, list)) in subgraphs.iter().enumerate() {
            let start = rightmost_edge(list, &edges, &star, &node_of, &second_of)?;
            // SubgraphDepthLocater: the depth the subgraphs already
            // processed give the rightmost coordinate.
            let p = edges[start / 2]
                .0
                .iter()
                .copied()
                .max_by(|a, b| a[0].total_cmp(&b[0]))?;
            let outside = stabbed_depth(p, &subgraphs[..index], &spans, &edges, &depths);
            propagate_depths(start, outside, &star, &node_of, &edge_delta, &mut depths)?;
        }
    }
    let in_result = |d: usize| {
        let (l, r) = depths[d];
        r.is_some_and(|r| r >= 1) && l.is_some_and(|l| l <= 0)
    };
    // DirectedEdgeStar.linkResultDirectedEdges
    let mut next = vec![usize::MAX; edges.len() * 2];
    for list in &star {
        let mut first_out = None;
        let mut incoming = None;
        for out in list
            .iter()
            .copied()
            .filter(|&d| in_result(d) || in_result(d ^ 1))
        {
            let sym = out ^ 1;
            if first_out.is_none() && in_result(out) {
                first_out = Some(out);
            }
            match incoming {
                None => {
                    if in_result(sym) {
                        incoming = Some(sym);
                    }
                }
                Some(i) => {
                    if in_result(out) {
                        next[i] = out;
                        incoming = None;
                    }
                }
            }
        }
        if let Some(i) = incoming {
            next[i] = first_out?;
        }
    }
    // The order PolygonBuilder meets the directed edges in.
    let order = match mode {
        Mode::Overlay => (0..edges.len() * 2).collect::<Vec<_>>(),
        Mode::Buffer => subgraphs.into_iter().flat_map(|(_, list)| list).collect(),
    };
    // buildMaximalEdgeRings
    let mut ring_of = vec![usize::MAX; edges.len() * 2];
    let mut maximal = Vec::<Vec<usize>>::new();
    for &d in &order {
        if !in_result(d) || ring_of[d] != usize::MAX {
            continue;
        }
        let mut ring = Vec::new();
        let mut e = d;
        loop {
            if e == usize::MAX || ring_of[e] != usize::MAX {
                // "Directed Edge visited twice during ring-building".
                return None;
            }
            ring_of[e] = maximal.len();
            ring.push(e);
            e = next[e];
            if e == d {
                break;
            }
        }
        maximal.push(ring);
    }
    let points_of = |ring: &[usize]| {
        let len = 1 + ring
            .iter()
            .map(|&d| edges[d / 2].0.len() - 1)
            .sum::<usize>();
        let mut points = Vec::with_capacity(len);
        for (i, &d) in ring.iter().enumerate() {
            extend_edge_points(&mut points, d, i == 0);
        }
        points
    };
    // A JTS hole is counter-clockwise.
    let is_hole = |points: &[Point]| signed_area(points) > 0.0;
    let mut shells = Vec::<(Vec<Point>, Vec<Vec<Point>>)>::new();
    let mut free_holes = Vec::<Vec<Point>>::new();
    // The maximal ring that last visited each node.
    let mut visited_by = vec![usize::MAX; node_points.len()];
    for (index, ring) in maximal.iter().enumerate() {
        let mut node_visited_twice = false;
        for &d in ring {
            let n = node_of(d);
            if visited_by[n] == index {
                node_visited_twice = true;
                break;
            }
            visited_by[n] = index;
        }
        if !node_visited_twice {
            let points = points_of(ring);
            if is_hole(&points) {
                free_holes.push(points);
            } else {
                shells.push((points, vec![]));
            }
            continue;
        }
        // linkMinimalDirectedEdges: clockwise around each node, over the
        // edges of this maximal ring.
        let mut next_min = HashMap::<usize, usize>::default();
        let mut done = HashSet::default();
        for &d in ring {
            let n = node_of(d);
            if !done.insert(n) {
                continue;
            }
            let mut first_out = None;
            let mut incoming = None;
            for out in star[n]
                .iter()
                .copied()
                .filter(|&e| in_result(e) || in_result(e ^ 1))
                .rev()
            {
                let sym = out ^ 1;
                if first_out.is_none() && ring_of[out] == index {
                    first_out = Some(out);
                }
                match incoming {
                    None => {
                        if ring_of[sym] == index {
                            incoming = Some(sym);
                        }
                    }
                    Some(i) => {
                        if ring_of[out] == index {
                            next_min.insert(i, out);
                            incoming = None;
                        }
                    }
                }
            }
            if let Some(i) = incoming {
                next_min.insert(i, first_out?);
            }
        }
        // buildMinimalRings from the maximal ring's start.
        let mut assigned = HashSet::default();
        let mut minimal = Vec::new();
        for &d in ring {
            if assigned.contains(&d) {
                continue;
            }
            let mut min_ring = Vec::new();
            let mut e = d;
            loop {
                if !assigned.insert(e) {
                    return None;
                }
                min_ring.push(e);
                e = *next_min.get(&e)?;
                if e == d {
                    break;
                }
            }
            minimal.push(points_of(&min_ring));
        }
        // findShell: at most one shell, which keeps the other rings as holes.
        let shell_count = minimal.iter().filter(|r| !is_hole(r)).count();
        if shell_count > 1 {
            // "found two shells in MinimalEdgeRing list".
            return None;
        }
        if shell_count == 1 {
            let shell = minimal.iter().position(|r| !is_hole(r))?;
            let shell_ring = minimal.remove(shell);
            shells.push((shell_ring, minimal));
        } else {
            free_holes.extend(minimal);
        }
    }
    place_free_holes(&mut shells, free_holes)?;
    let line = |ring: Vec<Point>| {
        LineString::new(
            ring.into_iter()
                .map(|p| Coord { x: p[0], y: p[1] })
                .collect(),
        )
    };
    Some(MultiPolygon(
        shells
            .into_iter()
            .map(|(shell, holes)| Polygon::new(line(shell), holes.into_iter().map(line).collect()))
            .collect(),
    ))
}

/// `PolygonBuilder.placeFreeHoles` with `findEdgeRingContaining`: each hole
/// goes to the smallest shell that contains it. `None` where JTS cannot
/// assign a hole.
pub(super) fn place_free_holes(
    shells: &mut [(Vec<Point>, Vec<Vec<Point>>)],
    free_holes: Vec<Vec<Point>>,
) -> Option<()> {
    if free_holes.is_empty() {
        return Some(());
    }
    let envelope = |ring: &[Point]| {
        let (mut min, mut max) = ([f64::INFINITY; 2], [f64::NEG_INFINITY; 2]);
        for p in ring {
            for axis in 0..2 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        (min, max)
    };
    let contains = |(amin, amax): Envelope, (bmin, bmax): Envelope| {
        amin[0] <= bmin[0] && amin[1] <= bmin[1] && amax[0] >= bmax[0] && amax[1] >= bmax[1]
    };
    let shell_envelopes = shells.iter().map(|(s, _)| envelope(s)).collect::<Vec<_>>();
    for hole in free_holes {
        let hole_envelope = envelope(&hole);
        let mut best: Option<usize> = None;
        for (s, shell_envelope) in shell_envelopes.iter().enumerate() {
            if !contains(*shell_envelope, hole_envelope) {
                continue;
            }
            let shell = &shells[s].0;
            let Some(test) = hole.iter().find(|p| !shell.contains(p)) else {
                continue;
            };
            if !in_ring_or_boundary(*test, shell) {
                continue;
            }
            if best.is_none_or(|b| contains(shell_envelopes[b], *shell_envelope)) {
                best = Some(s);
            }
        }
        // "unable to assign hole to a shell".
        shells[best?].1.push(hole);
    }
    Some(())
}

/// The (left, right) depths of each JTS directed edge of an overlay's
/// edges, propagated around a graph of their segments.
fn overlay_depths(edges: &[(Vec<Point>, i64)]) -> Option<Vec<(Option<i64>, Option<i64>)>> {
    // Depths are propagated on the segments, whose every vertex is a node.
    let point_count: usize = edges.iter().map(|(points, _)| points.len()).sum();
    let mut vertices = Vec::<Point>::with_capacity(point_count);
    let mut ids = HashMap::<(u64, u64), usize>::default();
    ids.reserve(point_count);
    let mut id = |p: Point, vertices: &mut Vec<Point>| {
        *ids.entry(key(p)).or_insert_with(|| {
            vertices.push(p);
            vertices.len() - 1
        })
    };
    let mut segment_index = HashMap::<(usize, usize), usize>::default();
    segment_index.reserve(point_count);
    let mut segments = Vec::<((usize, usize), i64)>::with_capacity(point_count);
    // The first segment of each edge, as a half-edge in the edge's direction.
    let mut edge_first = Vec::with_capacity(edges.len());
    for (points, delta) in edges {
        let mut first = None;
        for pair in points.windows(2) {
            let (u, v) = (id(pair[0], &mut vertices), id(pair[1], &mut vertices));
            if u == v {
                continue;
            }
            let k = (u.min(v), u.max(v));
            let s = *segment_index.entry(k).or_insert_with(|| {
                segments.push((k, 0));
                segments.len() - 1
            });
            segments[s].1 += if u < v { *delta } else { -*delta };
            first.get_or_insert(2 * s + usize::from(u > v));
        }
        edge_first.push(first?);
    }
    let from = |h: usize| {
        let (a, b) = segments[h / 2].0;
        if h.is_multiple_of(2) { a } else { b }
    };
    let to = |h: usize| from(h ^ 1);
    // Depth on the left minus depth on the right.
    let delta = |h: usize| {
        if h.is_multiple_of(2) {
            segments[h / 2].1
        } else {
            -segments[h / 2].1
        }
    };
    // The half-edges out of each vertex, in one vector: those of vertex v
    // are `out_edges[out_start[v]..out_start[v + 1]]`, in star order.
    let mut out_start = vec![0usize; vertices.len() + 1];
    for h in 0..segments.len() * 2 {
        out_start[from(h) + 1] += 1;
    }
    for v in 0..vertices.len() {
        out_start[v + 1] += out_start[v];
    }
    let mut out_edges = vec![0usize; segments.len() * 2];
    let mut fill = out_start[..vertices.len()].to_vec();
    for h in 0..segments.len() * 2 {
        let v = from(h);
        out_edges[fill[v]] = h;
        fill[v] += 1;
    }
    let sort_star = |vertex: usize, out_edges: &mut [usize]| {
        let origin = vertices[vertex];
        out_edges[out_start[vertex]..out_start[vertex + 1]].sort_by(|&g, &h| {
            edge_end_order(origin, vertices[to(g)], vertices[to(h)]).then(g.cmp(&h))
        });
    };
    // Two edges are next to each other in either order, so the star of most
    // vertices is sorted only where it starts a component.
    for vertex in 0..vertices.len() {
        if out_start[vertex + 1] - out_start[vertex] > 2 {
            sort_star(vertex, &mut out_edges);
        }
    }
    // Connected components (BufferBuilder.createSubgraphs).
    let mut parent = (0..vertices.len()).collect::<Vec<_>>();
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut components = vertices.len();
    for ((a, b), _) in &segments {
        let (ra, rb) = (root(&mut parent, *a), root(&mut parent, *b));
        components -= usize::from(ra != rb);
        parent[ra] = rb;
    }
    // (root, vertex) of every vertex with an edge, by root and then vertex:
    // the components in order of their roots.
    let mut by_root = (0..vertices.len())
        .filter(|&v| out_start[v] < out_start[v + 1])
        .map(|v| (root(&mut parent, v), v))
        .collect::<Vec<_>>();
    if components > 1 {
        by_root.sort_unstable();
    }
    let segment_roots = if components > 1 {
        let of = |((a, _), _): &((usize, usize), i64)| root(&mut parent, *a);
        segments.iter().map(of).collect()
    } else {
        vec![]
    };
    // Depth on the right of each half-edge; the left is right + delta.
    let mut right = vec![None::<i64>; segments.len() * 2];
    // Shared by the components' searches, which stay each in its own.
    let mut visited = vec![false; vertices.len()];
    for members in by_root.chunk_by(|a, b| a.0 == b.0) {
        let component = &members[0].0;
        // The rightmost vertex; the sector around it containing +x is
        // outside this component, at the depth the other components give
        // that point (SubgraphDepthLocater).
        let start = members.iter().map(|&(_, v)| v).max_by(|&a, &b| {
            vertices[a][0]
                .total_cmp(&vertices[b][0])
                .then(vertices[a][1].total_cmp(&vertices[b][1]))
        })?;
        let p = vertices[start];
        let mut outside = 0;
        let others = if components > 1 { &segments[..] } else { &[] };
        for (((a, b), d), r) in others.iter().zip(&segment_roots) {
            if r == component {
                continue;
            }
            let (u, v) = (vertices[*a], vertices[*b]);
            if u[1] <= p[1] {
                if v[1] > p[1] && orientation(u, v, p) == Orientation::CounterClockwise {
                    outside += d;
                }
            } else if v[1] <= p[1] && orientation(u, v, p) == Orientation::Clockwise {
                outside -= d;
            }
        }
        // BufferSubgraph.computeDepths: breadth-first over the nodes, each
        // node's star walked counter-clockwise from an edge of known depth.
        sort_star(start, &mut out_edges);
        let outgoing = |v: usize| &out_edges[out_start[v]..out_start[v + 1]];
        let first = outgoing(start)[0];
        right[first] = Some(outside);
        right[first ^ 1] = Some(outside + delta(first));
        let mut queue = std::collections::VecDeque::from([start]);
        visited[start] = true;
        while let Some(node) = queue.pop_front() {
            let star = outgoing(node);
            let seed = (0..star.len()).find(|&i| right[star[i]].is_some())?;
            // DirectedEdgeStar.computeDepths
            let target = right[star[seed]]?;
            let mut current = target + delta(star[seed]);
            for offset in 1..star.len() {
                let h = star[(seed + offset) % star.len()];
                // A depth already known from another node must agree; when
                // it does not, the noded curves cross somewhere unnoded and
                // JTS's ring building fails, so the caller retries snapped.
                if right[h].is_some_and(|known| known != current) {
                    return None;
                }
                right[h] = Some(current);
                // copySymDepths: the twin's right is this edge's left.
                right[h ^ 1] = Some(current + delta(h));
                current += delta(h);
            }
            if current != target {
                // TopologyException("depth mismatch").
                return None;
            }
            for &h in star {
                let next = to(h);
                if !visited[next] {
                    visited[next] = true;
                    queue.push_back(next);
                }
            }
        }
    }
    let mut depths = vec![(None::<i64>, None::<i64>); edges.len() * 2];
    for (d, entry) in depths.iter_mut().enumerate() {
        let h = edge_first[d / 2] ^ (d % 2);
        *entry = (right[h].map(|r| r + delta(h)), right[h]);
    }
    Some(depths)
}

/// The least and greatest y of a subgraph's edges.
fn y_span(list: &[usize], edges: &[(Vec<Point>, i64)]) -> (f64, f64) {
    list.iter()
        .flat_map(|&d| &edges[d / 2].0)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), q| {
            (lo.min(q[1]), hi.max(q[1]))
        })
}

/// JTS `SubgraphDepthLocater.getDepth`: the left depth of the least segment,
/// by `DepthSegment.compareTo`, among the upward segments of the forward
/// directed edges of earlier subgraphs that the ray from `p` towards +x
/// crosses. For valid input this is the winding depth at `p`; for invalid
/// input JTS's choice decides, and `Collections.min` over a comparator that
/// is not transitive depends on the order the segments are met in, which is
/// kept here.
fn stabbed_depth(
    p: Point,
    processed: &[(f64, Vec<usize>)],
    spans: &[(f64, f64)],
    edges: &[(Vec<Point>, i64)],
    depths: &[(Option<i64>, Option<i64>)],
) -> i64 {
    // JTS initialises unset directed-edge depths to -999.
    const UNSET: i64 = -999;
    let mut least: Option<([Point; 2], i64)> = None;
    for ((_, list), &(low, high)) in processed.iter().zip(spans) {
        if p[1] < low || p[1] > high {
            continue;
        }
        for &d in list.iter().filter(|&&d| d % 2 == 0) {
            for pair in edges[d / 2].0.windows(2) {
                let flipped = pair[0][1] > pair[1][1];
                let seg = if flipped {
                    [pair[1], pair[0]]
                } else {
                    [pair[0], pair[1]]
                };
                if seg[0][0].max(seg[1][0]) < p[0]
                    || seg[0][1] == seg[1][1]
                    || p[1] < seg[0][1]
                    || p[1] > seg[1][1]
                    || orientation(seg[0], seg[1], p) == Orientation::Clockwise
                {
                    continue;
                }
                let (left, right) = depths[d];
                let depth = if flipped { right } else { left }.unwrap_or(UNSET);
                match &least {
                    Some((best, _)) if depth_segment_cmp(seg, *best).is_ge() => {}
                    _ => least = Some((seg, depth)),
                }
            }
        }
    }
    least.map_or(0, |(_, depth)| depth)
}

/// `SubgraphDepthLocater.DepthSegment.compareTo` on upward segments.
fn depth_segment_cmp(a: [Point; 2], b: [Point; 2]) -> std::cmp::Ordering {
    let min = |s: [Point; 2], k: usize| s[0][k].min(s[1][k]);
    let max = |s: [Point; 2], k: usize| s[0][k].max(s[1][k]);
    if min(a, 0) >= max(b, 0)
        || max(a, 0) <= min(b, 0)
        || min(a, 1) >= max(b, 1)
        || max(a, 1) <= min(b, 1)
    {
        // LineSegment.compareTo: p0, then p1, each by x then y.
        let coordinate = |p: Point, q: Point| p[0].total_cmp(&q[0]).then(p[1].total_cmp(&q[1]));
        return coordinate(a[0], b[0]).then(coordinate(a[1], b[1]));
    }
    // LineSegment.orientationIndex.
    let index = |s: [Point; 2], q: Point| match orientation(s[0], s[1], q) {
        Orientation::CounterClockwise => 1,
        Orientation::Clockwise => -1,
        Orientation::Collinear => 0,
    };
    let orientation_index = |s: [Point; 2], t: [Point; 2]| {
        let (o0, o1) = (index(s, t[0]), index(s, t[1]));
        if o0 >= 0 && o1 >= 0 {
            o0.max(o1)
        } else if o0 <= 0 && o1 <= 0 {
            o0.min(o1)
        } else {
            0
        }
    };
    let mut result = orientation_index(a, b);
    if result == 0 {
        result = -orientation_index(b, a);
    }
    result.cmp(&0)
}

/// `RightmostEdgeFinder.findEdge`: a directed edge of the subgraph whose
/// right side is outside it.
fn rightmost_edge(
    list: &[usize],
    edges: &[(Vec<Point>, i64)],
    star: &[Star],
    node_of: &impl Fn(usize) -> usize,
    second_of: &impl Fn(usize) -> Point,
) -> Option<usize> {
    let mut best: Option<(usize, usize, Point)> = None;
    // checkForRightmostCoordinate over the forward directed edges.
    let check = |d: usize, best: &mut Option<(usize, usize, Point)>| {
        let points = &edges[d / 2].0;
        for (i, &p) in points[..points.len() - 1].iter().enumerate() {
            if best.is_none_or(|(_, _, c)| p[0] > c[0]) {
                *best = Some((d, i, p));
            }
        }
    };
    for &d in list {
        if d.is_multiple_of(2) {
            check(d, &mut best);
        }
    }
    let (mut de, mut index, coord) = best?;
    let points = |d: usize| &edges[d / 2].0;
    if index == 0 {
        // findRightmostEdgeAtNode: DirectedEdgeStar.getRightmostEdge.
        let ends = &star[node_of(de)];
        let northern = |d: usize| second_of(d)[1] >= edges_start(edges, d)[1];
        let first = *ends.first()?;
        let last = *ends.last()?;
        de = if ends.len() == 1 || (northern(first) && northern(last)) {
            first
        } else if !northern(first) && !northern(last) {
            last
        } else if second_of(first)[1] != edges_start(edges, first)[1] {
            first
        } else if second_of(last)[1] != edges_start(edges, last)[1] {
            last
        } else {
            // "found two horizontal edges incident on node".
            return None;
        };
        if de % 2 == 1 {
            de ^= 1;
            index = points(de).len() - 1;
        }
    } else {
        // findRightmostEdgeAtVertex
        let pts = points(de);
        let (prev, next) = (pts[index - 1], pts[index + 1]);
        let turn = orientation(coord, next, prev);
        if (prev[1] < coord[1] && next[1] < coord[1] && turn == Orientation::CounterClockwise)
            || (prev[1] > coord[1] && next[1] > coord[1] && turn == Orientation::Clockwise)
        {
            index -= 1;
        }
    }
    // getRightmostSide, on the edge's own coordinates.
    let side_of = |i: isize| -> Option<bool> {
        let pts = points(de);
        if i < 0 || i as usize + 1 >= pts.len() {
            return None;
        }
        let (a, b) = (pts[i as usize], pts[i as usize + 1]);
        if a[1] == b[1] {
            return None;
        }
        // true for Position.LEFT
        Some(a[1] >= b[1])
    };
    let left = side_of(index as isize).or_else(|| side_of(index as isize - 1));
    Some(if left == Some(true) { de ^ 1 } else { de })
}

fn edges_start(edges: &[(Vec<Point>, i64)], d: usize) -> Point {
    let points = &edges[d / 2].0;
    if d.is_multiple_of(2) {
        points[0]
    } else {
        points[points.len() - 1]
    }
}

/// `BufferSubgraph.computeDepth`: the right of `start` is at `outside`; the
/// depths spread breadth-first over the nodes. `None` where JTS throws.
fn propagate_depths(
    start: usize,
    outside: i64,
    star: &[Star],
    node_of: &impl Fn(usize) -> usize,
    edge_delta: &impl Fn(usize) -> i64,
    depths: &mut [(Option<i64>, Option<i64>)],
) -> Option<()> {
    // DirectedEdge.setDepth refuses a different depth than one assigned.
    fn set(slot: &mut Option<i64>, value: i64) -> Option<()> {
        if slot.is_some_and(|v| v != value) {
            return None;
        }
        *slot = Some(value);
        Some(())
    }
    // setEdgeDepths(RIGHT, depth)
    let set_right = |d: usize, depth: i64, depths: &mut [(Option<i64>, Option<i64>)]| {
        set(&mut depths[d].1, depth)?;
        set(&mut depths[d].0, depth + edge_delta(d))
    };
    let copy_sym = |d: usize, depths: &mut [(Option<i64>, Option<i64>)]| {
        let (l, r) = depths[d];
        if let Some(r) = r {
            set(&mut depths[d ^ 1].0, r)?;
        }
        if let Some(l) = l {
            set(&mut depths[d ^ 1].1, l)?;
        }
        Some(())
    };
    set_right(start, outside, depths)?;
    copy_sym(start, depths)?;
    let mut visited = vec![false; depths.len()];
    visited[start] = true;
    let first = node_of(start);
    let mut seen = vec![false; star.len()];
    seen[first] = true;
    let mut queue = std::collections::VecDeque::from([first]);
    while let Some(n) = queue.pop_front() {
        let list = &star[n];
        // computeNodeDepth
        let index = list.iter().position(|&d| visited[d] || visited[d ^ 1])?;
        let de = list[index];
        let start_depth = depths[de].0?;
        let target = depths[de].1?;
        let mut current = start_depth;
        for &d in list[index + 1..].iter().chain(&list[..index]) {
            set_right(d, current, depths)?;
            current = depths[d].0?;
        }
        if current != target {
            // "depth mismatch".
            return None;
        }
        for &d in list {
            visited[d] = true;
            copy_sym(d, depths)?;
        }
        for &d in list {
            if visited[d ^ 1] {
                continue;
            }
            let other = node_of(d ^ 1);
            if !std::mem::replace(&mut seen[other], true) {
                queue.push_back(other);
            }
        }
    }
    Some(())
}

/// `PointLocation.isInRing`: inside or on the boundary.
fn in_ring_or_boundary(p: Point, ring: &[Point]) -> bool {
    for pair in ring.windows(2) {
        if p[0] >= pair[0][0].min(pair[1][0])
            && p[0] <= pair[0][0].max(pair[1][0])
            && p[1] >= pair[0][1].min(pair[1][1])
            && p[1] <= pair[0][1].max(pair[1][1])
            && orientation(pair[0], pair[1], p) == Orientation::Collinear
        {
            return true;
        }
    }
    in_ring(p, ring)
}

/// Strict point-in-ring by crossing number with exact orientation.
fn in_ring(p: Point, ring: &[Point]) -> bool {
    let mut winding = 0;
    for pair in ring.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a[1] <= p[1] {
            if b[1] > p[1] && orientation(a, b, p) == Orientation::CounterClockwise {
                winding += 1;
            }
        } else if b[1] <= p[1] && orientation(a, b, p) == Orientation::Clockwise {
            winding -= 1;
        }
    }
    winding != 0
}
