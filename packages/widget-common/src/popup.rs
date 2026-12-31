use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use chrono::Local;
use eframe::egui::{
    self, Color32, ColorImage, CursorIcon, FontData, FontDefinitions, FontFamily, FontId, Galley,
    Id, Key, Painter, PointerButton, Pos2, Rect, ScrollArea, Sense, TextureHandle, TextureOptions,
    Ui, UiBuilder, Vec2, ViewportBuilder, ViewportCommand, emath::GuiRounding, pos2, vec2,
};
use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MonitorFromPoint, MonitorFromWindow,
};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use winit::platform::windows::{CornerPreference, WindowExtWindows};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::config::WidgetConfig;
use crate::icons;
use crate::models::NO_LIMITS;
use crate::state::{AppState, Snapshot};
use crate::theme::{self, Font};
use crate::utils::{format_until, round_percent};

const WIDTH: f32 = 380.0;
const PAD: f32 = 16.0;
const TITLEBAR_HEIGHT: f32 = 36.0;
const LOGO_SIZE: f32 = 20.0;
const WRAP_WIDTH: f32 = WIDTH - 2.0 * PAD;
const BAR_WIDTH: f32 = WRAP_WIDTH - 28.0;
const BAR_HEIGHT: f32 = 10.0;
const CARD_PADX: f32 = 14.0;
const CARD_PADY: f32 = 12.0;
const LABEL_INSET: f32 = 3.0;
const OFFSCREEN: [f32; 2] = [9999.0, 9999.0];
const TICK: Duration = Duration::from_secs(30);
const BOLD: &str = "bold";

#[derive(Default)]
pub struct PopupSlot {
    ctx: Mutex<Option<egui::Context>>,
}

impl PopupSlot {
    pub fn is_open(&self) -> bool {
        self.lock().is_some()
    }

    pub fn request_repaint(&self) {
        if let Some(ctx) = &*self.lock() {
            ctx.request_repaint();
        }
    }

    pub fn close(&self) {
        if let Some(ctx) = &*self.lock() {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn lock(&self) -> MutexGuard<'_, Option<egui::Context>> {
        self.ctx.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub fn run_popup(state: &Arc<AppState>, slot: &Arc<PopupSlot>) {
    if slot.is_open() {
        return;
    }
    let config = state.config();
    let ctx = egui::Context::default();
    *slot.lock() = Some(ctx.clone());
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_title(config.popup_title)
            .with_decorations(false)
            .with_always_on_top()
            .with_resizable(false)
            .with_taskbar(false)
            .with_position(OFFSCREEN)
            .with_inner_size([WIDTH, TITLEBAR_HEIGHT]),
        dithering: false,
        ..Default::default()
    };
    let popup = Popup {
        state: Arc::clone(state),
        logo: None,
        placed: false,
    };
    let _ = eframe::run_native_ext(
        config.app_name,
        options,
        Some(ctx),
        Box::new(|cc| {
            if let Some(window) = cc.winit_window() {
                window.set_undecorated_shadow(false);
                window.set_corner_preference(CornerPreference::DoNotRound);
                window.set_border_color(None);
            }
            cc.egui_ctx.set_fonts(fonts());
            cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
            Ok(Box::new(popup))
        }),
    );
    *slot.lock() = None;
}

struct Popup {
    state: Arc<AppState>,
    logo: Option<(f32, TextureHandle)>,
    placed: bool,
}

impl eframe::App for Popup {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        color(theme::BG).to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let config = self.state.config();
        let monitor = monitor_layout(frame, self.placed);
        let scale = ctx.pixels_per_point();
        let available = monitor.available_size(scale, self.placed);
        let content =
            PopupBodyLayout::layout(ui.painter(), config, &self.state.snapshot(), available.x);
        let size = window_size(vec2(content.width, content.height), available);
        self.fit_window(&ctx, size, monitor);

        let window = ui.max_rect();
        ui.painter().rect_filled(window, 0, color(config.accent));
        let body = window.shrink(1.0);
        ui.painter().rect_filled(body, 0, color(theme::BG));
        let bar = Rect::from_min_size(body.min, vec2(body.width(), TITLEBAR_HEIGHT));
        self.titlebar(ui, bar, config);
        let view = Rect::from_min_max(pos2(body.left(), bar.bottom()), body.max);
        if view.height() > 0.0 {
            if content.height > view.height() {
                content.paint_scrolled(ui, view);
            } else {
                content.paint(
                    ui.painter(),
                    pos2(view.left() + PAD, view.top() + 8.0),
                    view.width() - 2.0 * PAD,
                );
            }
        }

        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        ctx.request_repaint_after(TICK);
    }
}

impl Popup {
    fn fit_window(&mut self, ctx: &egui::Context, size: Vec2, monitor: MonitorLayout) {
        let (inner, outer) = ctx.input(|i| (i.viewport().inner_rect, i.viewport().outer_rect));
        let Some(inner) = inner else { return };
        let scale = ctx.pixels_per_point();
        if needs_resize(inner.size(), size, scale) {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            if self.placed
                && let Some(outer) = outer
            {
                ctx.send_viewport_cmd(ViewportCommand::OuterPosition(resize_position(
                    outer,
                    size,
                    scale,
                    monitor.work,
                )));
            }
        } else if !self.placed {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(
                monitor.home_position(size) / scale,
            ));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
            self.placed = true;
            ctx.request_repaint();
        }
    }

