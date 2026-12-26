//! Finality egui UI shell and developer tools.
//!
//! Independent of `finality-lua`: hosts the `/data` NBT inspector and provides
//! the foundation for future custom in-game and multiplayer UIs.

pub mod assets;
pub mod canvas;
pub mod nbt_tree;
pub mod painter;
pub mod panels;
pub mod style;

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use egui::{Context, RichText, ViewportId};
use egui_winit::State as EguiWinitState;
use horizon_core::nbt::Tag;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::keyboard::PhysicalKey;
use winit::window::Window;

pub use assets::set_asset_loader;
pub use canvas::{CanvasSpec, DrawOp};
pub use nbt_tree::{NbtEdit, NbtTreeState};
pub use panels::{DockCorner, PanelAction, PanelButton, PanelElement, PanelManager, PanelOp, PanelSpec, StatItem, TableRow, push_panel_op, take_panel_ops};
pub use style::{PanelStyle, UiColor};
use painter::EguiPainter;

/// What the NBT inspector is currently viewing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectTarget {
    Entity { id: u32, label: String },
    Block { pos: [i32; 3] },
    Storage { id: String },
}

impl InspectTarget {
    pub fn display_label(&self) -> String {
        match self {
            Self::Entity { id, label } => format!("Entity #{id} ({label})"),
            Self::Block { pos } => format!("Block [{}, {}, {}]", pos[0], pos[1], pos[2]),
            Self::Storage { id } => format!("Storage {id}"),
        }
    }
}

/// Requests sent by commands, test tools, or mods to open/close the inspector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UiRequest {
    Open(InspectTarget),
    OpenLastOrToggle,
    Close,
    ToggleFocus,
}

static PENDING_REQUESTS: OnceLock<Mutex<Vec<UiRequest>>> = OnceLock::new();

fn request_queue() -> &'static Mutex<Vec<UiRequest>> {
    PENDING_REQUESTS.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn push_request(req: UiRequest) {
    request_queue()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(req);
}

pub fn take_requests() -> Vec<UiRequest> {
    let mut q = request_queue().lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *q)
}

/// Per-frame actions emitted back to `horizon-client`.
#[derive(Default, Debug)]
pub struct UiFrameActions {
    pub refresh_requested: bool,
    pub edit_requested: Option<NbtEdit>,
    pub closed: bool,
    pub focus_detached: bool,
    pub panel_actions: Vec<PanelAction>,
}

/// What the game shows behind the windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behind {
    /// The world: an attached mouse belongs to the windows, wherever it is, and not to the camera.
    World,
    /// A screen of the game, with buttons of its own: the mouse is the windows' only over one of them.
    Screen,
    /// The title screen, where the windows are not drawn.
    Title,
}

/// Result of routing a `winit` `WindowEvent` through `FinalityUi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventOutcome {
    /// If `true`, do not forward the event to vanilla game input handlers.
    pub consumed: bool,
    /// `true` when mouse/keyboard input is attached to `egui` and cursor should stay unlocked.
    pub mouse_attached: bool,
}

/// Keys and mouse buttons whose press went to the UI. Whoever saw a press must also see its release: a game that
/// misses one goes on walking, or using what the player clicked, until the key is pressed again.
#[derive(Default)]
struct HeldInputs(HashSet<Input>);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Input {
    Key(PhysicalKey),
    Button(MouseButton),
}

impl HeldInputs {
    /// Whether to keep `event` from the game, given whether the UI wants it.
    fn route(&mut self, event: &WindowEvent, wanted: bool) -> bool {
        let (input, state) = match event {
            // A key that repeats was pressed before; only that first press says whose it is.
            WindowEvent::KeyboardInput { event, .. } if event.repeat => return wanted,
            WindowEvent::KeyboardInput { event, .. } => (Input::Key(event.physical_key), event.state),
            WindowEvent::MouseInput { button, state, .. } => (Input::Button(*button), *state),
            // Releases outside the window are never told.
            WindowEvent::Focused(false) => {
                self.0.clear();
                return wanted;
            }
            _ => return wanted,
        };
        self.input(input, state, wanted)
    }

