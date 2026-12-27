//! Rigid bodies, colliders, joints, force fields and spatial queries. See `docs/physics.md`.

mod broad;
pub mod cache;
pub mod character;
mod check;
pub mod cloth;
mod data;
mod error;
mod fields;
pub mod fracture;
pub mod gas;
mod joints;
pub mod liquid;
pub mod operations;
pub mod particles;
mod query;
mod snapshot;
pub mod softbody;
mod tree;
mod world;

pub use data::*;
pub use error::{Code, Error, Result};
pub use query::{Filter, Hit, PointHit};
pub use world::{BodyState, Contact, ContactImpulse, Event, EventKind, Simulator, World};

/// Compiles and runs the example of the page.
#[cfg(doctest)]
#[doc = include_str!("../../../docs/physics.md")]
struct PhysicsPage;
