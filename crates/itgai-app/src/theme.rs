use egui::{
    Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, RichText, Stroke,
    TextStyle, Vec2, Visuals,
};
use std::sync::Arc;

pub const BG_CANVAS: Color32 = Color32::from_rgb(11, 13, 18);
pub const BG_SURFACE: Color32 = Color32::from_rgb(17, 20, 28);
pub const BG_CARD: Color32 = Color32::from_rgb(23, 27, 38);
pub const BG_USER_BUBBLE: Color32 = Color32::from_rgb(33, 41, 66);
pub const BG_INPUT: Color32 = Color32::from_rgb(20, 24, 34);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(36, 42, 58);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(240, 242, 248);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(142, 151, 173);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(104, 113, 135);
pub const TEXT_PLACEHOLDER: Color32 = Color32::from_rgba_premultiplied(120, 130, 155, 110);
pub const ACCENT: Color32 = Color32::from_rgb(118, 136, 255);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(33, 40, 72);
pub const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const GREEN_SOFT: Color32 = Color32::from_rgb(18, 52, 42);
pub const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
pub const AMBER_SOFT: Color32 = Color32::from_rgb(58, 45, 18);
pub const RED: Color32 = Color32::from_rgb(248, 113, 113);
pub const RED_SOFT: Color32 = Color32::from_rgb(66, 24, 28);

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

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(32, 38, 54);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(32, 38, 54);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = ACCENT_SOFT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.wrap_mode = Some(egui::TextWrapMode::Wrap);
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

pub fn card_frame(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(14, 12))
}

/// Renders a distinct, selectable, copyable terminal-command box in monospace font
/// that never overflows or stretches the window width.
pub fn command_box(
    ui: &mut egui::Ui,
    id_salt: &str,
    command: &str,
    danger: bool,
    copy_toast: &mut Option<String>,
) {
    let border = if danger { RED } else { BORDER_SUBTLE };
    egui::Frame::new()
        .fill(Color32::from_rgb(10, 12, 18))
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(10, 8))
        .show(ui, |ui| {
            let max_w = ui.available_width().max(100.0);
            ui.set_max_width(max_w);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("TERMINAL")
                        .size(10.0)
                        .strong()
                        .color(if danger { RED } else { TEXT_MUTED }),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Copy")
                                    .size(10.5)
                                    .color(ACCENT),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE),
                        )
                        .clicked()
                    {
                        ui.ctx().copy_text(command.to_string());
                        *copy_toast = Some("Copied command".into());
                    }
                });
            });
            ui.add_space(2.0);
            let mut readonly = command.to_string();
            ui.add(
                egui::TextEdit::multiline(&mut readonly)
                    .id(ui.make_persistent_id(id_salt))
                    .frame(false)
                    .font(FontId::new(12.0, FontFamily::Monospace))
                    .text_color(if danger {
                        Color32::from_rgb(255, 210, 210)
                    } else {
                        Color32::from_rgb(186, 206, 255)
                    })
                    .desired_rows(1)
                    .desired_width(f32::INFINITY)
                    .interactive(true),
            );
        });
}

pub fn input_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 9))
}

/// Renders a frameless single-line or multi-line text input whose translucent placeholder
/// disappears the moment the cursor starts blinking inside it.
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

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 3))
        .show(ui, |ui| {
            ui.label(RichText::new(text).color(fg).size(11.0).strong());
        });
}

pub fn header_pill(ui: &mut egui::Ui, label: &str, active: bool, fg: Color32, bg: Color32) -> egui::Response {
    let btn = egui::Button::new(
        RichText::new(label)
            .size(11.5)
            .strong()
            .color(if active { fg } else { TEXT_SECONDARY }),
    )
    .fill(if active { bg } else { Color32::TRANSPARENT })
    .stroke(Stroke::new(
        1.0_f32,
        if active { Color32::TRANSPARENT } else { BORDER_SUBTLE },
    ))
    .corner_radius(CornerRadius::same(7))
    .min_size(Vec2::new(0.0, 26.0));
    ui.add(btn)
}

pub fn stat_chip(ui: &mut egui::Ui, label: &str, value: &str, warn: bool) {
    egui::Frame::new()
        .fill(if warn { AMBER_SOFT } else { BG_CARD })
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.label(RichText::new(label).size(11.0).color(TEXT_MUTED));
                ui.label(
                    RichText::new(value)
                        .size(11.5)
                        .strong()
                        .color(if warn { AMBER } else { TEXT_PRIMARY }),
                );
            });
        });
}

pub fn nav_tab(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let text = RichText::new(label)
        .size(13.0)
        .strong()
        .color(if selected { TEXT_PRIMARY } else { TEXT_SECONDARY });
    let btn = egui::Button::new(text)
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(0.0, 28.0));
    let resp = ui.add(btn);
    if selected {
        let rect = resp.rect;
        let y = rect.bottom() + 2.0;
        ui.painter().line_segment(
            [egui::pos2(rect.left() + 6.0, y), egui::pos2(rect.right() - 6.0, y)],
            Stroke::new(2.0_f32, ACCENT),
        );
    }
    resp
}
