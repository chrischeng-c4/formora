//! The scene document: its data types, validation, commands and placement.
//! The registry of operations, through which every other crate offers what it can do.
//!
//! Every Formora crate can use this one, so it depends on none of them.
pub mod anim;
mod batch;
pub mod call;
pub mod changes;
pub mod constraints;
pub(crate) mod delta;
pub mod error;
pub mod evaluated;
pub mod files;
pub mod game;
pub mod image;
mod instances;
pub mod json;
pub mod lighting;
pub mod material_graph;
pub mod mesh;
pub mod motion;
pub mod operation;
pub mod operations;
pub mod pcg;
pub mod physics;
pub mod project;
mod references;
pub mod scene;
pub mod scene_store;
pub mod schema;
pub mod serve;
pub mod shapekey;
pub mod sky;
pub mod terrain;
pub mod transforms;
pub mod water_road;
pub mod world_partition;
