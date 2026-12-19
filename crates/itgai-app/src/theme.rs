use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, RichText, Stroke,
    TextStyle, Vec2, Visuals,
};
use std::sync::Arc;

// Warm, crisp native desktop utility palette (Libadwaita / macOS Settings / Linear)
pub const BG_CANVAS: Color32 = Color32::from_rgb(13, 15, 19);
pub const BG_SURFACE: Color32 = Color32::from_rgb(20, 23, 30);
pub const BG_CARD: Color32 = Color32::from_rgb(26, 30, 40);
pub const BG_CARD_HOVER: Color32 = Color32::from_rgb(33, 38, 50);
pub const BG_TRACK: Color32 = Color32::from_rgb(15, 18, 24);
pub const BG_INPUT: Color32 = Color32::from_rgb(16, 19, 26);
pub const BG_TERMINAL: Color32 = Color32::from_rgb(10, 12, 16);

pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(41, 47, 61);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(58, 67, 88);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(242, 244, 249);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(156, 165, 185);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(106, 115, 136);
pub const TEXT_PLACEHOLDER: Color32 = Color32::from_rgba_premultiplied(120, 130, 155, 110);

// Distinct semantic accents (never monotonous!)
pub const ACCENT: Color32 = Color32::from_rgb(79, 139, 255); // Electric blue for primary actions
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(24, 42, 76);
pub const TEAL: Color32 = Color32::from_rgb(45, 212, 191); // Fresh teal for active switches
pub const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const GREEN_SOFT: Color32 = Color32::from_rgb(17, 50, 40);
pub const AMBER: Color32 = Color32::from_rgb(245, 178, 56);
pub const AMBER_SOFT: Color32 = Color32::from_rgb(56, 42, 16);
pub const RED: Color32 = Color32::from_rgb(242, 102, 102);
pub const RED_SOFT: Color32 = Color32::from_rgb(64, 22, 26);

pub fn apply_theme(ctx: &egui::Context) {
    load_native_fonts(ctx);

    let mut visuals = Visuals::dark();
    visuals.window_fill = BG_CANVAS;
    visuals.panel_fill = BG_CANVAS;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.override_text_color = Some(TEXT_PRIMARY);

    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

    visuals.widgets.inactive.bg_fill = BG_CARD;
    visuals.widgets.inactive.weak_bg_fill = BG_CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = BG_CARD_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_CARD_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = ACCENT_SOFT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    // IMPORTANT: Do NOT set global wrap_mode = Wrap, because that squishes buttons ("D\ne\nl\ne\nt\ne")
    // and chips ("d\nn\nf"). Instead, wrap prose/title labels explicitly via `wrap_label`!
    style.wrap_mode = None;
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(11.0, 6.0);
    style.spacing.window_margin = Margin::same(12);
    style.spacing.scroll.bar_width = 5.0;

    style.text_styles.insert(
        TextStyle::Body,
        FontId::new(13.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Button,
        FontId::new(12.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Small,
        FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        TextStyle::Monospace,
        FontId::new(12.0, FontFamily::Monospace),
    );
    style.text_styles.insert(
        TextStyle::Heading,
        FontId::new(16.5, FontFamily::Proportional),
    );

    ctx.set_style(style);
}

fn load_native_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();

    let sans_candidates: &[&str] = &[
        "/usr/share/fonts/adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
        "/usr/share/fonts/inter-fonts/Inter-Regular.ttf",
        "/usr/share/fonts/abattis-cantarell-fonts/Cantarell-Regular.otf",
        "/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
        "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
        "/System/Library/Fonts/SFNS.ttf",
        "/System/Library/Fonts/HelveticaNeue.ttc",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ];
    for path in sans_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("native_sans".into(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Proportional) {
                fam.insert(0, "native_sans".into());
            }
            break;
        }
    }

    let mono_candidates: &[&str] = &[
        "/usr/share/fonts/jetbrains-mono-fonts/JetBrainsMono-Regular.otf",
        "/usr/share/fonts/adwaita-mono-fonts/AdwaitaMono-Regular.ttf",
        "/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
        "/System/Library/Fonts/SFNSMono.ttf",
        "/System/Library/Fonts/Menlo.ttc",
        "C:\\Windows\\Fonts\\consola.ttf",
    ];
    for path in mono_candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("native_mono".into(), Arc::new(FontData::from_owned(bytes)));
            if let Some(fam) = fonts.families.get_mut(&FontFamily::Monospace) {
                fam.insert(0, "native_mono".into());
            }
            break;
        }
    }

    ctx.set_fonts(fonts);
}

/// Safely wraps long prose/titles to available width without affecting sibling buttons.
pub fn wrap_label(ui: &mut egui::Ui, text: impl Into<egui::WidgetText>) {
    ui.add(egui::Label::new(text).wrap());
}

/// Strictly wraps monospace terminal output / long unbroken paths to `max_w` (breaks anywhere if a single token exceeds width).
pub fn wrap_mono_label(ui: &mut egui::Ui, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = ui.available_width().max(80.0);
    job.wrap.break_anywhere = true;
    job.append(
        text,
        0.0,
        egui::TextFormat {
            font_id: FontId::new(size, FontFamily::Monospace),
            color,
            ..Default::default()
        },
    );
    ui.add(egui::Label::new(job).wrap());
}