    fn titlebar(&mut self, ui: &Ui, bar: Rect, config: &WidgetConfig) {
        let ctx = ui.ctx();
        ui.painter().rect_filled(bar, 0, color(theme::TITLEBAR));

        let logo = Rect::from_min_size(
            bar.min + vec2(10.0, (TITLEBAR_HEIGHT - LOGO_SIZE) / 2.0),
            Vec2::splat(LOGO_SIZE),
        )
        .round_to_pixels(ctx.pixels_per_point());
        let uv = Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0));
        let texture = self.logo_texture(ctx, config);
        ui.painter().image(texture, logo, uv, Color32::WHITE);

        let title = text(
            ui.painter(),
            config.popup_title,
            theme::FONT_TITLE,
            theme::TEXT,
            None,
        );
        let title_pos = pos2(
            logo.right() + 8.0 + LABEL_INSET,
            bar.center().y - title.size().y / 2.0,
        );

        let (close, left) = right_aligned_hover_button(
            ui,
            bar,
            bar.right(),
            "✕",
            42.0,
            config.accent,
            config.accent_hover,
        );
        let (refresh, refresh_left) = right_aligned_hover_button(
            ui,
            bar,
            left,
            "⟳",
            34.0,
            theme::TEXT_MUTED,
            theme::BTN_BG_HOV,
        );
        let drag_area = Rect::from_min_max(bar.min, pos2(refresh_left, bar.bottom()));
        ui.painter()
            .with_clip_rect(drag_area)
            .galley(title_pos, title, Color32::PLACEHOLDER);
        if ui
            .interact(drag_area, Id::unique("titlebar"), Sense::drag())
            .drag_started_by(PointerButton::Primary)
        {
            ctx.send_viewport_cmd(ViewportCommand::StartDrag);
        }
        if close {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if refresh {
            self.state.trigger_refresh();
        }
    }

    fn logo_texture(&mut self, ctx: &egui::Context, config: &WidgetConfig) -> egui::TextureId {
        let scale = ctx.pixels_per_point();
        if self.logo.as_ref().is_some_and(|(s, _)| *s != scale) {
            self.logo = None;
        }
        let (_, texture) = self.logo.get_or_insert_with(|| {
            let image = icons::render_logo(&config.logo, (LOGO_SIZE * scale).round() as u32);
            let size = [image.width as usize, image.height as usize];
            let image = ColorImage::from_rgba_unmultiplied(size, &image.rgba);
            (
                scale,
                ctx.load_texture("logo", image, TextureOptions::LINEAR),
            )
        });
        texture.id()
    }
}

