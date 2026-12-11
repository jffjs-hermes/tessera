//! wgpu cell-grid renderer. One instanced quad per cell, glyphs from an atlas.
//!
//! Two independent render profiles share one surface: the tile-based world and
//! a higher-density UI grid. [`profile`] holds the pure geometry that maps a
//! profile cell to a physical rectangle; [`Renderer`] draws the world pass and
//! then the UI pass on the same frame.

pub mod atlas;
mod gpu;
pub mod profile;

pub use gpu::{Cell, Renderer};
pub use profile::{
    APPROVED_UI_DENSITY, FitPolicy, FrameView, PhysicalRect, ProfileGeometry, ProfileKind,
    ProfileView, Profiles, UI_LOGICAL_GRID, approved, ui_profile, world_profile,
};
