//! Force fields.
use crate::check::{self, positive};
use crate::{Field, FieldKind, Result};
use rapier3d_f64::prelude::{Point, Real, Vector};

pub(crate) fn check(field: &Field) -> Result<()> {
    check::id(&field.id, "/id")?;
    let radius = |radius: &Option<f64>| radius.map_or(Ok(()), |r| positive(r, "/radius"));
    match &field.kind {
        FieldKind::Uniform { force } => check::vector(*force, "/force").map(drop),
        FieldKind::Point {
            position,
            strength,
            radius: reach,
        } => {
            check::vector(*position, "/position")?;
            check::finite(*strength, "/strength")?;
            radius(reach)
        }
        FieldKind::Vortex {
            position,
            axis,
            strength,
            radius: reach,
        } => {
            check::vector(*position, "/position")?;
            check::direction(*axis, "/axis")?;
            check::finite(*strength, "/strength")?;
            radius(reach)
        }
        FieldKind::Turbulence {
            strength,
            size,
            period,
        } => {
            check::finite(*strength, "/strength")?;
            positive(*size, "/size")?;
            positive(*period, "/period")
        }
        FieldKind::Drag { coefficient } => check::not_negative(*coefficient, "/coefficient"),
    }
}

/// What a field needs to know about a body and the step.
pub(crate) struct Probe {
    pub(crate) position: Point<Real>,
    pub(crate) velocity: Vector<Real>,
    pub(crate) gravity: Vector<Real>,
    pub(crate) mass: Real,
    pub(crate) time: Real,
    pub(crate) step: Real,
    pub(crate) seed: u64,
}

fn within(distance: Real, radius: Option<f64>) -> bool {
    radius.is_none_or(|r| distance <= r)
}

/// The force of all fields on a body during the next substep.
///
/// Drag is implicit: it is that of the velocity at the end of the substep, which follows from
/// gravity, the other fields and the sum of all coefficients. So a body never turns back, and
/// ends at the speed where the forces balance.
pub(crate) fn total<'a>(
    fields: impl Iterator<Item = &'a FieldKind>,
    probe: &Probe,
) -> Vector<Real> {
    let (mut sum, mut drag) = (Vector::zeros(), 0.0);
    for kind in fields {
        match *kind {
            FieldKind::Drag { coefficient } => drag += coefficient,
            _ => sum += force(kind, probe),
        }
    }
    if drag > 0.0 && probe.mass > 0.0 {
        let free = probe.velocity + (probe.gravity + sum / probe.mass) * probe.step;
        sum -= free * (drag / (1.0 + drag * probe.step / probe.mass));
    }
    sum
}

/// The force of a field other than drag, which depends on the others.
fn force(kind: &FieldKind, probe: &Probe) -> Vector<Real> {
    let zero = Vector::zeros();
    match *kind {
        FieldKind::Uniform { force } => force.into(),
        FieldKind::Point {
            position,
            strength,
            radius,
        } => {
            let away = probe.position - Point::from(position);
            let distance = away.norm();
            if distance > 0.0 && within(distance, radius) {
                away * (strength / distance)
            } else {
                zero
            }
        }
        FieldKind::Vortex {
            position,
            axis,
            strength,
            radius,
        } => {
            let axis = Vector::from(axis).normalize();
            let offset = probe.position - Point::from(position);
            let around = axis.cross(&offset);
            // The length of the cross product is the distance from the axis.
            let distance = around.norm();
            if distance > 0.0 && within(distance, radius) {
                around * (strength / distance)
            } else {
                zero
            }
        }
        FieldKind::Turbulence {
            strength,
            size,
            period,
        } => {
            let at = [
                probe.position.x / size,
                probe.position.y / size,
                probe.position.z / size,
                probe.time / period,
            ];
            Vector::from(noise(probe.seed, at)) * strength
        }
        FieldKind::Drag { .. } => zero,
    }
}

/// The finalizer of SplitMix64: it spreads every bit of the input over the output.
fn mix(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Value noise on a lattice in space and time, three components within -1 to 1.
fn noise(seed: u64, at: [f64; 4]) -> [f64; 3] {
    let cell = at.map(f64::floor);
    let weight = [0, 1, 2, 3].map(|i| {
        let t = at[i] - cell[i];
        t * t * (3.0 - 2.0 * t)
    });
    let mut result = [0.0; 3];
    for corner in 0..16u32 {
        let mut hash = mix(seed);
        let mut share = 1.0;
        for axis in 0..4 {
            let up = (corner >> axis) & 1;
            // `as` saturates, so a far position cannot overflow.
            hash = mix(hash ^ (cell[axis] as i64).wrapping_add(i64::from(up)) as u64);
            share *= if up == 1 {
                weight[axis]
            } else {
                1.0 - weight[axis]
            };
        }
        for (component, value) in result.iter_mut().enumerate() {
            let random = mix(hash.wrapping_add(component as u64 + 1));
            *value += share * ((random >> 11) as f64 / (1u64 << 52) as f64 - 1.0);
        }
    }
    result.map(|v| v.clamp(-1.0, 1.0))
}