pub fn card_frame(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(11))
        .inner_margin(Margin::symmetric(14, 12))
}

pub fn input_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(Margin::symmetric(12, 9))
}

/// Distinct solid primary action button (vibrant blue CTA).
pub fn primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(Color32::WHITE).strong())
        .fill(ACCENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(8))
        .min_size(Vec2::new(0.0, 30.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Borderless subtle action button (`Edit`, `Copy`, `Refresh`) — zero repetitive pill boxes!
pub fn ghost_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(12.0)
            .color(TEXT_SECONDARY),
    )
    .fill(Color32::TRANSPARENT)
    .stroke(Stroke::NONE)
    .corner_radius(CornerRadius::same(7))
    .min_size(Vec2::new(0.0, 26.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Subtle coral-red destructive button (`Remove`, `Delete`) — unmistakably distinct from normal buttons!
pub fn danger_ghost_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(RED))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(7))
        .min_size(Vec2::new(0.0, 26.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Tactile macOS / GNOME Libadwaita-style pill toggle switch.
pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired = Vec2::new(40.0, 22.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let anim = ui.ctx().animate_bool_responsive(resp.id, *on);
    let radius = rect.height() * 0.5;
    let track_bg = if *on {
        TEAL
    } else if resp.hovered() {
        BORDER_STRONG
    } else {
        BORDER_SUBTLE
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(radius as u8), track_bg);

    let thumb_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), anim);
    let thumb_center = egui::pos2(thumb_x, rect.center().y);
    let thumb_color = if *on { Color32::WHITE } else { TEXT_PRIMARY };
    ui.painter()
        .circle_filled(thumb_center, radius - 3.0, thumb_color);

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Clear, scannable Settings preference row with bold title, plain-English subtitle, and toggle switch.
pub fn setting_toggle_row(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    value: &mut bool,
) -> bool {
    let mut changed = false;
    let total_w = ui.available_width().max(180.0);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.set_width((total_w - 52.0).max(120.0));
            wrap_label(ui, RichText::new(title).size(13.0).strong().color(TEXT_PRIMARY));
            wrap_label(ui, RichText::new(subtitle).size(11.5).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if toggle_switch(ui, value).changed() {
                changed = true;
            }
        });
    });
    changed
}

/// Grooved segmented control (replaces loose floating pills for mutually exclusive choices).
pub fn segmented_bar<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    options: &[(T, &str)],
    selected: &mut T,
) -> bool {
    let mut changed = false;
    egui::Frame::new()
        .fill(BG_TRACK)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for &(val, label) in options {
                    let is_active = *selected == val;
                    let btn = egui::Button::new(
                        RichText::new(label)
                            .size(12.0)
                            .strong()
                            .color(if is_active { TEXT_PRIMARY } else { TEXT_MUTED }),
                    )
                    .fill(if is_active {
                        BG_CARD_HOVER
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(Stroke::NONE)
                    .corner_radius(CornerRadius::same(6))
                    .min_size(Vec2::new(0.0, 24.0));
                    if ui
                        .add(btn)
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                        && !is_active
                    {
                        *selected = val;
                        changed = true;
                    }
                }
            });
        });
    changed
}

/// Human-friendly CleanMyMac-style health meter with color-coded progress bar & plain-English status.
pub fn health_gauge(
    ui: &mut egui::Ui,
    title: &str,
    status_badge: &str,
    detail: &str,
    ratio: f32,
    color: Color32,
) {
    let w = ui.available_width().max(140.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(13.0).strong().color(TEXT_PRIMARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(status_badge).size(12.0).strong().color(color));
        });
    });
    ui.add_space(3.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 6.0), egui::Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(3), BG_TRACK);
    let filled_w = (rect.width() * ratio.clamp(0.02, 1.0)).max(6.0);
    let fill_rect = egui::Rect::from_min_size(rect.min, Vec2::new(filled_w, rect.height()));
    ui.painter()
        .rect_filled(fill_rect, CornerRadius::same(3), color);
    ui.add_space(2.0);
    wrap_label(ui, RichText::new(detail).size(11.5).color(TEXT_MUTED));
}

