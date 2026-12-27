//! The scene document: its data types, validation, commands and placement.
//! The registry of operations, through which every other crate offers what it can do.
//!
//! Every Formora crate can use this one, so it depends on none of them.
pub mod anim;
pub mod audio;
mod batch;
pub mod call;
pub mod changes;
pub mod color_mgmt;
pub mod composite;
pub mod constraints;
pub(crate) mod delta;
pub mod drawing;
pub mod edit_timeline;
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
pub mod physics;
pub mod postfx;
pub mod project;
mod references;
pub mod scene;
pub mod scene_store;
pub mod schema;
pub mod sequence;
pub mod serve;
pub mod shapekey;
pub mod tracking_mask;
pub mod transforms;