fn right_aligned_hover_button(
    ui: &Ui,
    bar: Rect,
    right: f32,
    label: &str,
    width: f32,
    fg: &str,
    bg_hover: &str,
) -> (bool, f32) {
    let galley = text(ui.painter(), label, theme::FONT_HEAD, fg, None);
    let rect = Rect::from_x_y_ranges(right - width..=right, bar.y_range());
    let response = ui
        .interact(rect, Id::unique(label), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let hovered = response.hovered();
    let bg = if hovered { bg_hover } else { theme::TITLEBAR };
    ui.painter().rect_filled(rect, 0, color(bg));
    let bold_offset = vec2(1.0, 0.0);
    let pos = rect.center() - galley.mesh_bounds.center().to_vec2() - bold_offset / 2.0;
    ui.painter()
        .galley(pos, Arc::clone(&galley), Color32::PLACEHOLDER);
    ui.painter()
        .galley(pos + bold_offset, galley, Color32::PLACEHOLDER);
    let pressed = hovered && ui.input(|i| i.pointer.primary_pressed());
    (pressed, rect.left())
}

struct PopupBodyLayout {
    items: Vec<Item>,
    width: f32,
    height: f32,
}

enum Item {
    Label {
        galley: Arc<Galley>,
        pady: (f32, f32),
    },
    Card {
        label: Arc<Galley>,
        percent: Arc<Galley>,
        reset: Option<Arc<Galley>>,
        utilization: f64,
    },
}

impl PopupBodyLayout {
    fn layout(
        painter: &Painter,
        config: &WidgetConfig,
        snapshot: &Snapshot,
        max_width: f32,
    ) -> Self {
        let error = snapshot.last_error.as_deref().filter(|e| !e.is_empty());
        let max_width = (max_width - 2.0 * (PAD + 1.0)).max(1.0);
        let max_text = max_width - 2.0 * LABEL_INSET;
        let label = |s: &str, font, fg, wrap: Option<f32>, pady| Item::Label {
            galley: match wrap {
                Some(wrap) => text(painter, s, font, fg, Some(wrap.min(max_text.max(1.0)))),
                None => elided(painter, s, font, fg, max_text),
            },
            pady,
        };
        let mut items = Vec::new();
        match &snapshot.usage {
            None => {
                let placeholder = match error {
                    None => "Loading usage data…",
                    Some(_) => "Could not fetch usage data.",
                };
                items.push(label(
                    placeholder,
                    theme::FONT_HEAD,
                    theme::TEXT,
                    None,
                    (4.0, 6.0),
                ));
                if let Some(error) = error {
                    let wrap = Some(WRAP_WIDTH);
                    items.push(label(
                        error,
                        theme::FONT_BODY,
                        theme::DANGER,
                        wrap,
                        (0.0, 6.0),
                    ));
                }
            }
            Some(usage) => {
                if usage.limits.is_empty() {
                    items.push(label(
                        NO_LIMITS,
                        theme::FONT_HEAD,
                        theme::TEXT_MUTED,
                        None,
                        (4.0, 6.0),
                    ));
                }
                for limit in &usage.limits {
                    let status = theme::status_color_hex(limit.utilization);
                    let percent = round_percent(limit.utilization);
                    let percent = text(
                        painter,
                        &format!("{percent}%"),
                        theme::FONT_PCT,
                        status,
                        None,
                    );
                    let card_width = max_text - 2.0 * CARD_PADX;
                    let reset = limit.resets_at.map(|reset| {
                        let reset = format!("Resets in {}", format_until(Some(reset)));
                        elided(
                            painter,
                            &reset,
                            theme::FONT_BODY,
                            theme::TEXT_MUTED,
                            card_width,
                        )
                    });
                    items.push(Item::Card {
                        label: elided(
                            painter,
                            &limit.label,
                            theme::FONT_HEAD,
                            config.accent,
                            card_width - label_width(&percent),
                        ),
                        percent,
                        reset,
                        utilization: limit.utilization,
                    });
                }
                for detail in &usage.details {
                    items.push(label(
                        detail,
                        theme::FONT_BODY,
                        theme::TEXT_MUTED,
                        None,
                        (0.0, 2.0),
                    ));
                }
                if let Some(error) = error {
                    let failed = format!("Last refresh failed · {error}");
                    let wrap = Some(WRAP_WIDTH);
                    items.push(label(
                        &failed,
                        theme::FONT_BODY,
                        theme::DANGER,
                        wrap,
                        (2.0, 4.0),
                    ));
                }
                let updated = usage.fetched_at.with_timezone(&Local).format("%H:%M:%S");
                let updated = format!("Updated · {updated}");
                items.push(label(
                    &updated,
                    theme::FONT_SMALL,
                    theme::TEXT_DIM,
                    None,
                    (2.0, 0.0),
                ));
            }
        }
        let width = items
            .iter()
            .map(Item::width)
            .fold(WIDTH - 2.0 * (PAD + 1.0), f32::max)
            .min(max_width);
        let height = 8.0 + items.iter().map(Item::height).sum::<f32>() + PAD;
        Self {
            items,
            width,
            height,
        }
    }

    fn paint_scrolled(&self, ui: &mut Ui, view: Rect) -> egui::scroll_area::ScrollAreaOutput<()> {
        let mut scroll_ui = ui.new_child(UiBuilder::new().max_rect(view));
        scroll_ui.set_clip_rect(view);
        scroll_ui.style_mut().visuals = egui::Visuals::dark();
        scroll_ui.spacing_mut().scroll = egui::style::ScrollStyle {
            bar_outer_margin: 3.0,
            bar_width: 8.0,
            floating_width: 8.0,
            dormant_background_opacity: 1.0,
            dormant_handle_opacity: 1.0,
            active_handle_opacity: 1.0,
            ..egui::style::ScrollStyle::floating()
        };
        ScrollArea::vertical()
            .id_salt("usage_body")
            .min_scrolled_height(0.0)
            .max_height(view.height())
            .auto_shrink([false, false])
            .show(&mut scroll_ui, |ui| {
                ui.set_min_size(vec2(view.width(), self.height));
                let origin = ui.max_rect().min + vec2(PAD, 8.0);
                self.paint(ui.painter(), origin, view.width() - 2.0 * PAD);
            })
    }

    fn paint(&self, painter: &Painter, origin: Pos2, width: f32) {
        let mut y = origin.y;
        let clip = painter.clip_rect();
        for item in &self.items {
            let height = item.height();
            if y > clip.bottom() {
                break;
            }
            if y + height < clip.top() {
                y += height;
                continue;
            }
            match item {
                Item::Label { galley, pady } => {
                    let pos = pos2(origin.x, y + pady.0) + Vec2::splat(LABEL_INSET);
                    painter.galley(pos, Arc::clone(galley), Color32::PLACEHOLDER);
                }
                Item::Card {
                    label,
                    percent,
                    reset,
                    utilization,
                } => {
                    let card = Rect::from_min_size(pos2(origin.x, y), vec2(width, height - 10.0));
                    painter.rect_filled(card, 0, color(theme::CARD));
                    let inner = card.shrink2(vec2(CARD_PADX, CARD_PADY));
                    let head = label_height(label).max(label_height(percent));
                    let centered = |g: &Galley| inner.top() + (head - label_height(g)) / 2.0;
                    let label_pos = pos2(inner.left(), centered(label));
                    let percent_x = inner.right() - percent.size().x - 2.0 * LABEL_INSET;
                    let percent_pos = pos2(percent_x, centered(percent));
                    let bar_y = inner.top() + head + 10.0;
                    let reset_pos = pos2(inner.left(), bar_y + BAR_HEIGHT + 8.0);
                    paint_bar(
                        painter,
                        pos2(inner.left(), bar_y),
                        inner.width().min(BAR_WIDTH),
                        *utilization,
                    );
                    for (pos, galley) in [(label_pos, label), (percent_pos, percent)]
                        .into_iter()
                        .chain(reset.as_ref().map(|reset| (reset_pos, reset)))
                    {
                        painter.galley(
                            pos + Vec2::splat(LABEL_INSET),
                            Arc::clone(galley),
                            Color32::PLACEHOLDER,
                        );
                    }
                }
            }
            y += height;
        }
    }
}

impl Item {
    fn width(&self) -> f32 {
        match self {
            Item::Label { galley, .. } => label_width(galley),
            Item::Card {
                label,
                percent,
                reset,
                ..
            } => {
                let head = label_width(label) + label_width(percent);
                BAR_WIDTH
                    .max(head)
                    .max(reset.as_deref().map_or(0.0, label_width))
                    + 2.0 * CARD_PADX
            }
        }
    }

    fn height(&self) -> f32 {
        match self {
            Item::Label { galley, pady } => pady.0 + label_height(galley) + pady.1,
            Item::Card {
                label,
                percent,
                reset,
                ..
            } => {
                let head = label_height(label).max(label_height(percent));
                let reset = reset
                    .as_deref()
                    .map_or(0.0, |reset| 8.0 + label_height(reset));
                2.0 * CARD_PADY + head + 10.0 + BAR_HEIGHT + reset + 10.0
            }
        }
    }
}

fn paint_bar(painter: &Painter, origin: Pos2, width: f32, utilization: f64) {
    let radius = BAR_HEIGHT / 2.0;
    let track = Rect::from_min_size(origin, vec2(width, BAR_HEIGHT));
    painter.rect_filled(track, radius, color(theme::TRACK));
    let value = utilization.clamp(0.0, 1.0) as f32;
    if value > 0.0 {
        let width = (width * value).floor().max(BAR_HEIGHT).min(width);
        let fill = Rect::from_min_size(origin, vec2(width, BAR_HEIGHT));
        painter.rect_filled(fill, radius, color(theme::status_color_hex(utilization)));
    }
}

fn label_width(galley: &Galley) -> f32 {
    galley.size().x + 2.0 * LABEL_INSET
}

fn label_height(galley: &Galley) -> f32 {
    galley.size().y + 2.0 * LABEL_INSET
}

fn text(painter: &Painter, s: &str, font: Font, fg: &str, wrap: Option<f32>) -> Arc<Galley> {
    let wrap = wrap.unwrap_or(f32::INFINITY);
    painter.layout(s.to_owned(), font_id(font), color(fg), wrap)
}

fn elided(painter: &Painter, value: &str, font: Font, fg: &str, width: f32) -> Arc<Galley> {
    let last = value.floor_char_boundary(value.len().min(4096));
    let value = if last < value.len() {
        format!("{}…", &value[..last])
    } else {
        value.to_owned()
    };
    let mut job = egui::text::LayoutJob::simple_singleline(value, font_id(font), color(fg));
    job.wrap.max_width = width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    painter.layout_job(job)
}

fn font_id(font: Font) -> FontId {
    let family = if font.bold {
        FontFamily::Name(BOLD.into())
    } else {
        FontFamily::Proportional
    };
    FontId::new(font.size_pt * 96.0 / 72.0, family)
}

fn color(hex: &str) -> Color32 {
    let [r, g, b] = theme::parse_hex(hex);
    Color32::from_rgb(r, g, b)
}

fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let windir = std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into());
    let dir = PathBuf::from(windir).join("Fonts");
    let mut load = |name: &str, file: &str, index| {
        let data = std::fs::read(dir.join(file)).ok()?;
        let mut font = FontData::from_owned(data);
        font.index = index;
        fonts.font_data.insert(name.to_owned(), Arc::new(font));
        Some(name.to_owned())
    };
    let regular = load("segoeui", "segoeui.ttf", 0);
    let bold = load("segoeuib", "segoeuib.ttf", 0);
    let math = load("cambria-math", "cambria.ttc", 1);
    let symbols = load("seguisym", "seguisym.ttf", 0);
    let defaults = fonts.families[&FontFamily::Proportional].clone();
    for (family, primary) in [
        (FontFamily::Proportional, regular),
        (FontFamily::Name(BOLD.into()), bold),
    ] {
        let chain = primary
            .into_iter()
            .chain(math.clone())
            .chain(symbols.clone())
            .chain(defaults.iter().cloned())
            .collect();
        fonts.families.insert(family, chain);
    }
    fonts
}