/// Interactive bento utility tile for the Home Workbench.
pub fn bento_tile(
    ui: &mut egui::Ui,
    width: f32,
    dot_color: Color32,
    title: &str,
    metric: &str,
    subtitle: &str,
) -> egui::Response {
    let desired = Vec2::new(width, 86.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let hovered = resp.hovered();
    let bg = if hovered { BG_CARD_HOVER } else { BG_CARD };
    let border = if hovered { ACCENT } else { BORDER_SUBTLE };

    ui.painter().rect(
        rect,
        CornerRadius::same(11),
        bg,
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );

    let inner = rect.shrink2(Vec2::new(13.0, 11.0));
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    child.horizontal(|ui| {
        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot_rect.center(), 3.8, dot_color);
        ui.label(RichText::new(title).size(12.5).strong().color(TEXT_SECONDARY));
    });
    child.add_space(4.0);
    child.label(
        RichText::new(metric)
            .size(15.0)
            .strong()
            .color(if hovered { ACCENT } else { TEXT_PRIMARY }),
    );
    child.label(RichText::new(subtitle).size(11.2).color(TEXT_MUTED));

    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Frameless text input whose translucent placeholder disappears immediately on focus.
pub fn clean_text_edit(
    ui: &mut egui::Ui,
    id_salt: &str,
    text: &mut String,
    placeholder: &str,
    multiline_rows: Option<usize>,
    password: bool,
) -> egui::Response {
    let id = ui.make_persistent_id(id_salt);
    let is_focused = ui.ctx().memory(|m| m.has_focus(id));
    let mut edit = if let Some(rows) = multiline_rows {
        egui::TextEdit::multiline(text).desired_rows(rows)
    } else {
        egui::TextEdit::singleline(text)
    }
    .id(id)
    .frame(false)
    .password(password)
    .desired_width(f32::INFINITY);

    if !is_focused {
        edit = edit.hint_text(RichText::new(placeholder).color(TEXT_PLACEHOLDER));
    }
    ui.add(edit)
}

pub fn command_box(
    ui: &mut egui::Ui,
    id_salt: &str,
    command: &str,
    danger: bool,
    copy_toast: &mut Option<String>,
) {
    let mut readonly = command.to_string();
    command_box_editable(ui, id_salt, &mut readonly, false, danger, copy_toast);
}

pub fn command_box_editable(
    ui: &mut egui::Ui,
    id_salt: &str,
    command: &mut String,
    editable: bool,
    danger: bool,
    copy_toast: &mut Option<String>,
) {
    let border = if danger { RED } else { BORDER_SUBTLE };
    egui::Frame::new()
        .fill(BG_TERMINAL)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let inner_w = (ui.available_width() - 4.0).max(100.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(if editable {
                        "TERMINAL · EDITABLE"
                    } else {
                        "TERMINAL"
                    })
                    .size(10.0)
                    .strong()
                    .color(if danger { RED } else { TEXT_MUTED }),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ghost_button(ui, "Copy").clicked() {
                        ui.ctx().copy_text(command.clone());
                        *copy_toast = Some("Copied command".into());
                    }
                });
            });
            ui.add_space(2.0);
            if editable {
                ui.add(
                    egui::TextEdit::multiline(command)
                        .id(ui.make_persistent_id(id_salt))
                        .frame(false)
                        .font(FontId::new(12.0, FontFamily::Monospace))
                        .text_color(if danger {
                            Color32::from_rgb(255, 210, 210)
                        } else {
                            Color32::from_rgb(176, 212, 255)
                        })
                        .desired_rows(1)
                        .desired_width(inner_w),
                );
            } else {
                let mut immutable_copy = command.clone();
                ui.add(
                    egui::TextEdit::multiline(&mut immutable_copy)
                        .id(ui.make_persistent_id(id_salt))
                        .frame(false)
                        .font(FontId::new(12.0, FontFamily::Monospace))
                        .text_color(if danger {
                            Color32::from_rgb(255, 210, 210)
                        } else {
                            Color32::from_rgb(176, 212, 255)
                        })
                        .desired_rows(1)
                        .desired_width(inner_w)
                        .interactive(true),
                );
            }
        });
}

/// Non-wrapping compact badge (never squishes vertically like "d\nn\nf"!).
pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.add(
                egui::Label::new(RichText::new(text).color(fg).size(11.0).strong())
                    .wrap_mode(egui::TextWrapMode::Extend),
            );
        });
}

pub fn header_pill(
    ui: &mut egui::Ui,
    label: &str,
    active: bool,
    fg: Color32,
    bg: Color32,
) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(11.5)
            .strong()
            .color(if active { fg } else { TEXT_SECONDARY }),
    )
    .fill(if active { bg } else { Color32::TRANSPARENT })
    .stroke(Stroke::new(
        1.0_f32,
        if active {
            Color32::TRANSPARENT
        } else {
            BORDER_SUBTLE
        },
    ))
    .corner_radius(CornerRadius::same(7))
    .min_size(Vec2::new(0.0, 25.0));
    ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub fn nav_tab(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let text = RichText::new(label)
        .size(12.8)
        .strong()
        .color(if selected {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        });
    let btn = egui::Button::new(text)
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 28.0));
    let resp = ui.add(btn).on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected {
        let rect = resp.rect;
        let y = rect.bottom() + 2.0;
        ui.painter().line_segment(
            [
                egui::pos2(rect.left() + 6.0, y),
                egui::pos2(rect.right() - 6.0, y),
            ],
            Stroke::new(2.0_f32, ACCENT),
        );
    }
    resp
}

pub fn kbd_hint(ui: &mut egui::Ui, key: &str) {
    egui::Frame::new()
        .fill(BG_TRACK)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(5, 1))
        .show(ui, |ui| {
            ui.label(
                RichText::new(key)
                    .monospace()
                    .size(10.0)
                    .color(TEXT_MUTED),
            );
        });
}
