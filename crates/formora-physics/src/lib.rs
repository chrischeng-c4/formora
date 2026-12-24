//! Rigid bodies, colliders, joints, force fields and spatial queries. See `docs/physics.md`.

mod broad;
mod check;
mod data;
mod error;
mod fields;
mod joints;
mod query;
mod snapshot;
mod tree;
mod world;

pub use data::*;
pub use error::{Code, Error, Result};
pub use query::{Filter, Hit, PointHit};
pub use world::{BodyState, Contact, Event, EventKind, World};

/// Compiles and runs the example of the page.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/physics.md")]
struct PhysicsPage;
