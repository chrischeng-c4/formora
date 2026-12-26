//! Height-filtered planar collision, camera clipping and waypoint routing.
use glam::DVec2;

// Retreat half a millimetre from contact so subsequent queries can start safely.
const SKIN: f64 = 0.0005;
const MAX_CACHED_BARRIERS: usize = 256;
const MAX_CACHED_NODES: usize = 1024;

/// An oriented rectangle in (x, along) world metres. Height extends from zero.
/// Angles are counterclockwise in radians. Half extents are nonnegative.
#[derive(Debug, Clone, Copy)]
pub struct Barrier {
    pub center: [f32; 2],
    pub half: [f32; 2],
    pub angle: f32,
    pub height: f32,
}

impl Barrier {
    fn geometry_bits(self) -> [u32; 6] {
        let [x, y] = self.center;
        let [width, depth] = self.half;
        [x, y, width, depth, self.angle, self.height].map(f32::to_bits)
    }

    pub fn blocks_disc(&self, p: [f32; 2], radius: f32, height: f32) -> bool {
        !free(std::slice::from_ref(self), p, radius, height)
    }

    pub fn blocks_segment(&self, start: [f32; 2], end: [f32; 2], radius: f32, height: f32) -> bool {
        !clear(std::slice::from_ref(self), start, end, radius, height)
    }
}

/// A rigid door leaf anchored at one endpoint. Thickness is its full width.
#[derive(Debug, Clone, Copy)]
pub struct Hinge {
    pub pivot: [f32; 2],
    pub length: f32,
    pub thickness: f32,
    pub height: f32,
    pub closed: f32,
    pub swing: f32,
}

impl Hinge {
    /// Construct the collision panel at the given openness, clamped to 0..=1.
    /// Zero is closed; its length follows the direction at `closed` radians.
    /// Non-finite or negative geometry produces an invalid, blocking panel.
    pub fn panel(&self, openness: f32) -> Barrier {
        let angle = self.closed + self.swing * openness.clamp(0.0, 1.0);
        let half = self.length * 0.5;
        let (sin, cos) = libm::sincosf(angle);
        Barrier {
            center: [self.pivot[0] + cos * half, self.pivot[1] + sin * half],
            half: [half, self.thickness * 0.5],
            angle,
            height: self.height,
        }
    }
}

fn point(p: [f32; 2]) -> DVec2 {
    DVec2::from_array(p.map(f64::from))
}

fn output(p: DVec2) -> [f32; 2] {
    p.to_array().map(|v| v as f32)
}

#[derive(Clone, Copy)]
struct Obstacle {
    center: DVec2,
    half: DVec2,
    axis: DVec2,
    bounds: DVec2,
}

impl Obstacle {
    fn new(barrier: &Barrier) -> Option<Self> {
        let center = point(barrier.center);
        let half = point(barrier.half);
        if !center.is_finite()
            || !half.is_finite()
            || half.min_element() < 0.0
            || !barrier.angle.is_finite()
            || !barrier.height.is_finite()
            || barrier.height < 0.0
        {
            return None;
        }
        let (sin, cos) = libm::sincos(f64::from(barrier.angle));
        let axis = DVec2::new(cos, sin);
        let bounds = axis.abs() * half.x + axis.perp().abs() * half.y;
        Some(Self {
            center,
            half,
            axis,
            bounds,
        })
    }

    fn local_vector(self, v: DVec2) -> DVec2 {
        DVec2::new(v.dot(self.axis), v.dot(self.axis.perp()))
    }

    fn world_vector(self, v: DVec2) -> DVec2 {
        self.axis * v.x + self.axis.perp() * v.y
    }

    fn contains(self, p: DVec2, radius: f64) -> bool {
        let relative = p - self.center;
        if (relative.abs() - self.bounds).max_element() > radius {
            return false;
        }
        let local = self.local_vector(relative);
        let closest = local.clamp(-self.half, self.half);
        (local - closest).length_squared() <= radius * radius
    }

