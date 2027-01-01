//! The engine module contains the core components of the Orinium engine,
//! including the bridge, CSS handling, HTML parsing, input processing,
//! layout management, rendering model, and tree structure.

pub mod animation;
pub mod background_worker;
pub mod bridge;
pub mod cache_stats;
pub mod css;
pub mod html;
pub mod image_decoder;
pub mod input;
pub mod js;
pub mod layouter;
pub mod origin;
pub mod permissions;
pub mod port;
pub mod renderer_model;
pub mod svg;
pub mod tree;
pub mod ui;
pub(crate) mod url;
