use egui::{Color32, CornerRadius, Margin, Stroke, Visuals};

pub const BG_CANVAS: Color32 = Color32::from_rgb(13, 16, 23);
pub const BG_SURFACE: Color32 = Color32::from_rgb(20, 24, 34);
pub const BG_CARD: Color32 = Color32::from_rgb(26, 31, 45);
pub const BG_CARD_USER: Color32 = Color32::from_rgb(38, 46, 74);
pub const BG_INPUT: Color32 = Color32::from_rgb(18, 22, 31);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 52, 72);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 240, 248);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(156, 166, 188);
pub const ACCENT: Color32 = Color32::from_rgb(112, 134, 255);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(38, 47, 82);
pub const GREEN: Color32 = Color32::from_rgb(52, 211, 153);
pub const GREEN_SOFT: Color32 = Color32::from_rgb(18, 56, 45);
pub const AMBER: Color32 = Color32::from_rgb(251, 191, 36);
pub const AMBER_SOFT: Color32 = Color32::from_rgb(66, 51, 18);
pub const RED: Color32 = Color32::from_rgb(248, 113, 113);
pub const RED_SOFT: Color32 = Color32::from_rgb(72, 26, 30);

pub fn apply_theme(ctx: &egui::Context) {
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

    visuals.widgets.hovered.bg_fill = Color32::from_rgb(36, 43, 62);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(36, 43, 62);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = ACCENT_SOFT;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 8.0);
    style.spacing.button_padding = egui::vec2(10.0, 6.0);
    style.spacing.window_margin = Margin::same(10);
    ctx.set_style(style);
}

pub fn card_frame(fill: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::same(10))
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.0).strong());
        });
}
