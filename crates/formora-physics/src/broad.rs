//! The broad phase: which colliders may touch. It replaces the one of the library, whose state
//! cannot be restored without trusting a size in the snapshot. Its tree also serves the queries.
use crate::MAX_PAIRS;
use crate::tree::{Key, Tree};
use rapier3d_f64::geometry::{BroadPhase, BroadPhasePairEvent, ColliderPair};
use rapier3d_f64::prelude::{
    Aabb, ColliderHandle, ColliderSet, IntegrationParameters, Real, RigidBodySet,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub(crate) fn key(handle: ColliderHandle) -> Key {
    handle.into_raw_parts()
}

pub(crate) fn handle((index, generation): Key) -> ColliderHandle {
    ColliderHandle::from_raw_parts(index, generation)
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Broad {
    /// The enabled colliders, where they are now. A restore builds it again.
    #[serde(skip)]
    pub(crate) tree: Tree,
    /// Each pair that the narrow phase knows, in both orders.
    pub(crate) pairs: BTreeSet<(Key, Key)>,
    /// A pair was left out, because there were `MAX_PAIRS` already.
    #[serde(skip)]
    pub(crate) full: bool,
}

/// The box of a collider with the margin within which the solver already looks for contacts.
pub(crate) fn bounds(
    colliders: &ColliderSet,
    handle: ColliderHandle,
    prediction: Real,
) -> Option<Aabb> {
    let collider = colliders.get(handle)?;
    let aabb = collider.compute_collision_aabb(prediction / 2.0);
    let finite = |p: [Real; 3]| p.iter().all(|v| v.is_finite());
    (finite(aabb.mins.into()) && finite(aabb.maxs.into())).then_some(aabb)
}

pub(crate) fn prediction_distance() -> Real {
    IntegrationParameters::default().prediction_distance()
}

impl Broad {
    fn partners(&self, of: Key) -> Vec<Key> {
        self.pairs
            .range((of, (0, 0))..=(of, (u32::MAX, u32::MAX)))
            .map(|pair| pair.1)
            .collect()
    }

    /// Forgets the pairs of a collider that the narrow phase drops by itself.
    fn part(&mut self, key: Key) {
        for other in self.partners(key) {
            self.pairs.remove(&(key, other));
            self.pairs.remove(&(other, key));
        }
    }
}

impl BroadPhase for Broad {
    fn update(
        &mut self,
        _dt: Real,
        prediction_distance: Real,
        colliders: &mut ColliderSet,
        bodies: &RigidBodySet,
        modified: &[ColliderHandle],
        removed: &[ColliderHandle],
        events: &mut Vec<BroadPhasePairEvent>,
    ) {
        // Removed and disabled colliders.
        for &handle in removed {
            self.part(key(handle));
        }
        // Every box moves before any pair is judged: else two bodies that move together
        // would part and meet again in one step.
        let mut moved = Vec::new();
        for &handle in modified {
            if !colliders.get(handle).is_some_and(|c| c.is_enabled()) {
                continue;
            }
            if let Some(aabb) = bounds(colliders, handle, prediction_distance) {
                self.tree.set(key(handle), aabb);
                moved.push((key(handle), aabb));
            }
        }
        let fixed = |of: Key| {
            colliders
                .get(handle(of))
                .and_then(|c| c.parent())
                .is_none_or(|body| bodies.get(body).is_none_or(|b| b.is_fixed()))
        };
        for (of, aabb) in moved {
            let body = colliders.get(handle(of)).and_then(|c| c.parent());
            let mut near = self.tree.overlapping(&aabb);
            near.retain(|&other| {
                other != of
                    && colliders.get(handle(other)).and_then(|c| c.parent()) != body
                    && !(fixed(of) && fixed(other))
            });
            let pair = |other| ColliderPair::new(handle(of), handle(other));
            for other in self.partners(of) {
                if near.binary_search(&other).is_err() {
                    self.pairs.remove(&(of, other));
                    self.pairs.remove(&(other, of));
                    events.push(BroadPhasePairEvent::DeletePair(pair(other)));
                }
            }
            for other in near {
                if self.pairs.len() >= 2 * MAX_PAIRS && !self.pairs.contains(&(of, other)) {
                    // The step fails. Stop here, before the pairs fill the memory.
                    self.full = true;
                    return;
                }
                if self.pairs.insert((of, other)) {
                    self.pairs.insert((other, of));
                    events.push(BroadPhasePairEvent::AddPair(pair(other)));
                }
            }
        }
    }
}
