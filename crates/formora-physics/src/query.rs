//! Raycasts, shapecasts, overlaps and closest points.
use crate::broad::handle;
use crate::check::{self, invalid};
use crate::tree::Key;
use crate::{Result, Shape, World};
use rapier3d_f64::parry::query::{self, Ray, RayCast, ShapeCastOptions};
use rapier3d_f64::prelude::{Aabb, BoundingVolume, Collider, Isometry, Point, Real, Vector};
use std::collections::{BTreeMap, BTreeSet};

/// What a query sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    /// A collider counts when `layers & mask != 0`.
    pub mask: u32,
    /// Body IDs.
    pub exclude: Vec<String>,
    pub sensors: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Self {
            mask: u32::MAX,
            exclude: Vec::new(),
            sensors: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub id: String,
    pub distance: f64,
    pub point: [f64; 3],
    pub normal: [f64; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct PointHit {
    pub id: String,
    pub point: [f64; 3],
    pub distance: f64,
}

/// Whether `(distance, id)` comes before the best so far.
fn nearer(distance: f64, id: &str, best: Option<(f64, &str)>) -> bool {
    best.is_none_or(|(other, name)| distance < other || (distance == other && id < name))
}

struct Seen<'a> {
    world: &'a World,
    mask: u32,
    exclude: BTreeSet<&'a str>,
    sensors: bool,
}

impl<'a> Seen<'a> {
    fn new(world: &'a World, filter: &'a Filter) -> Self {
        Self {
            world,
            mask: filter.mask,
            exclude: filter.exclude.iter().map(String::as_str).collect(),
            sensors: filter.sensors,
        }
    }

    /// The body ID and the collider of a leaf of the tree, if the filter accepts it.
    fn collider(&self, key: Key) -> Option<(&'a str, &'a Collider)> {
        let state = &self.world.state;
        let id = state.owners.get(&key)?.as_str();
        let collider = state.colliders.get(handle(key))?;
        let accepted = collider.collision_groups().memberships.bits() & self.mask != 0
            && (self.sensors || !collider.is_sensor())
            && !self.exclude.contains(id);
        accepted.then_some((id, collider))
    }
}

/// A ray with a unit direction and a distance that is permitted.
fn ray(origin: [f64; 3], direction: [f64; 3], max_distance: f64) -> Result<Ray> {
    let origin = check::point(origin, "/origin")?;
    let direction = check::direction(direction, "/direction")?;
    check::positive(max_distance, "/max_distance")?;
    Ok(Ray::new(origin, direction))
}

fn ray_hit(ray: &Ray, max_distance: f64, id: &str, collider: &Collider) -> Option<Hit> {
    let hit =
        collider
            .shape()
            .cast_ray_and_get_normal(collider.position(), ray, max_distance, true)?;
    let distance = hit.time_of_impact;
    let normal = if distance == 0.0 {
        -ray.dir
    } else {
        hit.normal
    };
    Some(Hit {
        id: id.to_owned(),
        distance,
        point: ray.point_at(distance).coords.into(),
        normal: normal.into(),
    })
}

impl World {
    pub fn raycast(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Option<Hit>> {
        let ray = ray(origin, direction, max_distance)?;
        let seen = Seen::new(self, filter);
        let mut best: Option<Hit> = None;
        self.state.broad.tree.walk(|aabb, key| {
            let reach = best.as_ref().map_or(max_distance, |hit| hit.distance);
            let met = aabb.cast_local_ray(&ray, reach, true).is_some();
            let found = key.filter(|_| met).and_then(|k| seen.collider(k));
            let hit = found.and_then(|(id, collider)| ray_hit(&ray, reach, id, collider));
            let known = best.as_ref().map(|b| (b.distance, b.id.as_str()));
            if let Some(hit) = hit.filter(|h| nearer(h.distance, &h.id, known)) {
                best = Some(hit);
            }
            met
        });
        Ok(best)
    }

    pub fn raycast_all(
        &self,
        origin: [f64; 3],
        direction: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Vec<Hit>> {
        let ray = ray(origin, direction, max_distance)?;
        let seen = Seen::new(self, filter);
        let mut bodies: BTreeMap<&str, Hit> = BTreeMap::new();
        self.state.broad.tree.walk(|aabb, key| {
            let met = aabb.cast_local_ray(&ray, max_distance, true).is_some();
            if let Some((id, collider)) = key.filter(|_| met).and_then(|k| seen.collider(k)) {
                if let Some(hit) = ray_hit(&ray, max_distance, id, collider) {
                    let known = bodies.get(id);
                    if known.is_none_or(|known| hit.distance < known.distance) {
                        bodies.insert(id, hit);
                    }
                }
            }
            met
        });
        let mut hits: Vec<Hit> = bodies.into_values().collect();
        // Stable, and the list is in the order of the IDs.
        hits.sort_by(|a, b| a.distance.total_cmp(&b.distance));
        Ok(hits)
    }

    pub fn shapecast(
        &self,
        shape: &Shape,
        rotation: [f64; 4],
        from: [f64; 3],
        to: [f64; 3],
        filter: &Filter,
    ) -> Result<Option<Hit>> {
        let moving = query_shape(shape)?;
        let turn = check::rotation(rotation, "/rotation")?;
        let from = check::vector(from, "/from")?;
        let to = check::vector(to, "/to")?;
        let way = to - from;
        let length = way.norm();
        let direction = if length > 0.0 {
            way / length
        } else {
            -Vector::z()
        };
        let start = Isometry::from_parts(from.into(), turn) * moving.local;
        let mut end = start;
        end.translation.vector += way;
        let swept = moving
            .shape
            .compute_aabb(&start)
            .merged(&moving.shape.compute_aabb(&end));
        let seen = Seen::new(self, filter);
        let mut best: Option<Hit> = None;
        for key in self.state.broad.tree.overlapping(&swept) {
            let Some((id, collider)) = seen.collider(key) else {
                continue;
            };
            let options = ShapeCastOptions {
                max_time_of_impact: length,
                ..Default::default()
            };
            // No shape of a query and collider of a world is unsupported.
            let Ok(Some(hit)) = query::cast_shapes(
                collider.position(),
                &Vector::zeros(),
                collider.shape(),
                &start,
                &direction,
                moving.shape.as_ref(),
                options,
            ) else {
                continue;
            };
            let distance = hit.time_of_impact;
            let known = best.as_ref().map(|b| (b.distance, b.id.as_str()));
            if !nearer(distance, id, known) {
                continue;
            }
            let normal = if distance == 0.0 {
                -direction
            } else {
                collider.position().rotation * hit.normal1.into_inner()
            };
            best = Some(Hit {
                id: id.to_owned(),
                distance,
                point: (collider.position() * hit.witness1).coords.into(),
                normal: normal.into(),
            });
        }
        Ok(best)
    }

    pub fn overlap(
        &self,
        shape: &Shape,
        position: [f64; 3],
        rotation: [f64; 4],
        filter: &Filter,
    ) -> Result<Vec<String>> {
        let probe = query_shape(shape)?;
        let pose = check::pose(position, rotation, "/position", "/rotation")? * probe.local;
        let seen = Seen::new(self, filter);
        let mut ids = BTreeSet::new();
        let aabb = probe.shape.compute_aabb(&pose);
        for key in self.state.broad.tree.overlapping(&aabb) {
            let Some((id, collider)) = seen.collider(key) else {
                continue;
            };
            let meets = query::intersection_test(
                collider.position(),
                collider.shape(),
                &pose,
                probe.shape.as_ref(),
            );
            if meets == Ok(true) {
                ids.insert(id);
            }
        }
        Ok(ids.into_iter().map(str::to_owned).collect())
    }

    pub fn closest_point(
        &self,
        point: [f64; 3],
        max_distance: f64,
        filter: &Filter,
    ) -> Result<Option<PointHit>> {
        let point = check::point(point, "/point")?;
        check::positive(max_distance, "/max_distance")?;
        let seen = Seen::new(self, filter);
        let mut best: Option<PointHit> = None;
        self.state.broad.tree.walk(|aabb: &Aabb, key| {
            let reach = best.as_ref().map_or(max_distance, |hit| hit.distance);
            let met = distance_to(aabb, &point) <= reach;
            if let Some((id, collider)) = key.filter(|_| met).and_then(|k| seen.collider(k)) {
                let found = collider
                    .shape()
                    .project_point(collider.position(), &point, true);
                let nearest = if found.is_inside { point } else { found.point };
                let distance = (nearest - point).norm();
                let known = best.as_ref().map(|b| (b.distance, b.id.as_str()));
                if distance <= max_distance && nearer(distance, id, known) {
                    best = Some(PointHit {
                        id: id.to_owned(),
                        point: nearest.coords.into(),
                        distance,
                    });
                }
            }
            met
        });
        Ok(best)
    }
}

fn distance_to(aabb: &Aabb, point: &Point<Real>) -> Real {
    let nearest = Point::from(point.coords.sup(&aabb.mins.coords).inf(&aabb.maxs.coords));
    (nearest - point).norm()
}

/// The shape of a query, which cannot be a trimesh.
fn query_shape(shape: &Shape) -> Result<check::Built> {
    if matches!(shape, Shape::Trimesh { .. }) {
        return Err(invalid(
            "/shape",
            "the shape of a query cannot be a trimesh",
        ));
    }
    check::shape(shape, "/shape")
}