    /// The rounded rectangle formed by expanding the obstacle by the disc radius
    /// has four flat sides and four circular corner arcs. Test the swept center
    /// against the union of these features in obstacle-local coordinates.
    fn hit(self, start: DVec2, delta: DVec2, radius: f64, limit: f64) -> Option<Hit> {
        let end = start + delta * limit;
        let bounds = self.bounds + DVec2::splat(radius);
        if (start.min(end) - self.center - bounds).max_element() > 0.0
            || (self.center - bounds - start.max(end)).max_element() > 0.0
        {
            return None;
        }
        let origin = self.local_vector(start - self.center);
        let direction = self.local_vector(delta);
        let mut hit = None;
        let mut record = |t: f64, normal: DVec2| {
            if (0.0..=limit).contains(&t) && hit.as_ref().is_none_or(|h: &Hit| t < h.t) {
                hit = Some(Hit {
                    t,
                    normal: self.world_vector(normal),
                });
            }
        };
        for axis in 0..2 {
            let side = 1 - axis;
            if direction[axis] == 0.0 {
                continue;
            }
            let sign = -direction[axis].signum();
            let t = (sign * (self.half[axis] + radius) - origin[axis]) / direction[axis];
            if (origin[side] + direction[side] * t).abs() <= self.half[side] {
                let mut normal = DVec2::ZERO;
                normal[axis] = sign;
                record(t, normal);
            }
        }
        if radius > 0.0 {
            let length = direction.length();
            if length > 0.0 {
                let unit = direction / length;
                for x in [-self.half.x, self.half.x] {
                    for y in [-self.half.y, self.half.y] {
                        let relative = origin - DVec2::new(x, y);
                        let perpendicular = relative.perp_dot(unit);
                        let discriminant = radius * radius - perpendicular * perpendicular;
                        if discriminant < 0.0 {
                            continue;
                        }
                        let distance = -relative.dot(unit) - discriminant.sqrt();
                        let normal = (relative + unit * distance).normalize_or_zero();
                        record(distance / length, normal);
                    }
                }
            }
        }
        hit
    }
}

#[derive(Clone, Copy)]
struct Hit {
    t: f64,
    normal: DVec2,
}

struct Query {
    obstacles: Vec<Obstacle>,
    radius: f64,
}

impl Query {
    fn new(walls: &[Barrier], radius: f32, height: f32) -> Option<Self> {
        if !radius.is_finite() || radius < 0.0 || !height.is_finite() || height < 0.0 {
            return None;
        }
        let mut obstacles = Vec::with_capacity(walls.len());
        for wall in walls {
            let obstacle = Obstacle::new(wall)?;
            if wall.height >= height {
                obstacles.push(obstacle);
            }
        }
        Some(Self {
            obstacles,
            radius: f64::from(radius),
        })
    }

    fn free(&self, p: DVec2) -> bool {
        p.is_finite()
            && self
                .obstacles
                .iter()
                .all(|obstacle| !obstacle.contains(p, self.radius))
    }

    fn hit(&self, start: DVec2, delta: DVec2) -> Option<Hit> {
        let mut earliest = None;
        for obstacle in &self.obstacles {
            let limit = earliest.map_or(1.0, |hit: Hit| hit.t);
            if let Some(hit) = obstacle.hit(start, delta, self.radius, limit) {
                earliest = Some(hit);
            }
        }
        earliest
    }

    fn clear(&self, start: DVec2, end: DVec2) -> bool {
        self.free(start) && self.free(end) && self.hit(start, end - start).is_none()
    }

    fn before_contact(&self, start: DVec2, delta: DVec2, t: f64) -> DVec2 {
        let distance = delta.length();
        if distance == 0.0 {
            return start;
        }
        let mut retreat = SKIN / distance;
        // Check the rounded f32 output, including shallow grazing contacts.
        for _ in 0..24 {
            let p = point(output(start + delta * (t - retreat).max(0.0)));
            if self.free(p) {
                return p;
            }
            retreat *= 2.0;
        }
        start
    }
}

