//! Common tools used by [`super::glow_integration`] and [`super::wgpu_integration`].

use web_time::Instant;

use std::{path::PathBuf, sync::Arc};
use winit::event_loop::ActiveEventLoop;

use raw_window_handle::{HasDisplayHandle as _, HasWindowHandle as _};

use egui::{DeferredViewportUiCallback, ViewportBuilder, ViewportId};
use egui_winit::{EventResponse, WindowSettings};

use crate::epi;

#[cfg_attr(
    any(target_os = "ios", target_env = "ohos"),
    allow(dead_code, unused_variables, unused_mut)
)]
pub fn viewport_builder(
    egui_zoom_factor: f32,
    event_loop: &ActiveEventLoop,
    native_options: &mut epi::NativeOptions,
    window_settings: &mut Option<WindowSettings>,
) -> ViewportBuilder {
    profiling::function_scope!();

    let mut viewport_builder = native_options.viewport.clone();

    // On some Linux systems, a window size larger than the monitor causes crashes,
    // and on Windows the window does not appear at all.
    let clamp_size_to_monitor_size = viewport_builder.clamp_size_to_monitor_size.unwrap_or(true);

    // Always use the default window size / position on iOS and OpenHarmony. Trying to restore
    // previous desktop coordinates causes iOS to open too small and OpenHarmony to teleport or
    // resize the OS-managed root window after launch.
    #[cfg(not(any(target_os = "ios", target_env = "ohos")))]
    let inner_size_points = if let Some(window_settings) = window_settings {
        // Restore pos/size from previous session

        if clamp_size_to_monitor_size {
            window_settings.clamp_size_to_sane_values(largest_monitor_point_size(
                egui_zoom_factor,
                event_loop,
            ));
        }
        window_settings.clamp_position_to_monitors(egui_zoom_factor, event_loop);

        viewport_builder =
            window_settings.initialize_viewport_builder(egui_zoom_factor, viewport_builder);
        Some(window_settings.inner_size_points())
    } else {
        if let Some(pos) = viewport_builder.position {
            viewport_builder = viewport_builder.with_position(pos);
        }

        if clamp_size_to_monitor_size && let Some(initial_window_size) = viewport_builder.inner_size
        {
            let initial_window_size = egui::NumExt::at_most(
                initial_window_size,
                largest_monitor_point_size(egui_zoom_factor, event_loop),
            );
            viewport_builder = viewport_builder.with_inner_size(initial_window_size);
        }

        viewport_builder.inner_size
    };

    #[cfg(not(any(target_os = "ios", target_env = "ohos")))]
    if native_options.centered {
        profiling::scope!("center");
        if let Some(monitor) = event_loop
            .primary_monitor()
            .or_else(|| event_loop.available_monitors().next())
        {
            let monitor_size = monitor
                .size()
                .to_logical::<f32>(egui_zoom_factor as f64 * monitor.scale_factor());
            let inner_size = inner_size_points.unwrap_or(egui::Vec2 { x: 800.0, y: 600.0 });
            if 0.0 < monitor_size.width && 0.0 < monitor_size.height {
                let x = (monitor_size.width - inner_size.x) * 0.5;
                let y = (monitor_size.height - inner_size.y) * 0.5;
                viewport_builder = viewport_builder.with_position([x, y]);
            }
        }
    }

    match core::mem::take(&mut native_options.window_builder) {
        Some(hook) => hook(viewport_builder),
        None => viewport_builder,
    }
}

pub fn apply_window_settings(
    window: &winit::window::Window,
    window_settings: Option<WindowSettings>,
) {
    profiling::function_scope!();
    if let Some(window_settings) = window_settings {
        window_settings.initialize_window(window);
    }
}

#[cfg(not(any(target_os = "ios", target_env = "ohos")))]
fn largest_monitor_point_size(egui_zoom_factor: f32, event_loop: &ActiveEventLoop) -> egui::Vec2 {
    profiling::function_scope!();
    let mut max_size = egui::Vec2::ZERO;

    let available_monitors = {
        profiling::scope!("available_monitors");
        event_loop.available_monitors()
    };

    for monitor in available_monitors {
        let size = monitor
            .size()
            .to_logical::<f32>(egui_zoom_factor as f64 * monitor.scale_factor());
        let size = egui::vec2(size.width, size.height);
        max_size = max_size.max(size);
    }

    if max_size == egui::Vec2::ZERO {
        egui::Vec2::splat(16000.0)
    } else {
        max_size
    }
}