fn window_size(content: Vec2, available: Vec2) -> Vec2 {
    (content + vec2(2.0 * (PAD + 1.0), TITLEBAR_HEIGHT + 2.0))
        .ceil()
        .min(available)
}

fn needs_resize(current: Vec2, requested: Vec2, scale: f32) -> bool {
    (current * scale).round() != (requested * scale).round()
}

fn clamp_position(desired: Pos2, size: Vec2, work: Rect) -> Pos2 {
    desired.min(work.max - size).max(work.min)
}

fn resize_position(outer: Rect, size: Vec2, scale: f32, work: Rect) -> Pos2 {
    let physical_size = (size * scale).round();
    let anchor = pos2(
        outer.left() * scale,
        outer.bottom() * scale - physical_size.y,
    );
    clamp_position(anchor, physical_size, work) / scale
}

struct MonitorLayout {
    work: Rect,
    screen: Rect,
    scale: f32,
}

impl MonitorLayout {
    fn available_size(&self, scale: f32, placed: bool) -> Vec2 {
        let size_scale = if placed { scale } else { scale.max(self.scale) };
        (self.work.size() / size_scale).floor()
    }

    fn home_position(&self, size: Vec2) -> Pos2 {
        let physical_size = (size * self.scale).round();
        clamp_position(
            self.screen.max - physical_size - vec2(20.0, 60.0) * self.scale,
            physical_size,
            self.work,
        )
    }
}

