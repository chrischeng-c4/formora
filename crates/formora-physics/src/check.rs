//! The check of untrusted input, and the conversion to the types of the physics library.
use crate::{Body, BodyKind, Code, Collider, Error, Result, Settings, Shape};
use crate::{MAX_COLLIDERS, MAX_HULL_POINTS, MAX_ID, MAX_SUBSTEPS, MAX_TRIANGLES};
use crate::{MAX_VALUE, MIN_POSITIVE};
use rapier3d_f64::na::{Quaternion, Translation3, UnitQuaternion};
use rapier3d_f64::prelude::{Isometry, Point, Real, SharedShape, Vector};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(crate) fn error(code: Code, path: impl Into<String>, message: impl Into<String>) -> Error {
    Error {
        code,
        path: path.into(),
        message: message.into(),
    }
}

pub(crate) fn invalid(path: impl Into<String>, message: impl Into<String>) -> Error {
    error(Code::InvalidValue, path, message)
}

fn require(ok: bool, path: &str, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(invalid(path, format!("{path} {message}")))
    }
}

fn number(value: f64) -> bool {
    value.abs() <= MAX_VALUE
}

pub(crate) fn finite(value: f64, path: &str) -> Result<()> {
    require(number(value), path, "must be finite and at most 1e9")
}

pub(crate) fn vector(value: [f64; 3], path: &str) -> Result<Vector<Real>> {
    require(
        value.into_iter().all(number),
        path,
        "must be finite and at most 1e9",
    )?;
    Ok(value.into())
}

pub(crate) fn point(value: [f64; 3], path: &str) -> Result<Point<Real>> {
    vector(value, path).map(Point::from)
}

pub(crate) fn positive(value: f64, path: &str) -> Result<()> {
    require(
        (MIN_POSITIVE..=MAX_VALUE).contains(&value),
        path,
        "must be between 1e-6 and 1e9",
    )
}

pub(crate) fn not_negative(value: f64, path: &str) -> Result<()> {
    require(
        (0.0..=MAX_VALUE).contains(&value),
        path,
        "must be between 0 and 1e9",
    )
}

/// A direction of any length but zero, as a unit vector.
pub(crate) fn direction(value: [f64; 3], path: &str) -> Result<Vector<Real>> {
    let value = vector(value, path)?;
    let length = value.norm();
    require(length >= MIN_POSITIVE, path, "must not be zero")?;
    Ok(value / length)
}

pub(crate) fn rotation(value: [f64; 4], path: &str) -> Result<UnitQuaternion<Real>> {
    let [x, y, z, w] = value;
    let quaternion = Quaternion::new(w, x, y, z);
    require(
        (quaternion.norm() - 1.0).abs() <= 1e-6,
        path,
        "must be a unit quaternion [x, y, z, w]",
    )?;
    Ok(UnitQuaternion::from_quaternion(quaternion))
}

pub(crate) fn pose(
    position: [f64; 3],
    turn: [f64; 4],
    position_path: &str,
    rotation_path: &str,
) -> Result<Isometry<Real>> {
    let position = vector(position, position_path)?;
    let turn = rotation(turn, rotation_path)?;
    Ok(Isometry::from_parts(Translation3::from(position), turn))
}

pub(crate) fn id(value: &str, path: &str) -> Result<()> {
    require(
        !value.is_empty() && value.len() <= MAX_ID,
        path,
        "must have 1 to 128 bytes",
    )
}

pub(crate) fn settings(settings: &Settings) -> Result<()> {
    vector(settings.gravity, "/settings/gravity")?;
    require(
        (0.001..=1.0).contains(&settings.step_seconds),
        "/settings/step_seconds",
        "must be between 0.001 and 1",
    )?;
    require(
        (1..=MAX_SUBSTEPS).contains(&settings.substeps),
        "/settings/substeps",
        "must be between 1 and 32",
    )
}

/// A shape of the library. `local` turns its axes to ours: the library builds cylinders along Y.
pub(crate) struct Built {
    pub(crate) shape: SharedShape,
    pub(crate) local: Isometry<Real>,
}

/// Whether the three points span an area that is not only rounding.
fn has_area([a, b, c]: [Point<Real>; 3]) -> bool {
    let longest = [b - a, c - a, c - b]
        .map(|edge| edge.norm_squared())
        .into_iter()
        .fold(0.0, f64::max);
    (b - a).cross(&(c - a)).norm() > 1e-12 * longest
}

/// Whether four of the points are not in one plane, and the hull is as large as the smallest
/// size of the other shapes in each direction.
fn spans_a_volume(points: &[Point<Real>]) -> bool {
    let first = points[0];
    let farthest = |measure: &dyn Fn(&Point<Real>) -> f64| {
        points
            .iter()
            .map(|p| (measure(p), *p))
            .fold((0.0, first), |a, b| if b.0 > a.0 { b } else { a })
    };
    let (length, second) = farthest(&|p| (p - first).norm());
    let edge = second - first;
    let (area, third) = farthest(&|p| edge.cross(&(p - first)).norm());
    let normal = edge.cross(&(third - first));
    let (volume, _) = farthest(&|p| normal.dot(&(p - first)).abs());
    // The distance from the line and from the plane. The last also against the size of the
    // hull, for the rounding of points in one plane.
    length >= MIN_POSITIVE
        && area >= length * MIN_POSITIVE
        && volume > 0.0
        && volume >= area * MIN_POSITIVE.max(1e-6 * length)
}