// ----------------------------------------------------------------------------

/// For loading/saving app state and/or egui memory to disk.
pub fn create_storage(_app_name: &str) -> Option<Box<dyn epi::Storage>> {
    #[cfg(feature = "persistence")]
    if let Some(storage) = super::file_storage::FileStorage::from_app_id(_app_name) {
        return Some(Box::new(storage));
    }
    None
}

#[allow(clippy::allow_attributes, clippy::unnecessary_wraps)]
pub fn create_storage_with_file(_file: impl Into<PathBuf>) -> Option<Box<dyn epi::Storage>> {
    #[cfg(feature = "persistence")]
    return Some(Box::new(
        super::file_storage::FileStorage::from_ron_filepath(_file),
    ));
    #[cfg(not(feature = "persistence"))]
    None
}

// ----------------------------------------------------------------------------

/// Stands in for the system font provider when the `system_fonts` feature is off.
///
/// It never finds a font, but tells you once why nothing was even looked for,
/// so missing CJK/Arabic/emoji glyphs don't look like an egui bug.
#[cfg(not(feature = "system_fonts"))]
#[derive(Default)]
struct MissingSystemFontsWarning {
    warned: core::sync::atomic::AtomicBool,
}

#[cfg(not(feature = "system_fonts"))]
impl egui::FontProvider for MissingSystemFontsWarning {
    fn font_for(&self, request: &egui::FallbackRequest<'_>) -> Option<egui::FontInsert> {
        use core::sync::atomic::Ordering::Relaxed;
        if !self.warned.swap(true, Relaxed) {
            log::info!(
                "No font has {:?}. \
                 Enable the `system_fonts` feature in `eframe`, \
                 add a font with `egui::Context::add_font`, \
                 or set `NativeOptions::system_font_fallback` to `false` to silence this.",
                request.cluster
            );
        }
        None
    }
}

// ----------------------------------------------------------------------------

/// Everything needed to make a winit-based integration for [`epi`].
///
/// Only one instance per app (not one per viewport).
pub struct EpiIntegration {
    pub frame: epi::Frame,
    last_auto_save: Instant,
    pub beginning: Instant,
    is_first_frame: bool,
    pub egui_ctx: egui::Context,

    /// Input that we have received, but not yet given to egui,
    /// because we haven't run any pass since (see [`Self::update_logic_only`]).
    pending_raw_input: egui::RawInput,

    pending_full_output: egui::FullOutput,

    /// When set, it is time to close the native window.
    close: bool,

    can_drag_window: bool,
    #[cfg(feature = "persistence")]
    persist_window: bool,

    /// Settings the root window was restored with, for the parts applied when it is first shown.
    restored_window_settings: Option<WindowSettings>,

    /// Normal (non-maximized) geometry of the root window, as last saved.
    #[cfg(feature = "persistence")]
    normal_geometry: Option<egui_winit::WindowGeometry>,

    app_icon_setter: super::app_icon::AppTitleIconSetter,
}

