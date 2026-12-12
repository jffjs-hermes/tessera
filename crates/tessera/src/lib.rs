//! Tessera demo application library surface.
//!
//! The bulk of the demo lives in the binary (`main.rs`, which owns the winit
//! loop and content loading); this library crate exposes the deterministic,
//! headless simulation harness and the script integration so integration tests
//! can drive the Zapper demo without a window. Keeping these out of the binary
//! means `--headless` CI can exercise them from `cargo test`.

pub mod devtools;
pub mod mods;
pub mod player_log;
pub mod player_projection;
pub mod scripting;
pub mod sim;
pub mod sim_run;
pub mod ui;

pub use mods::{Overlay, apply_mod_patches, discover_sources};
pub use player_log::{ActorRef, MessageKind, PlayerLog, PlayerMessage};
pub use scripting::ScriptBridge;
pub use sim::{
    PlayerAction, RenderTarget, Sim, build_cells, build_cells_at, build_visible_cells_at,
};
pub use sim_run::{BuildSpec, RunResult, Scenario, SimPack, SimSummary};
pub use ui::shell::compose as compose_ui;