fn monitor_layout(frame: &eframe::Frame, placed: bool) -> MonitorLayout {
    let primary = || {
        // SAFETY: MonitorFromPoint takes a position by value and a valid default flag.
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    };
    let monitor = if placed
        && let Ok(handle) = frame.window_handle()
        && let RawWindowHandle::Win32(handle) = handle.as_raw()
    {
        // SAFETY: The handle belongs to the live eframe window and the flag is valid.
        unsafe { MonitorFromWindow(handle.hwnd.get() as _, MONITOR_DEFAULTTONEAREST) }
    } else {
        primary()
    };
    monitor_info(monitor)
        .or_else(|| monitor_info(primary()))
        .unwrap_or_else(|| {
            let size = frame
                .winit_window()
                .and_then(|window| window.primary_monitor())
                .map(|monitor| {
                    let size = monitor.size();
                    vec2(size.width as f32, size.height as f32)
                })
                .unwrap_or(vec2(800.0, 600.0));
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            MonitorLayout {
                work: screen,
                screen,
                scale: 1.0,
            }
        })
}

fn monitor_info(monitor: HMONITOR) -> Option<MonitorLayout> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The monitor is non-null and info is writable with the required size.
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (96, 96);
    // SAFETY: The monitor is non-null and the two DPI outputs are writable.
    let result = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = if result >= 0 && dpi_x > 0 {
        dpi_x as f32 / 96.0
    } else {
        1.0
    };
    let rect = |r: RECT| {
        Rect::from_min_max(
            pos2(r.left as f32, r.top as f32),
            pos2(r.right as f32, r.bottom as f32),
        )
    };
    Some(MonitorLayout {
        work: rect(info.rcWork),
        screen: rect(info.rcMonitor),
        scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Logo, ProviderError, Usage, UsageProvider};

    static CONFIG: WidgetConfig = WidgetConfig {
        app_name: "Test",
        tray_name: "Test",
        display_name: "Test",
        popup_title: "Test",
        tooltip_name: "Test",
        accent: "#dddddd",
        accent_hover: "#eeeeee",
        logo: Logo {
            svg: b"",
            scale: 1.0,
        },
        refresh_interval: Duration::from_secs(60),
    };

    fn snapshot(count: usize, reset: bool) -> Snapshot {
        let fetched_at = chrono::Utc::now();
        let limits = (1..=count)
            .map(|index| crate::UsageLimit {
                key: index.to_string(),
                label: format!("Window {index}"),
                short_label: index.to_string(),
                utilization: 0.25,
                resets_at: reset.then_some(fetched_at),
                severity: "normal".into(),
                is_active: true,
            })
            .collect();
        Snapshot {
            usage: Some(Usage {
                limits,
                fetched_at,
                primary_key: None,
                details: vec!["Plan · Test".into()],
            }),
            last_error: None,
        }
    }

    #[test]
    fn fits_regular_bodies_and_caps_many_windows() {
        let ctx = egui::Context::default();
        let work = Rect::from_min_size(pos2(-1250.0, 40.0), vec2(1200.0, 680.0));
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, work.size())),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            for count in [0, 1, 3, 300] {
                let content = PopupBodyLayout::layout(ui.painter(), &CONFIG, &snapshot(count, true), work.width());
                let size = window_size(vec2(content.width, content.height), work.size());
                let pos = clamp_position(pos2(-300.0, 425.0) - vec2(0.0, size.y), size, work);
                assert!(work.contains_rect(Rect::from_min_size(pos, size)));
                assert_eq!(size.x, if count == 0 { WIDTH } else { WRAP_WIDTH + 2.0 * (PAD + 1.0) });
                assert_eq!(size.y == work.height(), count == 300);
                assert_eq!(content.items.len(), count.max(1) + 2);
                if count == 0 {
                    assert!(matches!(&content.items[0], Item::Label { galley, .. } if galley.job.text == NO_LIMITS));
                }
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn rounded_window_sizes_converge_and_stay_within_the_work_area() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0, 2.25] {
            for points in 100..=1500 {
                let size = vec2(points as f32, points as f32);
                let pixels = (size * scale).round();
                let origin = pos2(9999.0, -1800.0);
                let actual = Rect::from_min_size(origin, pixels) / scale;
                let oversized = Rect::from_min_size(origin, pixels + vec2(1.0, 1.0)) / scale;
                assert!(
                    !needs_resize(actual.size(), size, scale),
                    "{points} at {scale}"
                );
                assert!(
                    needs_resize(oversized.size(), size, scale),
                    "{points} at {scale}"
                );

                let work = Rect::from_min_size(origin, vec2(points as f32, points as f32));
                let capped = window_size(vec2(6000.0, 36000.0), (work.size() / scale).floor());
                let capped_pixels = (capped * scale).round();
                let position = clamp_position(work.max, capped_pixels, work);
                assert!(work.contains_rect(Rect::from_min_size(position, capped_pixels)));
            }
        }
    }

    #[test]
    fn fits_before_and_after_moving_from_a_higher_dpi_monitor() {
        let monitor = MonitorLayout {
            work: Rect::from_min_size(Pos2::ZERO, vec2(2560.0, 1392.0)),
            screen: Rect::from_min_size(Pos2::ZERO, vec2(2560.0, 1440.0)),
            scale: 1.0,
        };
        let initial_scale = 1.5;
        for (height, expected_height, expected_bottom) in
            [(1000.0, 1038.0, 1380.0), (36000.0, 1392.0, 1392.0)]
        {
            let content = vec2(348.0, height);
            let initial = window_size(content, monitor.available_size(initial_scale, false));
            let initial_pixels = (initial * initial_scale).round();
            assert_eq!(initial_pixels.y, 1392.0);
            assert!(!needs_resize(
                initial_pixels / initial_scale,
                initial,
                initial_scale
            ));

            let placed = Rect::from_min_size(
                monitor.home_position(initial),
                (initial * monitor.scale).round(),
            );
            let target = window_size(content, monitor.available_size(monitor.scale, true));
            assert!(needs_resize(placed.size(), target, monitor.scale));
            let position = resize_position(placed, target, monitor.scale, monitor.work);
            let fitted = Rect::from_min_size(position, target);

            assert_eq!(fitted.size(), vec2(382.0, expected_height));
            assert_eq!(fitted.left(), placed.left());
            assert_eq!(fitted.bottom(), expected_bottom);
            assert!(monitor.work.contains_rect(fitted));
            assert!(!needs_resize(fitted.size(), target, monitor.scale));
        }
    }

    #[test]
    fn keeps_resize_anchor_inside_scaled_work_areas() {
        let scale = 1.25;
        let screen = Rect::from_min_size(pos2(-1800.0, -40.0), vec2(1600.0, 900.0));
        for work in [
            Rect::from_min_max(screen.min + vec2(48.0, 0.0), screen.max),
            Rect::from_min_max(screen.min + vec2(0.0, 48.0), screen.max),
            Rect::from_min_max(screen.min, screen.max - vec2(48.0, 0.0)),
            Rect::from_min_max(screen.min, screen.max - vec2(0.0, 48.0)),
        ] {
            let work = work / scale;
            let fit = window_size(vec2(6000.0, 36000.0), work.size().floor());
            let clamped = clamp_position(work.min - vec2(40.0, 200.0), fit, work);
            assert_eq!(clamped, work.min);
            assert!(work.contains_rect(Rect::from_min_size(clamped, fit)));

            let size = vec2(382.0, 460.0);
            let bottom = work.bottom() - 60.0;
            let anchor = pos2(work.left() + 50.0, bottom - size.y);
            let clamped = clamp_position(anchor, size, work);
            assert_eq!(clamped.x, anchor.x);
            assert!((clamped.y + size.y - bottom).abs() < 0.01);
        }
    }

    #[test]
    fn elides_long_labels_and_removes_reset_spacing() {
        let ctx = egui::Context::default();
        let mut no_reset = snapshot(1, false);
        no_reset.usage.as_mut().unwrap().limits[0].label = "Long label".repeat(1000);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let layout = |snapshot: &Snapshot| {
                PopupBodyLayout::layout(ui.painter(), &CONFIG, snapshot, 500.0)
            };
            let card = layout(&no_reset);
            let [
                Item::Card {
                    label, reset: None, ..
                },
                ..,
            ] = card.items.as_slice()
            else {
                panic!("expected a card without reset text");
            };
            assert!(label.elided);
            assert!(window_size(vec2(card.width, card.height), vec2(500.0, 600.0)).x <= 500.0);
            no_reset.usage.as_mut().unwrap().limits[0].label = "Window 1".into();
            let with_reset = layout(&snapshot(1, true));
            let [
                Item::Card {
                    reset: Some(reset), ..
                },
                ..,
            ] = with_reset.items.as_slice()
            else {
                panic!("expected a reset");
            };
            let difference = with_reset.items[0].height() - layout(&no_reset).items[0].height();
            assert!((difference - 8.0 - label_height(reset)).abs() < 0.01);
        });
        output.textures_delta.clear();
    }

    #[test]
    fn scrolling_reaches_last_window_and_updated_row() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(pos2(1.0, 37.0), vec2(378.0, 640.0));
        let snapshot = snapshot(300, true);
        let run = |events| {
            let input = egui::RawInput {
                screen_rect: Some(view.expand(50.0)),
                events,
                ..Default::default()
            };
            let mut range = (0.0, 0.0);
            let mut output = ctx.run_ui(input, |ui| {
                let content = PopupBodyLayout::layout(ui.painter(), &CONFIG, &snapshot, WIDTH);
                let scroll = content.paint_scrolled(ui, view);
                range = (
                    scroll.state.clamped_offset().y,
                    content.height - view.height(),
                );
            });
            output.textures_delta.clear();
            (output, range)
        };
        run(vec![egui::Event::PointerMoved(view.center())]);
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, -100_000.0),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        };
        run(vec![wheel]);
        for _ in 0..11 {
            run(vec![]);
        }
        let (output, (offset, end)) = run(vec![]);
        assert!((offset - end).abs() < 1.0, "{offset} vs {end}");
        for expected in ["Window 300", "Updated ·"] {
            assert!(output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.starts_with(expected))
            }), "{expected}");
        }
    }

    #[test]
    fn titlebar_drag_excludes_refresh_and_close() {
        struct IdleProvider;
        impl UsageProvider for IdleProvider {
            fn fetch_usage(&self) -> Result<Usage, ProviderError> {
                unreachable!()
            }
        }

        for (x, drag, close) in [
            (100.0, true, false),
            (320.0, false, false),
            (360.0, false, true),
        ] {
            let state = AppState::new(Box::new(IdleProvider), &CONFIG);
            let mut popup = Popup {
                state,
                logo: None,
                placed: false,
            };
            let ctx = egui::Context::default();
            ctx.set_fonts(fonts());
            let bar = Rect::from_min_size(Pos2::ZERO, vec2(WIDTH, TITLEBAR_HEIGHT));
            let pos = pos2(x, bar.center().y);
            let mut frame = |events| {
                let input = egui::RawInput {
                    events,
                    ..Default::default()
                };
                let mut output = ctx.run_ui(input, |ui| popup.titlebar(ui, bar, &CONFIG));
                output.textures_delta.clear();
                std::mem::take(
                    &mut output
                        .viewport_output
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .commands,
                )
            };
            frame(vec![egui::Event::PointerMoved(pos)]);
            let commands = frame(vec![egui::Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            }]);
            assert_eq!(
                commands.contains(&ViewportCommand::StartDrag),
                drag,
                "x={x}"
            );
            assert_eq!(commands.contains(&ViewportCommand::Close), close, "x={x}");
        }
    }
}