    fn input(&mut self, input: Input, state: ElementState, wanted: bool) -> bool {
        match (state, wanted) {
            (ElementState::Pressed, true) => _ = self.0.insert(input),
            (ElementState::Pressed, false) => _ = self.0.remove(&input),
            (ElementState::Released, _) => return self.0.remove(&input),
        }
        wanted
    }
}

pub struct FinalityUi {
    ctx: Context,
    winit_state: EguiWinitState,
    painter: Option<EguiPainter>,
    pub open: bool,
    pub mouse_attached: bool,
    held: HeldInputs,
    /// Whether a window was open when `last_window_closed` was last asked.
    had_window: bool,
    pub focus_key_label: String,
    pub target: Option<InspectTarget>,
    pub snapshot: Option<Tag>,
    pub status_msg: Option<String>,
    pub auto_refresh: bool,
    pub tree: NbtTreeState,
    pending_actions: UiFrameActions,
    last_refresh_frame: u64,
    frame_count: u64,
    manual_target_input: String,
    pub panels: PanelManager,
    /// Panel actions of the pass being built; egui may run a frame's pass twice.
    pass_actions: Vec<PanelAction>,
}

fn mouse_is_ours(behind: Behind, over_window: bool) -> bool {
    match behind {
        Behind::World => true,
        Behind::Screen => over_window,
        Behind::Title => false,
    }
}

fn window_closed(had: &mut bool, has: bool) -> bool {
    std::mem::replace(had, has) && !has
}

