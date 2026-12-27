//! The scene document: its data types, validation, commands and placement.
//! The registry of operations, through which every other crate offers what it can do.
//!
//! Every Formora crate can use this one, so it depends on none of them.
pub mod anim;
pub mod anim_graph;
pub mod asset_lib;
mod batch;
pub mod budget;
pub mod call;
pub mod changes;
pub mod constraints;
pub mod curve;
pub(crate) mod delta;
pub mod error;
pub mod evaluated;
pub mod files;
pub mod game;
pub mod geom_cache;
pub mod image;
mod instances;
pub mod json;
pub mod material_graph;
pub mod merge;
pub mod mesh;
pub mod modifier;
pub mod motion;
pub mod operation;
pub mod operations;
pub mod physics;
pub mod plugin;
pub mod procedural;
pub mod project;
mod references;
pub mod scene;
pub mod scene_store;
pub mod schema;
pub mod sculpt;
pub mod serve;
pub mod shapekey;
pub mod texture;
pub mod transforms;
