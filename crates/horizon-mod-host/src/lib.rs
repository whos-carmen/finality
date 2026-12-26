//! Installed mod code loading above the engine (docs/layers.md, arismoko/horizon#2534).
//! The platform prepares the engine, loads mods here, then makes one engine start call.
#![deny(unsafe_code)]

#[allow(unsafe_code)]
mod native_libraries;
pub use native_libraries::{GAME_BUILD_ID, RUSTC_VERSION, main};

mod loading;
pub use loading::{BuiltinMod, main_with, register_builtin};
mod mods_button;

/// Establish main-thread stack capacity before compiler-child handling.
pub use horizon_guest_stack::prepare_main as prepare_main_stack;
pub use horizon_mod_wasm::compile_child;

/// Registers platform gameplay runners that live beside `horizon-client` before `prepare()`.
pub fn register_platform() {
    let _ = horizon_pregen_runner::register();
}

/// Handles the private compiler invocation before any game startup work.
pub fn exit_if_compile_child() {
    horizon_guest_stack::prepare_main();
    if let Some(code) = compile_child(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
}

// Keeps the empty `mod_points` in the SDK build (Cargo.toml says why).
use mod_points as _;

/// A point listener of generated native startup; none exists since #19576.
pub use mod_api::__private::native::SlotListener;

#[cfg(test)]
#[path = "../build_identity.rs"]
#[allow(dead_code)] // `resolve` runs `git`; only build.rs calls it, the tests stay off processes
mod build_identity;

/// Finality: registers the host callback allowing scripts to trigger the entity inspector.
pub fn set_inspect_entity_handler(cb: fn(u32, String)) {
    finality_lua::set_inspect_entity_handler(cb);
}

/// Finality: registers the host callback receiving JSON-serialized `PanelOp` payloads from scripts.
pub fn set_panel_op_handler(cb: fn(String)) {
    finality_lua::set_panel_op_handler(cb);
}

/// Finality: dispatches a JSON-serialized `PanelAction` from the host UI into script listeners.
pub fn dispatch_panel_action_json(json: &str) {
    finality_lua::dispatch_panel_action_json(json);
}

/// Finality: reads a font or image from an installed mod package for the host UI.
pub fn read_package_asset(path: &str) -> Option<Vec<u8>> {
    finality_lua::read_package_asset(path)
}

/// Finality: includes script data changed since the last tick in an entity snapshot.
pub use finality_lua::snapshot_entity_attachments;