impl FinalityUi {
    pub fn new(window: &Window, focus_key_label: impl Into<String>) -> Self {
        let ctx = Context::default();
        ctx.set_fonts(assets::default_fonts());
        let mut visuals = egui::Visuals::dark();
        visuals.text_cursor.stroke = egui::Stroke::new(2.0, egui::Color32::WHITE);
        ctx.set_visuals(visuals);
        // Ctrl and + or - are keys like others to a terminal.
        ctx.options_mut(|options| options.zoom_with_keyboard = false);
        let winit_state = EguiWinitState::new(
            ctx.clone(),
            ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        Self {
            ctx,
            winit_state,
            painter: None,
            open: false,
            mouse_attached: false,
            held: HeldInputs::default(),
            had_window: false,
            focus_key_label: focus_key_label.into(),
            target: None,
            snapshot: None,
            status_msg: None,
            auto_refresh: true,
            tree: NbtTreeState::default(),
            pending_actions: UiFrameActions::default(),
            last_refresh_frame: 0,
            frame_count: 0,
            manual_target_input: String::new(),
            panels: PanelManager::default(),
            pass_actions: Vec::new(),
        }
    }

    pub fn open_target(&mut self, target: InspectTarget, attach_mouse: bool) {
        self.target = Some(target);
        self.open = true;
        if attach_mouse {
            self.mouse_attached = true;
        }
        self.pending_actions.refresh_requested = true;
        self.status_msg = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.mouse_attached = false;
        self.pending_actions.closed = true;
    }

    pub fn has_any_open(&self) -> bool {
        self.open || self.panels.any_open()
    }

    pub fn has_interactive_open(&self) -> bool {
        self.open || self.panels.any_floating_open()
    }

    /// Whether the last window has closed since the last call, by its close button or a script. The mouse then goes
    /// back to the game even if a docked panel is still showing, which needs none.
    pub fn last_window_closed(&mut self) -> bool {
        let has_window = self.has_interactive_open();
        let closed = window_closed(&mut self.had_window, has_window);
        if closed {
            self.mouse_attached = false;
        }
        closed
    }

    pub fn toggle_focus(&mut self) -> bool {
        if !self.has_any_open() {
            return false;
        }
        self.mouse_attached = !self.mouse_attached;
        if !self.mouse_attached {
            self.pending_actions.focus_detached = true;
        }
        self.mouse_attached
    }

    pub fn set_snapshot(&mut self, tag: Option<Tag>, status: Option<String>) {
        self.snapshot = tag;
        if let Some(s) = status {
            self.status_msg = Some(s);
        }
    }

    pub fn take_actions(&mut self) -> UiFrameActions {
        std::mem::take(&mut self.pending_actions)
    }

    pub fn handle_window_event(&mut self, window: &Window, event: &WindowEvent, behind: Behind) -> EventOutcome {
        if !self.has_any_open() || !self.mouse_attached || behind == Behind::Title {
            return EventOutcome {
                consumed: self.held.route(event, false),
                mouse_attached: false,
            };
        }
        let resp = self.winit_state.on_window_event(window, event);
        let wants_pointer = self.ctx.egui_wants_pointer_input();
        let wants_kb = self.ctx.egui_wants_keyboard_input();
        let consumed = match event {
                WindowEvent::CursorMoved { .. } if behind == Behind::Screen => false, // the screen follows it too
                WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. }
                | WindowEvent::CursorMoved { .. } => mouse_is_ours(behind, wants_pointer),
                _ if resp.consumed => true,
                WindowEvent::KeyboardInput { .. } | WindowEvent::Ime(_) => wants_kb,
                _ => wants_pointer && resp.consumed,
            };
        EventOutcome {
            consumed: self.held.route(event, consumed),
            mouse_attached: self.mouse_attached,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target_view: &wgpu::TextureView,
        width_px: u32,
        height_px: u32,
        format: wgpu::TextureFormat,
        window: &Window,
    ) {
        if !self.has_any_open() || width_px == 0 || height_px == 0 {
            return;
        }
        let render_format = format.remove_srgb_suffix();
        if self.painter.as_ref().is_none_or(|p| p.format() != render_format) {
            self.painter = Some(EguiPainter::new(device, render_format));
        }

        self.frame_count = self.frame_count.wrapping_add(1);
        if self.auto_refresh
            && self.target.is_some()
            && self.frame_count.saturating_sub(self.last_refresh_frame) >= 20
        {
            self.last_refresh_frame = self.frame_count;
            self.pending_actions.refresh_requested = true;
        }

        let mut raw_input = self.winit_state.take_egui_input(window);
        // FinalityUi is lazily created after WindowEvent::Focused(true) has already
        // fired, so egui-winit can stay stuck unfocused (hiding TextEdit carets).
        if self.mouse_attached {
            raw_input.focused = true;
        }
        let ctx = self.ctx.clone();
        let mut full_output = ctx.run_ui(raw_input, |ui| {
            self.build_ui(ui);
        });
        self.pending_actions.panel_actions.append(&mut self.pass_actions);

        self.winit_state
            .handle_platform_output(window, full_output.platform_output);

        let pixels_per_point = full_output.pixels_per_point;
        let clipped = self.ctx.tessellate(full_output.shapes, pixels_per_point);

        if let Some(painter) = &mut self.painter {
            painter.apply_textures(device, queue, &full_output.textures_delta);
            // egui asserts in debug builds that a delta was dealt with before it is dropped.
            full_output.textures_delta.clear();
            painter.render(
                device,
                queue,
                encoder,
                target_view,
                width_px,
                height_px,
                pixels_per_point,
                &clipped,
            );
        }
    }

    fn build_ui(&mut self, ui: &mut egui::Ui) {
        let mut open = self.open;
        let focus_hint = self.focus_key_label.clone();

        if self.has_interactive_open() && !self.mouse_attached {
            egui::Area::new(egui::Id::unique("finality_ui_focus_badge"))
                .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 12.0))
                .show(ui.ctx(), |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "Finality Inspector open — press [{focus_hint}] to attach mouse"
                            ))
                            .small(),
                        );
                    });
                });
        }

        if self.open {
        egui::Window::new("Finality — Data Inspector")
            .open(&mut open)
            .default_pos(egui::pos2(12.0, 12.0))
            .default_size(egui::vec2(380.0, 340.0))
            .min_size(egui::vec2(260.0, 160.0))
            .resizable([true, true])
            .constrain(true)
            .show(ui.ctx(), |ui| {
                ui.horizontal(|ui| {
                    let target_text = self
                        .target
                        .as_ref()
                        .map_or_else(|| "No target selected".to_owned(), InspectTarget::display_label);
                    ui.strong(target_text);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mode_label = if self.mouse_attached {
                            format!("Mouse: UI [{focus_hint}]")
                        } else {
                            format!("Mouse: Game [{focus_hint}]")
                        };
                        if ui.small_button(mode_label).clicked() {
                            self.mouse_attached = !self.mouse_attached;
                            if !self.mouse_attached {
                                self.pending_actions.focus_detached = true;
                            }
                        }
                    });
                });

                ui.separator();

                ui.horizontal(|ui| {
                    if ui.button("Refresh").clicked() {
                        self.pending_actions.refresh_requested = true;
                    }
                    ui.checkbox(&mut self.auto_refresh, "Auto");
                    if ui.button("Expand all").clicked() {
                        self.tree.expand_all_once = true;
                    }
                    ui.add(
                        egui::TextEdit::singleline(&mut self.tree.filter)
                            .hint_text("Filter keys / values...")
                            .desired_width(f32::INFINITY),
                    );
                });

                if let Some(msg) = &self.status_msg {
                    ui.colored_label(egui::Color32::from_rgb(170, 220, 170), msg);
                }

                ui.separator();

                let scroll_h = (ui.available_height() - 34.0).max(60.0);
                egui::ScrollArea::both()
                    .max_height(scroll_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        if let Some(tag) = &self.snapshot {
                            let acts = nbt_tree::show_nbt_tree(ui, &mut self.tree, tag);
                            if let Some(path) = acts.copied_path {
                                self.status_msg = Some(format!("Copied path: {path}"));
                            }
                            if let Some(edit) = acts.edit {
                                self.status_msg = Some(format!(
                                    "Applied edit: {} = {}",
                                    edit.path, edit.snbt_value
                                ));
                                self.pending_actions.edit_requested = Some(edit);
                            }
                        } else {
                            ui.label("Run /inspect (or click an entity with the Inspector Stick) to inspect NBT data.");
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("Storage ID:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.manual_target_input)
                            .hint_text("namespace:path")
                            .desired_width(180.0),
                    );
                    if ui.button("Open").clicked() && !self.manual_target_input.trim().is_empty() {
                        let id = self.manual_target_input.trim().to_owned();
                        self.target = Some(InspectTarget::Storage { id });
                        self.pending_actions.refresh_requested = true;
                    }
                });
            });

        if !open && self.open {
            self.close();
        }
        }

        let mut actions = Vec::new();
        self.panels.render_all(ui.ctx(), &mut actions);
        self.pass_actions = actions;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::KeyCode;

    #[test]
    fn a_release_goes_where_its_press_went() {
        use ElementState::{Pressed, Released};
        let mut held = HeldInputs::default();
        let (right, walk) = (Input::Button(MouseButton::Right), Input::Key(PhysicalKey::Code(KeyCode::KeyW)));
        // Pressed in the game, released once a window has the mouse and keyboard.
        assert!(!held.input(right, Pressed, false) && !held.input(walk, Pressed, false));
        assert!(!held.input(right, Released, true) && !held.input(walk, Released, true));
        // Pressed in the window, released after it closed.
        assert!(held.input(walk, Pressed, true));
        assert!(held.input(walk, Released, false));
        // Wholly in the window, and then wholly in the game.
        assert!(held.input(right, Pressed, true) && held.input(right, Released, true));
        assert!(!held.input(right, Pressed, false) && !held.input(right, Released, false));
        // A release that never came leaves the next press alone.
        assert!(held.input(walk, Pressed, true));
        assert!(!held.input(walk, Pressed, false) && !held.input(walk, Released, false));
    }

    #[test]
    fn a_screen_of_the_game_can_be_clicked_beside_a_window() {
        assert!(mouse_is_ours(Behind::World, false), "a click beside a window must not hit the world");
        assert!(mouse_is_ours(Behind::Screen, true) && !mouse_is_ours(Behind::Screen, false));
        assert!(!mouse_is_ours(Behind::Title, true));
    }

    #[test]
    fn only_the_last_window_closing_counts() {
        let mut had = false;
        let seen: Vec<bool> = [false, true, true, false, false, true, false]
            .into_iter()
            .map(|has| window_closed(&mut had, has))
            .collect();
        assert_eq!(seen, [false, false, false, true, false, false, true]);
    }
}