impl EpiIntegration {
    #[allow(clippy::allow_attributes, clippy::too_many_arguments)]
    pub fn new(
        egui_ctx: egui::Context,
        window: Option<&Arc<winit::window::Window>>,
        event_loop: &ActiveEventLoop,
        app_name: &str,
        native_options: &crate::NativeOptions,
        storage: Option<Box<dyn epi::Storage>>,
        #[cfg(feature = "glow")] gl: Option<std::sync::Arc<glow::Context>>,
        #[cfg(feature = "glow")] glow_register_native_texture: Option<
            Box<dyn FnMut(glow::Texture) -> egui::TextureId>,
        >,
        #[cfg(feature = "wgpu_no_default_features")] wgpu_render_state: Option<
            egui_wgpu::RenderState,
        >,
    ) -> Self {
        let frame = epi::Frame {
            info: epi::IntegrationInfo { cpu_usage: None },
            storage,
            #[cfg(feature = "glow")]
            gl,
            #[cfg(feature = "glow")]
            glow_register_native_texture,
            #[cfg(feature = "wgpu_no_default_features")]
            // We only care about the surface config if we are using wgpu
            wgpu_surface_config: wgpu_render_state
                .is_some()
                .then_some(native_options.wgpu_options.surface),
            #[cfg(feature = "wgpu_no_default_features")]
            wgpu_render_state,
            window: window.cloned(),
            raw_display_handle: if let Some(window) = window {
                window.display_handle().map(|h| h.as_raw())
            } else {
                event_loop.display_handle().map(|h| h.as_raw())
            },
            raw_window_handle: window
                .ok_or(raw_window_handle::HandleError::NotSupported)
                .and_then(|window| window.window_handle().map(|h| h.as_raw())),
            activation_token: None,
            egui_ctx: Some(egui_ctx.clone()),
        };

        let icon = native_options
            .viewport
            .icon
            .clone()
            .unwrap_or_else(|| std::sync::Arc::new(load_default_egui_icon()));

        let app_icon_setter = super::app_icon::AppTitleIconSetter::new(
            native_options
                .viewport
                .title
                .clone()
                .unwrap_or_else(|| app_name.to_owned()),
            Some(icon),
        );

        if native_options.system_font_fallback {
            egui_ctx.add_font_provider(cfg_select! {
                feature = "system_fonts" => Arc::new(egui_system_font_provider::SystemFontProvider::new()),
                _ => Arc::new(MissingSystemFontsWarning::default()),
            });
        }

        let restored_window_settings = window.and_then(|_| load_window_settings(frame.storage()));
        #[cfg(feature = "persistence")]
        let normal_geometry = if should_persist_window_settings() {
            restored_window_settings
                .map(|settings| settings.normal_geometry())
                .or_else(|| {
                    // Nothing saved yet, so use the window's own geometry, unless it starts maximized:
                    let window = window?;
                    (!window.is_maximized() && window.fullscreen().is_none()).then(|| {
                        egui_winit::WindowGeometry::from_window(egui_ctx.zoom_factor(), window)
                    })
                })
        } else {
            None
        };

        Self {
            frame,
            last_auto_save: Instant::now(),
            pending_raw_input: Default::default(),
            pending_full_output: Default::default(),
            close: false,
            can_drag_window: false,
            #[cfg(feature = "persistence")]
            persist_window: native_options.persist_window,
            restored_window_settings,
            #[cfg(feature = "persistence")]
            normal_geometry,
            app_icon_setter,
            beginning: Instant::now()
                .checked_sub(web_time::Duration::from_secs_f64(egui_ctx.time()))
                .unwrap_or_else(Instant::now),
            is_first_frame: true,
            egui_ctx,
        }
    }

    /// If `true`, it is time to close the native window.
    pub fn should_close(&self) -> bool {
        self.close
    }

    pub fn on_window_event(
        &mut self,
        window: &winit::window::Window,
        egui_winit: &mut egui_winit::State,
        event: &winit::event::WindowEvent,
    ) -> EventResponse {
        profiling::function_scope!(egui_winit::short_window_event_description(event));

        use winit::event::{ElementState, MouseButton, WindowEvent};

        if let WindowEvent::MouseInput {
            button: MouseButton::Left,
            state: ElementState::Pressed,
            ..
        } = event
        {
            self.can_drag_window = true;
        }

        egui_winit.on_window_event(window, event)
    }

    pub fn pre_update(&mut self) {
        self.app_icon_setter.update();
    }