/// Test whether the whole disc is free of barriers at the query height.
/// Touching, invalid queries and invalid barriers count as blocked.
pub fn free(walls: &[Barrier], p: [f32; 2], radius: f32, height: f32) -> bool {
    Query::new(walls, radius, height).is_some_and(|query| query.free(point(p)))
}

/// Test a swept disc, including both endpoints. A zero radius gives a direct
/// sight segment. Objects strictly below the query height are ignored.
pub fn clear(walls: &[Barrier], start: [f32; 2], end: [f32; 2], radius: f32, height: f32) -> bool {
    Query::new(walls, radius, height).is_some_and(|query| query.clear(point(start), point(end)))
}

/// Clip the segment to just before its first contact, or return the endpoint
/// if unobstructed. Return the start if the start or query is invalid.
pub fn clip(
    walls: &[Barrier],
    start: [f32; 2],
    end: [f32; 2],
    radius: f32,
    height: f32,
) -> [f32; 2] {
    let Some(query) = Query::new(walls, radius, height) else {
        return start;
    };
    let from = point(start);
    let to = point(end);
    if !query.free(from) || !to.is_finite() {
        return start;
    }
    let delta = to - from;
    query.hit(from, delta).map_or_else(
        || if query.free(to) { end } else { start },
        |hit| output(query.before_contact(from, delta, hit.t)),
    )
}

/// Move a disc by its swept displacement, projecting the remainder onto each
/// contact tangent. No time subdivision is needed, even for very thin barriers.
/// The starting point must be free. At most eight contacts are resolved per call.
pub fn slide(
    walls: &[Barrier],
    p: [f32; 2],
    displacement: [f32; 2],
    radius: f32,
    height: f32,
) -> [f32; 2] {
    let Some(query) = Query::new(walls, radius, height) else {
        return p;
    };
    let mut start = point(p);
    let mut delta = point(displacement);
    if !query.free(start) || !delta.is_finite() {
        return p;
    }
    for _ in 0..8 {
        if delta.length_squared() == 0.0 {
            break;
        }
        let Some(hit) = query.hit(start, delta) else {
            let end = point(output(start + delta));
            if query.free(end) {
                start = end;
            }
            break;
        };
        start = query.before_contact(start, delta, hit.t);
        delta *= 1.0 - hit.t;
        delta -= hit.normal * delta.dot(hit.normal).min(0.0);
    }
    output(start)
}

/// Reuse visibility checks for repeated [path] queries against the same scene.
///
/// A change to any barrier, the radius, or the height discards saved checks.
/// The cache retains at most 256 barriers and two visibility tables of up to
/// 1024 points each (one byte per directed check). Larger graphs use the
/// same search without saved checks. Tables are reused only when the exact
/// goal and candidate points match.
/// The cache does not store the returned route.
#[derive(Default)]
pub struct RouteCache {
    geometry: Vec<[u32; 6]>,
    radius_height: [u32; 2],
    square: VisibilityCache,
    rounded: VisibilityCache,
}

impl RouteCache {
    /// Return the same waypoints as [path], testing any new segments as needed.
    pub fn path(
        &mut self,
        walls: &[Barrier],
        start: [f32; 2],
        end: [f32; 2],
        radius: f32,
        height: f32,
    ) -> Option<Vec<[f32; 2]>> {
        if walls.len() > MAX_CACHED_BARRIERS {
            *self = Self::default();
            return path(walls, start, end, radius, height);
        }
        let radius_height = [radius, height].map(f32::to_bits);
        if self.radius_height != radius_height
            || !self
                .geometry
                .iter()
                .copied()
                .eq(walls.iter().map(|wall| wall.geometry_bits()))
        {
            self.geometry = walls.iter().map(|wall| wall.geometry_bits()).collect();
            self.radius_height = radius_height;
            self.square.invalidate();
            self.rounded.invalidate();
        }
        path_impl(walls, start, end, radius, height, Some(self))
    }
}

#[derive(Default)]
struct VisibilityCache {
    points: Vec<[u64; 2]>,
    checks: Vec<u8>,
}

impl VisibilityCache {
    fn invalidate(&mut self) {
        self.points.clear();
        self.checks.clear();
    }

