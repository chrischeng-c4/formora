//! Joints: their check and their form in the library.
use crate::check::{self, invalid};
use crate::{Joint, JointKind, Result};
use rapier3d_f64::na::{Quaternion, Translation3, UnitQuaternion};
use rapier3d_f64::prelude::{
    GenericJoint, GenericJointBuilder, Isometry, JointAxesMask, JointAxis, Point, Real,
    SpringJoint, Vector,
};
use std::f64::consts::PI;

/// The turn that takes +X to `axis`, from a square root only.
fn along(axis: Vector<Real>) -> UnitQuaternion<Real> {
    let cross = Vector::x().cross(&axis);
    let w = 1.0 + axis.x;
    if w < 1e-12 {
        // Half a turn about +Z.
        return UnitQuaternion::new_unchecked(Quaternion::new(0.0, 0.0, 0.0, 1.0));
    }
    UnitQuaternion::from_quaternion(Quaternion::new(w, cross.x, cross.y, cross.z))
}

fn limits(limits: Option<[f64; 2]>, most: f64) -> Result<()> {
    let ordered = |[min, max]: [f64; 2]| min <= max && min >= -most && max <= most;
    if !limits.is_none_or(ordered) {
        return Err(invalid(
            "/limits",
            format!("/limits must be [min, max] with min <= max, within -{most} and {most}"),
        ));
    }
    Ok(())
}

/// The joint between two bodies at these poses.
pub(crate) fn build(joint: &Joint, a: &Isometry<Real>, b: &Isometry<Real>) -> Result<GenericJoint> {
    let anchor = match joint.anchor {
        Some(anchor) => check::point(anchor, "/anchor")?,
        None => Point::from(b.translation.vector),
    };
    let frames = |mask, axis: Vector<Real>| {
        let world = Isometry::from_parts(Translation3::from(anchor.coords), along(axis));
        GenericJointBuilder::new(mask)
            .local_frame1(a.inverse() * world)
            .local_frame2(b.inverse() * world)
    };
    let limited = |builder: GenericJointBuilder, axis, range: Option<[f64; 2]>| match range {
        Some(range) => builder.limits(axis, range),
        None => builder,
    };
    let builder = match joint.kind {
        JointKind::Fixed => frames(JointAxesMask::LOCKED_FIXED_AXES, Vector::x()),
        JointKind::Point => frames(JointAxesMask::LOCKED_SPHERICAL_AXES, Vector::x()),
        JointKind::Hinge {
            axis,
            limits: range,
        } => {
            let axis = check::direction(axis, "/axis")?;
            limits(range, PI)?;
            let builder = frames(JointAxesMask::LOCKED_REVOLUTE_AXES, axis);
            limited(builder, JointAxis::AngX, range)
        }
        JointKind::Slider {
            axis,
            limits: range,
        } => {
            let axis = check::direction(axis, "/axis")?;
            limits(range, crate::MAX_VALUE)?;
            let builder = frames(JointAxesMask::LOCKED_PRISMATIC_AXES, axis);
            limited(builder, JointAxis::LinX, range)
        }
        JointKind::Spring {
            anchor_a,
            rest_length,
            stiffness,
            damping,
        } => {
            let anchor_a = match anchor_a {
                Some(anchor_a) => check::point(anchor_a, "/anchor_a")?,
                None => Point::from(a.translation.vector),
            };
            check::not_negative(rest_length, "/rest_length")?;
            check::not_negative(stiffness, "/stiffness")?;
            check::not_negative(damping, "/damping")?;
            let mut spring = SpringJoint::new(rest_length, stiffness, damping).data;
            spring.set_local_anchor1(a.inverse_transform_point(&anchor_a));
            spring.set_local_anchor2(b.inverse_transform_point(&anchor));
            spring.set_contacts_enabled(false);
            return Ok(spring);
        }
    };
    Ok(builder.contacts_enabled(false).build())
}