    /// Run user code - this can create immediate viewports, so hold no locks over this!
    ///
    /// If `viewport_ui_cb` is None, we are in the root viewport and will call
    /// [`crate::App::logic`] and [`crate::App::ui`].
    ///
    /// Only call this when the ui will actually be shown;
    /// use [`Self::update_logic_only`] otherwise.
    pub fn update(
        &mut self,
        app: &mut dyn epi::App,
        viewport_ui_cb: Option<&DeferredViewportUiCallback>,
        raw_input: egui::RawInput,
    ) -> egui::FullOutput {
        let raw_input = self.prepare_raw_input(app, raw_input);

        let close_requested = raw_input.viewport().close_requested();

        let is_root_viewport = viewport_ui_cb.is_none();

        let full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            if let Some(viewport_ui_cb) = viewport_ui_cb {
                // Child viewport
                profiling::scope!("viewport_callback");
                viewport_ui_cb(ui);
            } else {
                {
                    profiling::scope!("App::logic");
                    app.logic(ui.ctx(), &mut self.frame);
                }
                {
                    profiling::scope!("App::ui");
                    app.ui(ui, &mut self.frame);
                }
            }
        });

        if is_root_viewport && close_requested {
            let canceled = full_output.viewport_output[&ViewportId::ROOT]
                .commands
                .contains(&egui::ViewportCommand::CancelClose);
            self.handle_close_request(canceled);
        }

        self.pending_full_output.append(full_output);
        core::mem::take(&mut self.pending_full_output)
    }

    /// Let the app tick its logic without showing any ui,
    /// because the window is minimized or occluded.
    ///
    /// No egui pass is run, so all ui state is left untouched:
    /// the app will find everything where it left it once the window is visible again.
    ///
    /// Only call this for the root viewport: only it has [`crate::App::logic`].
    pub fn update_logic_only(
        &mut self,
        app: &mut dyn epi::App,
        raw_input: egui::RawInput,
    ) -> egui::LogicOutput {
        let raw_input = self.prepare_raw_input(app, raw_input);

        let close_requested = raw_input.viewport().close_requested();

        let logic_output = self.egui_ctx.run_logic(&raw_input, |ctx| {
            profiling::scope!("App::logic");
            app.logic(ctx, &mut self.frame);
        });

        // No pass consumed the input, so save it for the next one:
        self.pending_raw_input = raw_input;

        if close_requested {
            let canceled = logic_output
                .viewport_commands
                .get(&ViewportId::ROOT)
                .is_some_and(|commands| commands.contains(&egui::ViewportCommand::CancelClose));
            self.handle_close_request(canceled);
        }

        logic_output
    }

    /// Prepend any input we couldn't give to egui earlier, set the time, and run the app hook.
    fn prepare_raw_input(
        &mut self,
        app: &mut dyn epi::App,
        new_input: egui::RawInput,
    ) -> egui::RawInput {
        let mut raw_input = core::mem::take(&mut self.pending_raw_input);
        raw_input.append(new_input); // The new input wins where they overlap

        raw_input.time = Some(self.beginning.elapsed().as_secs_f64());

        super::viewport_hooks::with(|hooks| hooks.raw_input(&self.egui_ctx, &mut raw_input));
        app.raw_input_hook(&self.egui_ctx, &mut raw_input);

        raw_input
    }

    fn handle_close_request(&mut self, canceled: bool) {
        if canceled {
            log::debug!("Closing of root viewport canceled with ViewportCommand::CancelClose");
        } else {
            log::debug!("Closing root viewport (ViewportCommand::CancelClose was not sent)");
            self.close = true;
        }
    }

    pub fn report_frame_time(&mut self, seconds: f32) {
        self.frame.info.cpu_usage = Some(seconds);
    }

    pub fn post_rendering(&mut self, window: &winit::window::Window) {
        profiling::function_scope!();
        if core::mem::take(&mut self.is_first_frame) {
            if let Some(window_settings) = &self.restored_window_settings {
                window_settings.before_first_show(window);
            }
            // We keep hidden until we've painted something. See https://github.com/emilk/egui/pull/2279
            // On OpenHarmony, default-visible windows start visible to avoid minimizing the root
            // Ability; skip a redundant `set_visible(true)` call when already visible.
            if !cfg!(target_env = "ohos") || window.is_visible() != Some(true) {
                window.set_visible(true);
            }
            if let Some(window_settings) = &self.restored_window_settings {
                window_settings.after_first_show(window);
            }
        }
    }

    // ------------------------------------------------------------------------
    // Persistence stuff:

    pub fn maybe_autosave(
        &mut self,
        app: &mut dyn epi::App,
        window: Option<&winit::window::Window>,
    ) {
        let now = Instant::now();
        if now - self.last_auto_save > app.auto_save_interval() {
            self.save(app, window);
            self.last_auto_save = now;
        }
    }

    pub fn save(&mut self, app: &mut dyn epi::App, window: Option<&winit::window::Window>) {
        #[cfg(not(feature = "persistence"))]
        let _ = (self, app, window);

        #[cfg(feature = "persistence")]
        if let Some(storage) = self.frame.storage_mut() {
            profiling::function_scope!();

            if let Some(window) = window
                && self.persist_window
                && should_persist_window_settings()
            {
                profiling::scope!("native_window");
                let window_settings = WindowSettings::from_window(
                    self.egui_ctx.zoom_factor(),
                    window,
                    self.normal_geometry,
                );
                self.normal_geometry = Some(window_settings.normal_geometry());
                epi::set_value(storage, STORAGE_WINDOW_KEY, &window_settings);
            }
            if app.persist_egui_memory() {
                profiling::scope!("egui_memory");
                self.egui_ctx
                    .memory(|mem| epi::set_value(storage, STORAGE_EGUI_MEMORY_KEY, mem));
            }
            {
                profiling::scope!("App::save");
                app.save(storage);
            }

            profiling::scope!("Storage::flush");
            storage.flush();
        }
    }
}