    fn prepare(&mut self, points: &[DVec2]) {
        // Preserve the exact point order and bits, including signed zero.
        // The goal is included, but the moving start is deliberately excluded.
        let bits = |p: &DVec2| p.to_array().map(f64::to_bits);
        if !self.points.iter().copied().eq(points.iter().map(bits)) {
            self.points = points.iter().map(bits).collect();
            let size = points.len() * points.len();
            if self.checks.capacity() < size {
                self.checks = vec![0; size];
            } else {
                self.checks.clear();
                self.checks.resize(size, 0);
            }
        }
    }

    fn visible(
        &mut self,
        index: &SpatialIndex,
        nodes: &[DVec2],
        a: usize,
        b: usize,
        radius: f64,
    ) -> bool {
        // Store each direction separately. A contact at the limit can depend
        // on rounding, so reversing the sweep cannot reuse its result.
        let entry = &mut self.checks[(a - 1) * self.points.len() + b - 1];
        if *entry == 0 {
            let visible = index.visible(nodes[a], nodes[b], radius);
            *entry = if visible { 1 } else { 2 };
        }
        *entry == 1
    }
}

/// Find waypoints around obstacles using a visibility graph. Every returned
/// segment is tested against the swept disc. The first waypoint is after the
/// start and the last is the goal. Recompute after moving barriers (such as doors).
/// Returns `None` if no candidate route is found or either endpoint is blocked.
pub fn path(
    walls: &[Barrier],
    start: [f32; 2],
    end: [f32; 2],
    radius: f32,
    height: f32,
) -> Option<Vec<[f32; 2]>> {
    path_impl(walls, start, end, radius, height, None)
}

fn path_impl(
    walls: &[Barrier],
    start: [f32; 2],
    end: [f32; 2],
    radius: f32,
    height: f32,
    mut cache: Option<&mut RouteCache>,
) -> Option<Vec<[f32; 2]>> {
    let query = Query::new(walls, radius, height)?;
    let start = point(start);
    let end = point(end);
    if !query.free(start) || !query.free(end) {
        return None;
    }
    if start == end {
        return Some(Vec::new());
    }
    if query.clear(start, end) {
        return Some(vec![output(end)]);
    }
    let index = SpatialIndex::build(query.obstacles.clone(), query.radius)?;
    let mut nodes = vec![start, end];
    let offset = query.radius + 2.0 * SKIN;
    for obstacle in &query.obstacles {
        let half = obstacle.half + DVec2::splat(offset);
        for x in [-half.x, half.x] {
            for y in [-half.y, half.y] {
                add_node(
                    &query,
                    &mut nodes,
                    obstacle.center + obstacle.world_vector(DVec2::new(x, y)),
                );
            }
        }
    }
    if let Some(route) = route(
        &index,
        query.radius,
        &nodes,
        cache.as_deref_mut().map(|c| &mut c.square),
    ) {
        return Some(route);
    }
    if separated(&query, start, end) {
        return None;
    }
    // Near overlapping or angled corners, the square offset can miss a valid
    // circular clearance. Add a circumscribed polyline around each rounded corner.
    let offset = offset / libm::cos(std::f64::consts::PI / 16.0);
    for obstacle in &query.obstacles {
        for x in [-1.0, 1.0] {
            for y in [-1.0, 1.0] {
                let corner = obstacle.half * DVec2::new(x, y);
                for i in 0..=4 {
                    let angle = f64::from(i) * std::f64::consts::PI / 8.0;
                    let local =
                        corner + DVec2::new(x * libm::cos(angle), y * libm::sin(angle)) * offset;
                    add_node(
                        &query,
                        &mut nodes,
                        obstacle.center + obstacle.world_vector(local),
                    );
                }
            }
        }
    }
    route(&index, query.radius, &nodes, cache.map(|c| &mut c.rounded))
}

fn add_node(query: &Query, nodes: &mut Vec<DVec2>, position: DVec2) {
    let position = point(output(position));
    if query.free(position) && !nodes.contains(&position) {
        nodes.push(position);
    }
}

