//! Rigid bodies, colliders, joints, force fields and spatial queries. See `docs/physics.md`.
// The signatures come before the code. Remove this with the last `todo!`.
#![allow(unused_variables, unreachable_code)]

mod data;
mod error;
mod query;
mod world;

pub use data::*;
pub use error::{Code, Error, Result};
pub use query::{Filter, Hit, PointHit};
pub use world::{BodyState, Contact, Event, EventKind, World};

/// Compiles and runs the example of the page.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/physics.md")]
struct PhysicsPage;