fn load_default_egui_icon() -> egui::IconData {
    profiling::function_scope!();
    #[expect(clippy::unwrap_used)]
    crate::icon_data::from_png_bytes(&include_bytes!("../../data/icon.png")[..]).unwrap()
}

#[cfg(feature = "persistence")]
const STORAGE_EGUI_MEMORY_KEY: &str = "egui";

#[cfg(feature = "persistence")]
const STORAGE_WINDOW_KEY: &str = "window";

/// Returns whether OS window geometry (`WindowSettings`: position, size, maximized, fullscreen)
/// should be loaded, restored, and saved.
///
/// On `OpenHarmony`, the OS manages root window placement and sizing, so replaying saved desktop
/// geometry teleports or resizes the window after launch. App storage and `egui::Memory`
/// persistence remain unaffected.
pub(crate) fn should_persist_window_settings() -> bool {
    should_persist_window_settings_for_target(cfg!(target_env = "ohos"))
}

fn should_persist_window_settings_for_target(is_ohos: bool) -> bool {
    !is_ohos
}

pub fn load_window_settings(_storage: Option<&dyn epi::Storage>) -> Option<WindowSettings> {
    profiling::function_scope!();
    if !should_persist_window_settings() {
        return None;
    }
    #[cfg(feature = "persistence")]
    {
        epi::get_value(_storage?, STORAGE_WINDOW_KEY)
    }
    #[cfg(not(feature = "persistence"))]
    None
}

pub fn load_egui_memory(_storage: Option<&dyn epi::Storage>) -> Option<egui::Memory> {
    profiling::function_scope!();
    #[cfg(feature = "persistence")]
    {
        epi::get_value(_storage?, STORAGE_EGUI_MEMORY_KEY)
    }
    #[cfg(not(feature = "persistence"))]
    None
}

/// Returns a [`ViewportBuilder`] configured for initial native window creation.
///
/// On desktop targets, windows start hidden until the first frame is painted so no unpainted
/// window flashes (and so `AccessKit` can attach before first show). On `OpenHarmony`, creating a
/// hidden window minimizes the root Ability or defers non-root `XComponent` surface creation
/// (which would deadlock first paint), so the caller's requested visibility is preserved.
pub fn initial_window_builder(builder: &ViewportBuilder) -> ViewportBuilder {
    initial_window_builder_for_target(builder, cfg!(target_env = "ohos"), false)
}

/// Returns a [`ViewportBuilder`] configured for initial native window creation of a root or
/// child viewport.
///
/// In addition to [`initial_window_builder`]'s visibility handling, on `OpenHarmony` root
/// viewports clear desktop-oriented initial geometry (`inner_size`, `position`, `maximized`) so
/// the OS owns initial placement without post-load resize/move jumps.
pub fn initial_viewport_builder(builder: &ViewportBuilder, is_root: bool) -> ViewportBuilder {
    initial_window_builder_for_target(builder, cfg!(target_env = "ohos"), is_root)
}

fn initial_window_builder_for_target(
    builder: &ViewportBuilder,
    is_ohos: bool,
    is_root: bool,
) -> ViewportBuilder {
    if is_ohos {
        egui_winit::sanitize_initial_viewport_builder_for_target(builder, true, is_root)
    } else {
        builder.clone().with_visible(false)
    }
}