// One routing call tests many segments against the same current barriers.
struct SpatialIndex {
    min: DVec2,
    max: DVec2,
    content: IndexContent,
}

enum IndexContent {
    Leaf(Vec<Obstacle>),
    Branch(Box<SpatialIndex>, Box<SpatialIndex>),
}

impl SpatialIndex {
    fn build(mut obstacles: Vec<Obstacle>, radius: f64) -> Option<Self> {
        if obstacles.is_empty() {
            return None;
        }
        let min = obstacles.iter().fold(DVec2::splat(f64::INFINITY), |m, o| {
            m.min(o.center - o.bounds)
        }) - DVec2::splat(radius);
        let max = obstacles
            .iter()
            .fold(DVec2::splat(f64::NEG_INFINITY), |m, o| {
                m.max(o.center + o.bounds)
            })
            + DVec2::splat(radius);
        let content = if obstacles.len() <= 6 {
            IndexContent::Leaf(obstacles)
        } else {
            let axis = usize::from(max.y - min.y > max.x - min.x);
            let mid = obstacles.len() / 2;
            obstacles.select_nth_unstable_by(mid, |a, b| a.center[axis].total_cmp(&b.center[axis]));
            let right = obstacles.split_off(mid);
            IndexContent::Branch(
                Box::new(Self::build(obstacles, radius)?),
                Box::new(Self::build(right, radius)?),
            )
        };
        Some(Self { min, max, content })
    }

    fn visible(&self, a: DVec2, b: DVec2, radius: f64) -> bool {
        !self.blocks(
            &Segment {
                start: a,
                delta: b - a,
                min: a.min(b),
                max: a.max(b),
            },
            radius,
        )
    }

    fn blocks(&self, segment: &Segment, radius: f64) -> bool {
        if !segment.intersects(self.min, self.max) {
            return false;
        }
        match &self.content {
            IndexContent::Leaf(obstacles) => obstacles
                .iter()
                .any(|o| o.hit(segment.start, segment.delta, radius, 1.0).is_some()),
            IndexContent::Branch(left, right) => {
                left.blocks(segment, radius) || right.blocks(segment, radius)
            }
        }
    }
}

struct Segment {
    start: DVec2,
    delta: DVec2,
    min: DVec2,
    max: DVec2,
}

impl Segment {
    fn intersects(&self, min: DVec2, max: DVec2) -> bool {
        if (self.min - max).max_element() > 0.0 || (min - self.max).max_element() > 0.0 {
            return false;
        }
        let mut enter: f64 = 0.0;
        let mut exit: f64 = 1.0;
        for axis in 0..2 {
            if self.delta[axis] != 0.0 {
                let a = (min[axis] - self.start[axis]) / self.delta[axis];
                let b = (max[axis] - self.start[axis]) / self.delta[axis];
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
            }
        }
        enter <= exit
    }
}

struct Search {
    origin: usize,
    distance: Vec<f64>,
    parent: Vec<usize>,
    visited: Vec<bool>,
    heuristic: Vec<f64>,
}

impl Search {
    fn new(nodes: &[DVec2], origin: usize, goal: usize) -> Self {
        let mut distance = vec![f64::INFINITY; nodes.len()];
        distance[origin] = 0.0;
        Self {
            origin,
            distance,
            parent: vec![origin; nodes.len()],
            visited: vec![false; nodes.len()],
            heuristic: nodes.iter().map(|p| p.distance(nodes[goal])).collect(),
        }
    }

