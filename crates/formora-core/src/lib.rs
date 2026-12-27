//! The scene document: its data types, validation, commands and placement.
//! The registry of operations, through which every other crate offers what it can do.
//!
//! Every Formora crate can use this one, so it depends on none of them.
pub mod anim;
pub mod asset_lib;
pub mod anim_graph;
mod batch;
pub mod budget;
pub mod call;
pub mod changes;
pub mod color_mgmt;
pub mod constraints;
pub mod curve;
pub(crate) mod delta;
pub mod error;
pub mod evaluated;
pub mod files;
pub mod game;
pub mod gi_settings;
pub mod image;
mod instances;
pub mod json;
pub mod lighting;
pub mod lod;
pub mod material_graph;
pub mod merge;
pub mod mesh;
pub mod modifier;
pub mod motion;
pub mod operation;
pub mod operations;
pub mod pcg;
pub mod physics;
pub mod procedural;
pub mod postfx;
pub mod project;
mod references;
pub mod scene;
pub mod scene_store;
pub mod schema;
pub mod sculpt;
pub mod serve;
pub mod shapekey;
pub mod sim_cache;
pub mod terrain;
pub mod texture;
pub mod transforms;
pub mod world_partition;
