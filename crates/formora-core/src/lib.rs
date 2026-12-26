//! The scene document: its data types, validation, commands and placement.
//! The registry of operations, through which every other crate offers what it can do.
//!
//! Every Formora crate can use this one, so it depends on none of them.
pub mod anim;
mod batch;
pub mod call;
pub mod changes;
pub mod cloth;
pub mod constraints;
pub(crate) mod delta;
pub mod error;
pub mod evaluated;
pub mod files;
pub mod fracture;
pub mod game;
pub mod gas;
pub mod image;
mod instances;
pub mod json;
pub mod liquid;
pub mod mesh;
pub mod motion;
pub mod operation;
pub mod operations;
pub mod particles;
pub mod physics;
pub mod project;
mod references;
pub mod scene;
pub mod scene_store;
pub mod schema;
pub mod serve;
pub mod shapekey;
pub mod sim_cache;
pub mod softbody;
pub mod transforms;