    fn expand(
        &mut self,
        other: &Self,
        nodes: &[DVec2],
        visible: &mut impl FnMut(usize, usize) -> bool,
    ) -> Option<Option<usize>> {
        let current = (0..nodes.len())
            .filter(|&i| !self.visited[i] && self.distance[i].is_finite())
            .min_by(|&a, &b| {
                (self.distance[a] + self.heuristic[a])
                    .total_cmp(&(self.distance[b] + self.heuristic[b]))
            })?;
        self.visited[current] = true;
        if other.distance[current].is_finite() {
            return Some(Some(current));
        }
        if visible(current, other.origin) {
            self.distance[other.origin] = self.distance[current] + self.heuristic[current];
            self.parent[other.origin] = current;
            return Some(Some(other.origin));
        }
        let mut meeting = None;
        let mut best = f64::INFINITY;
        for next in 2..nodes.len() {
            if !self.visited[next] {
                let candidate = self.distance[current] + nodes[current].distance(nodes[next]);
                if candidate < self.distance[next] && visible(current, next) {
                    self.distance[next] = candidate;
                    self.parent[next] = current;
                    let combined = candidate + other.distance[next];
                    if combined < best {
                        meeting = Some(next);
                        best = combined;
                    }
                }
            }
        }
        Some(meeting)
    }

    fn trace(&self, mut meeting: usize) -> Vec<usize> {
        let mut chain = vec![meeting];
        while meeting != self.origin {
            meeting = self.parent[meeting];
            chain.push(meeting);
        }
        chain
    }
}

fn route(
    index: &SpatialIndex,
    radius: f64,
    nodes: &[DVec2],
    cache: Option<&mut VisibilityCache>,
) -> Option<Vec<[f32; 2]>> {
    let mut cache = cache.filter(|_| nodes.len() - 1 <= MAX_CACHED_NODES);
    if let Some(cache) = cache.as_deref_mut() {
        cache.prepare(&nodes[1..]);
    }
    let mut visible = |a: usize, b: usize| {
        // The start often moves on every call. Save only checks between the
        // goal and clearance points, or between two clearance points.
        if let Some(cache) = cache.as_deref_mut().filter(|_| a != 0 && b != 0) {
            return cache.visible(index, nodes, a, b, radius);
        }
        index.visible(nodes[a], nodes[b], radius)
    };
    // Search in both directions. On a disconnected graph, the smaller reachable
    // component exhausts first (for example, the interior of a closed room).
    let mut from_start = Search::new(nodes, 0, 1);
    let mut from_goal = Search::new(nodes, 1, 0);
    let meeting = loop {
        if let Some(meeting) = from_start.expand(&from_goal, nodes, &mut visible)? {
            break meeting;
        }
        if let Some(meeting) = from_goal.expand(&from_start, nodes, &mut visible)? {
            break meeting;
        }
    };
    let mut chain = from_start.trace(meeting);
    chain.reverse();
    chain.extend(from_goal.trace(meeting).into_iter().skip(1));
    // Remove unnecessary turns after the searches meet. Every retained edge
    // is still tested against the exact swept disc geometry.
    let mut result = Vec::new();
    let mut current = 0;
    while current + 1 < chain.len() {
        let next = ((current + 1)..chain.len())
            .rev()
            .find(|&i| visible(chain[current], chain[i]))?;
        result.push(output(nodes[chain[next]]));
        current = next;
    }
    Some(result)
}

// A closed walk entirely inside overlapping obstacles separates two free
// points if it has different winding parity around them. Detect this before
// the expensive rounded-corner fallback. Use rectangles inscribed in the
// disc-expanded obstacles so every connecting edge is inside blocked space.
fn separated(query: &Query, start: DVec2, goal: DVec2) -> bool {
    let inset = DVec2::splat(query.radius * 0.7);
    let inner: Vec<_> = query
        .obstacles
        .iter()
        .map(|o| Obstacle {
            half: o.half + inset,
            bounds: o.bounds + (o.axis.abs() + o.axis.perp().abs()) * inset,
            ..*o
        })
        .collect();
    let mut edges = vec![Vec::new(); inner.len()];
    for (i, a) in inner.iter().enumerate() {
        for (j, b) in inner.iter().enumerate().take(i) {
            let Some(shared) = shared_point(*a, *b) else {
                continue;
            };
            if !query.obstacles[i].contains(shared, query.radius)
                || !query.obstacles[j].contains(shared, query.radius)
            {
                continue;
            }
            let parity = ray_crossing(a.center, shared, start)
                ^ ray_crossing(shared, b.center, start)
                ^ ray_crossing(a.center, shared, goal)
                ^ ray_crossing(shared, b.center, goal);
            edges[i].push((j, parity));
            edges[j].push((i, parity));
        }
    }
    let mut parity = vec![None; inner.len()];
    for root in 0..inner.len() {
        if parity[root].is_some() {
            continue;
        }
        parity[root] = Some(false);
        let mut stack = vec![(root, false)];
        while let Some((node, value)) = stack.pop() {
            for &(next, crossing) in &edges[node] {
                let expected = value ^ crossing;
                match parity[next] {
                    Some(previous) if previous != expected => return true,
                    Some(_) => {}
                    None => {
                        parity[next] = Some(expected);
                        stack.push((next, expected));
                    }
                }
            }
        }
    }
    false
}