pub(crate) fn shape(shape: &Shape, path: &str) -> Result<Built> {
    let at = |field: &str| format!("{path}/{field}");
    let mut local = Isometry::identity();
    // The library may panic on input that no check here foresees.
    let guard = |build: &mut dyn FnMut() -> Option<SharedShape>, field: &str| {
        catch_unwind(AssertUnwindSafe(build))
            .ok()
            .flatten()
            .ok_or_else(|| invalid(at(field), "no shape can be built from this"))
    };
    let built = match shape {
        Shape::Sphere { radius } => {
            positive(*radius, &at("radius"))?;
            SharedShape::ball(*radius)
        }
        Shape::Box { half_extents } => {
            for value in *half_extents {
                positive(value, &at("half_extents"))?;
            }
            let [x, y, z] = *half_extents;
            SharedShape::cuboid(x, y, z)
        }
        Shape::Capsule {
            radius,
            half_height,
        } => {
            positive(*radius, &at("radius"))?;
            positive(*half_height, &at("half_height"))?;
            SharedShape::capsule_z(*half_height, *radius)
        }
        Shape::Cylinder {
            radius,
            half_height,
        } => {
            positive(*radius, &at("radius"))?;
            positive(*half_height, &at("half_height"))?;
            // A quarter turn about +X takes +Y to +Z.
            let half = std::f64::consts::FRAC_1_SQRT_2;
            local.rotation = UnitQuaternion::new_unchecked(Quaternion::new(half, half, 0.0, 0.0));
            SharedShape::cylinder(*half_height, *radius)
        }
        Shape::ConvexHull { points } => {
            if points.len() > MAX_HULL_POINTS {
                return Err(limit(at("points"), "points", MAX_HULL_POINTS));
            }
            let points = points
                .iter()
                .enumerate()
                .map(|(i, p)| point(*p, &format!("{path}/points/{i}")))
                .collect::<Result<Vec<_>>>()?;
            require(
                points.len() >= 4 && spans_a_volume(&points),
                &at("points"),
                "must hold at least 4 points that are not in one plane, at least 1e-6 apart in each direction",
            )?;
            guard(&mut || SharedShape::convex_hull(&points), "points")?
        }
        Shape::Trimesh {
            vertices,
            triangles,
        } => {
            if vertices.len() > MAX_TRIANGLES {
                return Err(limit(at("vertices"), "vertices", MAX_TRIANGLES));
            }
            if triangles.len() > MAX_TRIANGLES {
                return Err(limit(at("triangles"), "triangles", MAX_TRIANGLES));
            }
            let vertices = vertices
                .iter()
                .enumerate()
                .map(|(i, p)| point(*p, &format!("{path}/vertices/{i}")))
                .collect::<Result<Vec<_>>>()?;
            for (i, triangle) in triangles.iter().enumerate() {
                require(
                    triangle.iter().all(|&v| (v as usize) < vertices.len()),
                    &format!("{path}/triangles/{i}"),
                    "names a vertex that does not exist",
                )?;
            }
            // A triangle without area covers nothing, but the library takes a point beside it
            // for one on it. T-junctions and fan cuts make such triangles.
            let covering: Vec<_> = triangles
                .iter()
                .copied()
                .filter(|t| has_area(t.map(|v| vertices[v as usize])))
                .collect();
            require(
                !covering.is_empty(),
                &at("triangles"),
                "must hold a triangle with an area",
            )?;
            guard(
                &mut || SharedShape::trimesh(vertices.clone(), covering.clone()).ok(),
                "triangles",
            )?
        }
    };
    Ok(Built {
        shape: built,
        local,
    })
}

fn limit(path: impl Into<String>, what: &str, most: usize) -> Error {
    error(
        Code::LimitExceeded,
        path,
        format!("at most {most} {what} are permitted"),
    )
}

fn collider(collider: &Collider, kind: BodyKind, path: &str) -> Result<Built> {
    let at = |field: &str| format!("{path}/{field}");
    let placed = pose(
        collider.position,
        collider.rotation,
        &at("position"),
        &at("rotation"),
    )?;
    not_negative(collider.friction, &at("friction"))?;
    require(
        (0.0..=1.0).contains(&collider.restitution),
        &at("restitution"),
        "must be between 0 and 1",
    )?;
    positive(collider.density, &at("density"))?;
    if kind == BodyKind::Dynamic && matches!(collider.shape, Shape::Trimesh { .. }) {
        return Err(error(
            Code::DynamicTrimesh,
            at("shape"),
            "a dynamic body cannot have a trimesh; use a convex hull or boxes",
        ));
    }
    let mut built = shape(&collider.shape, &at("shape"))?;
    built.local = placed * built.local;
    Ok(built)
}

/// Checks a body and builds the shapes of its colliders. Paths are relative to the body.
pub(crate) fn body(body: &Body) -> Result<Vec<Built>> {
    id(&body.id, "/id")?;
    pose(body.position, body.rotation, "/position", "/rotation")?;
    for (velocity, path) in [
        (body.linear_velocity, "/linear_velocity"),
        (body.angular_velocity, "/angular_velocity"),
    ] {
        vector(velocity, path)?;
        require(
            body.kind == BodyKind::Dynamic || velocity == [0.0; 3],
            path,
            "must be zero, because only a dynamic body has a velocity of its own",
        )?;
    }
    if let Some(mass) = body.mass {
        positive(mass, "/mass")?;
    }
    require(
        body.kind != BodyKind::Dynamic
            || body.mass.is_some()
            || body.colliders.iter().any(|c| !c.sensor),
        "/mass",
        "is needed for a dynamic body without a solid collider",
    )?;
    if body.colliders.len() > MAX_COLLIDERS {
        return Err(limit("/colliders", "colliders", MAX_COLLIDERS));
    }
    body.colliders
        .iter()
        .enumerate()
        .map(|(i, c)| collider(c, body.kind, &format!("/colliders/{i}")))
        .collect()
}
