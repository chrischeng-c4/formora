//! Planar melee contact and frame-independent swing timing.
use super::planar::{self, Barrier};
use glam::DVec2;

/// A horizontal disc representing a target at the strike height.
#[derive(Debug, Clone, Copy)]
pub struct Target {
    pub id: usize,
    pub center: [f32; 2],
    pub radius: f32,
}

/// A finite sector in the horizontal x/along plane, in metres and radians.
#[derive(Debug, Clone, Copy)]
pub struct ArcStrike {
    pub origin: [f32; 2],
    pub forward: [f32; 2],
    pub reach: f32,
    pub half_angle: f32,
    pub height: f32,
}

fn point(value: [f32; 2]) -> DVec2 {
    DVec2::from_array(value.map(f64::from))
}

impl ArcStrike {
    /// Return the nearest unobstructed target ID. Disc and sector boundaries
    /// count as contact. Equal contact distances favour centre alignment, then
    /// the lowest ID. Any invalid input fails closed.
    pub fn first_hit(&self, barriers: &[Barrier], targets: &[Target]) -> Option<usize> {
        let origin = point(self.origin);
        let forward = point(self.forward);
        if !origin.is_finite()
            || !forward.is_finite()
            || forward == DVec2::ZERO
            || !self.reach.is_finite()
            || self.reach <= 0.0
            || !(0.0..=std::f32::consts::PI).contains(&self.half_angle)
            || targets.iter().any(|target| {
                !point(target.center).is_finite()
                    || !target.radius.is_finite()
                    || target.radius < 0.0
            })
            || !planar::free(barriers, self.origin, 0.0, self.height)
        {
            return None;
        }

        let forward = forward.normalize();
        let reach = f64::from(self.reach);
        let half_angle = f64::from(self.half_angle).min(std::f64::consts::PI);
        targets
            .iter()
            .filter_map(|target| {
                let delta = point(target.center) - origin;
                let radius = f64::from(target.radius);
                let signed_angle = libm::atan2(forward.perp_dot(delta), forward.dot(delta));
                // The ray nearest to the disc centre within the sector is the
                // first possible contact, including glances on a straight edge.
                let (ray, distance) = if signed_angle.abs() <= half_angle {
                    let distance = (delta.length() - radius).max(0.0);
                    (delta.try_normalize().unwrap_or(forward), distance)
                } else {
                    let angle = signed_angle.clamp(-half_angle, half_angle);
                    let (sin, cos) = libm::sincos(angle);
                    let ray = forward * cos + forward.perp() * sin;
                    (ray, contact_distance(delta, radius, ray)?)
                };
                if distance > reach {
                    return None;
                }
                let contact = (origin + ray * distance).to_array().map(|v| v as f32);
                // Require a clear centre line as well as the actual contact line.
                // This keeps a disc protruding past a wall from granting a hit
                // through the wall, including a narrow exposed edge near a door.
                if !planar::clear(barriers, self.origin, target.center, 0.0, self.height)
                    || !planar::clear(barriers, self.origin, contact, 0.0, self.height)
                {
                    return None;
                }
                Some((distance, signed_angle.abs(), target.id))
            })
            .min_by(|a, b| {
                a.0.total_cmp(&b.0)
                    .then_with(|| a.1.total_cmp(&b.1))
                    .then_with(|| a.2.cmp(&b.2))
            })
            .map(|(_, _, id)| id)
    }
}

// Find the near intersection of a ray from the strike origin with a disc.
// Combining the radial and angular constraints here also rejects misses
// beyond the corner where the two finite sector boundaries meet.
fn contact_distance(delta: DVec2, radius: f64, ray: DVec2) -> Option<f64> {
    let outside = delta.length_squared() - radius * radius;
    if outside <= 0.0 {
        return Some(0.0);
    }
    let projection = delta.dot(ray);
    let perpendicular = delta.perp_dot(ray);
    let remainder = radius * radius - perpendicular * perpendicular;
    if projection <= 0.0 || remainder < 0.0 {
        return None;
    }
    // This equivalent form avoids subtracting nearly equal numbers.
    Some(outside / (projection + remainder.sqrt()))
}

/// Swing markers in elapsed seconds from the start of the action.
#[derive(Debug, Clone, Copy)]
pub struct Swing {
    pub windup: f32,
    pub impact: f32,
    pub duration: f32,
}

impl Swing {
    fn valid(&self) -> bool {
        self.windup > 0.0
            && self.windup < self.impact
            && self.impact < self.duration
            && self.duration.is_finite()
    }

    /// True when a valid, forward interval crosses impact, including its end.
    /// Intervals starting at or after impact never trigger it again.
    pub fn crossed_impact(&self, before: f32, after: f32) -> bool {
        self.valid()
            && before.is_finite()
            && after.is_finite()
            && before >= 0.0
            && before < self.impact
            && self.impact <= after
    }

    /// Map elapsed seconds to authored pose progress. Start, windup, impact
    /// and duration correspond to 0, 0.35, 0.55 and 1. Later times return 1.
    /// Negative or non-finite elapsed time and invalid markers return None.
    pub fn phase(&self, elapsed: f32) -> Option<f32> {
        if !self.valid() || !elapsed.is_finite() || elapsed < 0.0 {
            return None;
        }
        Some(if elapsed <= self.windup {
            0.35 * (elapsed / self.windup)
        } else if elapsed <= self.impact {
            0.35 + 0.2 * ((elapsed - self.windup) / (self.impact - self.windup))
        } else {
            0.55 + 0.45
                * ((elapsed.min(self.duration) - self.impact) / (self.duration - self.impact))
        })
    }
}