fn ray_crossing(a: DVec2, b: DVec2, p: DVec2) -> bool {
    (a.y > p.y) != (b.y > p.y) && p.x < a.x + (b.x - a.x) * (p.y - a.y) / (b.y - a.y)
}

fn shared_point(a: Obstacle, b: Obstacle) -> Option<DVec2> {
    if ((a.center - b.center).abs() - a.bounds - b.bounds).max_element() > 0.0 {
        return None;
    }
    if a.contains(b.center, 0.0) {
        return Some(b.center);
    }
    if b.contains(a.center, 0.0) {
        return Some(a.center);
    }
    let corners = [
        DVec2::new(-a.half.x, -a.half.y),
        DVec2::new(a.half.x, -a.half.y),
        DVec2::new(a.half.x, a.half.y),
        DVec2::new(-a.half.x, a.half.y),
    ]
    .map(|p| a.center + a.world_vector(p));
    for i in 0..4 {
        let from = corners[i];
        let delta = corners[(i + 1) % 4] - from;
        let origin = b.local_vector(from - b.center);
        let direction = b.local_vector(delta);
        let mut enter: f64 = 0.0;
        let mut exit: f64 = 1.0;
        for axis in 0..2 {
            if direction[axis] == 0.0 {
                if origin[axis].abs() > b.half[axis] {
                    enter = f64::INFINITY;
                    break;
                }
            } else {
                let t1 = (-b.half[axis] - origin[axis]) / direction[axis];
                let t2 = (b.half[axis] - origin[axis]) / direction[axis];
                enter = enter.max(t1.min(t2));
                exit = exit.min(t1.max(t2));
            }
        }
        if enter <= exit {
            return Some(from + delta * ((enter + exit) * 0.5));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn route_cache_retains_checks_for_matching_points_and_bounds_storage() {
        let mut cache = RouteCache::default();
        let mut walls = vec![Barrier {
            center: [0., 0.],
            half: [1., 1.],
            angle: 0.,
            height: 3.,
        }];
        let start = [-3., 0.];
        let end = [3., 0.];
        assert!(cache.path(&walls, start, end, 0.2, 0.).is_some());
        let checks = cache.square.checks.clone();
        assert!(checks.iter().any(|&entry| entry != 0));
        assert!(cache.path(&walls, [-3., 0.1], end, 0.2, 0.).is_some());
        for (before, after) in checks.iter().zip(&cache.square.checks) {
            if *before != 0 {
                assert_eq!(before, after);
            }
        }

        cache.square.prepare(&vec![DVec2::ZERO; MAX_CACHED_NODES]);
        assert_eq!(cache.square.checks.len(), MAX_CACHED_NODES.pow(2));
        assert!(cache.square.checks.capacity() <= MAX_CACHED_NODES.pow(2));
        assert!(cache.square.points.capacity() <= MAX_CACHED_NODES);
        cache.square.prepare(&[DVec2::X, DVec2::Y]);
        assert_eq!(cache.square.checks, vec![0; 4]);

        // Larger scenes do not grow the persistent geometry or visibility tables.
        walls.resize(MAX_CACHED_BARRIERS + 1, walls[0]);
        assert!(cache.path(&walls, start, end, 0.2, 0.).is_some());
        assert!(cache.geometry.is_empty());
        assert!(cache.square.checks.is_empty());
        assert!(cache.rounded.checks.is_empty());
    }
}
