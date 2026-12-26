//! Gameplay and startup, above the reusable client library.
// No `#![recursion_limit]` or other inner attribute horizon-mixins doesn't know here: the
// launcher's horizon-mixins then rejects every native mod targeting this crate (#8169).
#![forbid(unsafe_code)]
extern crate self as horizon_client;
pub use horizon_client_lib::carrier_store;
pub use horizon_client_lib::*;
#[doc(hidden)]
pub mod entry;

// The game's allocator lives in the library, not the executable: the prebuilt game (arismoko/horizon#589) is this crate as a
// dylib, and the allocator must be the one its code and the mods' executable share. The Windows and macOS archives
// build with `system-allocator`: their loaders bind each library to std's own allocator, which everything then
// shares (arismoko/horizon#2394, arismoko/horizon#3877).
#[cfg(not(feature = "system-allocator"))]
#[global_allocator]
static ALLOCATOR: horizon_threads::GameAllocator = horizon_threads::GAME_ALLOCATOR;
pub mod game;
/// The deterministic commands microbenchmark harness, for its example only:
/// not part of the shipped game or the mod surface.
#[cfg(feature = "commands-bench")]
#[doc(hidden)]
pub use game::commands_bench;
/// The deterministic mob-tick microbenchmark harness, for its example only:
/// not part of the shipped game or the mod surface.
#[cfg(feature = "mob-tick-bench")]
#[doc(hidden)]
pub use game::mob_tick_bench;
/// The deterministic structure-reach microbenchmark harness, for its
/// example only: not part of the shipped game or the mod surface.
#[cfg(feature = "structures-reach-bench")]
#[doc(hidden)]
pub use game::structures_bench;
pub mod orb_limits;
pub mod server_impulse;

#[cfg(test)]
mod test_cwd_isolation {
    #[test]
    fn test_binary_starts_in_isolated_game_dir() {
        horizon_threads::test_game_dir::ensure_linked();
        let isolated = horizon_threads::test_game_dir::isolated_dir()
            .expect("test binary should start in a per-binary scratch game directory");
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_ne!(
            std::fs::canonicalize(isolated).unwrap_or_else(|_| isolated.to_path_buf()),
            std::fs::canonicalize(manifest).unwrap_or_else(|_| manifest.to_path_buf()),
        );
    }
}

/// Finality: queues an entity NBT inspector open request for the `egui` dev tool.
pub fn request_inspect_entity(id: u32, label: String) {
    finality_ui::push_request(finality_ui::UiRequest::Open(
        finality_ui::InspectTarget::Entity { id, label },
    ));
}

type AttachmentSnapshot = fn(u32, &mut horizon_core::nbt::Compound);
static ENTITY_ATTACHMENT_SNAPSHOT: std::sync::OnceLock<AttachmentSnapshot> = std::sync::OnceLock::new();

/// Finality: lets the scripting runtime add pending data to an entity's saved attachments.
pub fn set_entity_attachment_snapshot(snapshot: AttachmentSnapshot) {
    let _ = ENTITY_ATTACHMENT_SNAPSHOT.set(snapshot);
}

static PANEL_ACTION_CB: std::sync::OnceLock<fn(&str)> = std::sync::OnceLock::new();

/// Finality: parses and enqueues a JSON-serialized `PanelOp` for the `egui` panel manager.
pub fn push_panel_op_json(json: &str) {
    match serde_json::from_str::<finality_ui::PanelOp>(json) {
        Ok(op) => finality_ui::push_panel_op(op),
        Err(err) => log::warn!("[finality_ui] invalid PanelOp JSON: {err}"),
    }
}

/// Finality: registers a callback invoked with JSON-serialized `PanelAction` events.
pub fn set_panel_action_handler(cb: fn(&str)) {
    let _ = PANEL_ACTION_CB.set(cb);
}

/// Finality: registers where the UI reads mod fonts and images from.
pub fn set_ui_asset_loader(loader: fn(&str) -> Option<Vec<u8>>) {
    finality_ui::set_asset_loader(loader);
}

/// Finality: forwards a `PanelAction` to the registered host callback (if any).
pub fn emit_panel_action_json(json: &str) {
    if let Some(cb) = PANEL_ACTION_CB.get() {
        cb(json);
    }
}