/// Whether a newly created window should be shown via `set_visible(true)` after its first paint.
pub fn should_show_after_first_paint(builder: &ViewportBuilder) -> bool {
    should_show_after_first_paint_for_target(builder, cfg!(target_env = "ohos"))
}

fn should_show_after_first_paint_for_target(builder: &ViewportBuilder, is_ohos: bool) -> bool {
    !is_ohos && builder.visible != Some(false)
}

#[cfg(test)]
mod tests {
    use super::{
        initial_window_builder_for_target, should_persist_window_settings_for_target,
        should_show_after_first_paint_for_target,
    };
    use egui::ViewportBuilder;

    #[test]
    fn desktop_starts_hidden_and_shows_after_first_paint_unless_explicitly_hidden() {
        let default_builder = ViewportBuilder::default();
        assert_eq!(
            initial_window_builder_for_target(&default_builder, false, true).visible,
            Some(false),
            "desktop default window should start hidden until first paint"
        );
        assert!(
            should_show_after_first_paint_for_target(&default_builder, false),
            "desktop default window should show after first paint"
        );

        let visible_builder = ViewportBuilder::default().with_visible(true);
        assert_eq!(
            initial_window_builder_for_target(&visible_builder, false, true).visible,
            Some(false),
            "desktop explicitly visible window should start hidden until first paint"
        );
        assert!(
            should_show_after_first_paint_for_target(&visible_builder, false),
            "desktop explicitly visible window should show after first paint"
        );

        let hidden_builder = ViewportBuilder::default().with_visible(false);
        assert_eq!(
            initial_window_builder_for_target(&hidden_builder, false, true).visible,
            Some(false),
            "desktop explicitly hidden window should remain hidden"
        );
        assert!(
            !should_show_after_first_paint_for_target(&hidden_builder, false),
            "desktop explicitly hidden window must not auto-show after first paint"
        );
    }

    #[test]
    fn ohos_preserves_requested_visibility_and_never_defers_first_show() {
        let default_builder = ViewportBuilder::default();
        assert_eq!(
            initial_window_builder_for_target(&default_builder, true, true).visible,
            None,
            "OHOS default window must not force visible=false"
        );
        assert!(
            !should_show_after_first_paint_for_target(&default_builder, true),
            "OHOS default window should not defer show until after first paint"
        );

        let visible_builder = ViewportBuilder::default().with_visible(true);
        assert_eq!(
            initial_window_builder_for_target(&visible_builder, true, true).visible,
            Some(true),
            "OHOS explicitly visible window should stay visible=true"
        );
        assert!(
            !should_show_after_first_paint_for_target(&visible_builder, true),
            "OHOS explicitly visible window should not defer show"
        );

        let hidden_builder = ViewportBuilder::default().with_visible(false);
        assert_eq!(
            initial_window_builder_for_target(&hidden_builder, true, true).visible,
            Some(false),
            "OHOS explicitly hidden window should preserve visible=false"
        );
        assert!(
            !should_show_after_first_paint_for_target(&hidden_builder, true),
            "OHOS explicitly hidden window must stay hidden until explicitly shown"
        );
    }

    #[test]
    fn ohos_skips_window_settings_persistence_and_sanitizes_only_root_geometry() {
        assert!(
            should_persist_window_settings_for_target(false),
            "desktop should keep persisting OS window settings"
        );
        assert!(
            !should_persist_window_settings_for_target(true),
            "OHOS must skip loading/saving OS window geometry"
        );

        let builder = ViewportBuilder::default()
            .with_inner_size([1280.0, 820.0])
            .with_min_inner_size([640.0, 480.0])
            .with_position([40.0, 60.0])
            .with_maximized(true);

        let ohos_root = initial_window_builder_for_target(&builder, true, true);
        assert_eq!(ohos_root.inner_size, None);
        assert_eq!(ohos_root.position, None);
        assert_eq!(ohos_root.maximized, None);
        assert_eq!(ohos_root.min_inner_size, builder.min_inner_size);

        let ohos_child = initial_window_builder_for_target(&builder, true, false);
        assert_eq!(ohos_child.inner_size, builder.inner_size);
        assert_eq!(ohos_child.position, builder.position);
        assert_eq!(ohos_child.maximized, builder.maximized);
    }
}
