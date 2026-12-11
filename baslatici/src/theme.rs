use eframe::egui::{self, Color32, FontId, RichText, Stroke};

pub(crate) const APP_NAME: &str = "Khyzro Launcher";
pub(crate) const BG: Color32 = Color32::from_rgb(15, 11, 24);
pub(crate) const RAIL: Color32 = Color32::from_rgb(22, 15, 34);
pub(crate) const SURFACE: Color32 = Color32::from_rgb(31, 21, 46);
pub(crate) const BORDER: Color32 = Color32::from_rgb(65, 43, 86);
pub(crate) const INK: Color32 = Color32::from_rgb(248, 241, 255);
pub(crate) const MUTED: Color32 = Color32::from_rgb(189, 169, 209);
pub(crate) const PINK: Color32 = Color32::from_rgb(255, 136, 202);
pub(crate) const LILAC: Color32 = Color32::from_rgb(200, 167, 255);
pub(crate) const MINT: Color32 = Color32::from_rgb(136, 226, 195);
pub(crate) const AMBER: Color32 = Color32::from_rgb(255, 200, 143);

#[cfg(khyzro_window_icon)]
pub(crate) fn app_icon() -> egui::IconData {
    let icon = image::load_from_memory(include_bytes!("../assets/khyzro.png"))
        .expect("embedded Khyzro icon must be a valid PNG")
        .to_rgba8();
    let (width, height) = icon.dimensions();
    egui::IconData {
        rgba: icon.into_raw(),
        width,
        height,
    }
}

#[cfg(not(khyzro_window_icon))]
pub(crate) fn app_icon() -> egui::IconData {
    const SIZE: u32 = 32;
    let mut rgba = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let stem = (8..=11).contains(&x) && (7..=24).contains(&y);
            let diagonals = (11..=23).contains(&x) && (7..=24).contains(&y)
                && ((x as i32 - 11) - (y as i32 - 16).abs()).abs() <= 1;
            let color = if stem || diagonals { PINK } else { BG };
            rgba.extend_from_slice(&color.to_array());
        }
    }
    egui::IconData { rgba, width: SIZE, height: SIZE }
}

pub(crate) fn install(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let mut look = egui::Visuals::dark();
    look.override_text_color = Some(INK);
    look.weak_text_color = Some(MUTED);
    look.panel_fill = BG;
    look.window_fill = SURFACE;
    look.faint_bg_color = RAIL;
    look.extreme_bg_color = BG;
    look.selection.bg_fill = Color32::from_rgb(100, 56, 132);
    look.selection.stroke = Stroke::new(1.0, LILAC);
    look.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    for (widget, fill, outline) in [
        (
            &mut look.widgets.inactive,
            Color32::from_rgb(43, 29, 62),
            BORDER,
        ),
        (
            &mut look.widgets.hovered,
            Color32::from_rgb(66, 39, 93),
            LILAC,
        ),
        (
            &mut look.widgets.active,
            Color32::from_rgb(85, 44, 111),
            PINK,
        ),
        (&mut look.widgets.open, Color32::from_rgb(55, 33, 78), LILAC),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0, outline);
        widget.fg_stroke = Stroke::new(1.0, INK);
        widget.corner_radius = egui::CornerRadius::same(8);
    }
    ctx.set_visuals(look);
    ctx.style_mut(|style| {
        style.spacing.item_spacing = egui::vec2(10.0, 8.0);
        style.spacing.button_padding = egui::vec2(12.0, 6.0);
        style.spacing.interact_size.y = 30.0;
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(15.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(13.0));
        style
            .text_styles
            .insert(egui::TextStyle::Heading, FontId::proportional(22.0));
    });
    #[cfg(khyzro_hero_art)]
    {
        let art = image::load_from_memory(include_bytes!("../assets/coast.jpg"))
            .ok()?
            .to_rgba8();
        let size = [art.width() as usize, art.height() as usize];
        Some(ctx.load_texture(
            "coast",
            egui::ColorImage::from_rgba_unmultiplied(size, art.as_raw()),
            egui::TextureOptions::LINEAR,
        ))
    }
    #[cfg(not(khyzro_hero_art))]
    {
        None
    }
}

pub(crate) fn panel(fill: Color32, horizontal: i8, vertical: i8) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .inner_margin(egui::Margin::symmetric(horizontal, vertical))
}

pub(crate) fn card() -> egui::Frame {
    panel(SURFACE, 17, 15)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(12)
}

pub(crate) fn title(ui: &mut egui::Ui, title: &str, description: &str) {
    ui.label(RichText::new(title).size(30.0).strong());
    if !description.is_empty() {
        ui.label(RichText::new(description).color(MUTED));
    }
    ui.add_space(8.0);
}

pub(crate) fn button(label: &str, accent: bool) -> egui::Button<'_> {
    let button =
        egui::Button::new(
            RichText::new(label)
                .strong()
                .color(if accent { BG } else { INK }),
        )
        .corner_radius(9)
        .min_size(egui::vec2(0.0, 35.0));
    if accent {
        button.fill(PINK).stroke(Stroke::new(1.0, PINK))
    } else {
        button
    }
}

pub(crate) fn navigation(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), egui::Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            selected,
            label,
        )
    });
    if selected || response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, 8, if selected { SURFACE } else { BG });
    }
    if selected || response.has_focus() {
        let mark = egui::Rect::from_center_size(
            egui::pos2(rect.left() + 4.0, rect.center().y),
            egui::vec2(3.0, 20.0),
        );
        ui.painter().rect_filled(mark, 2, PINK);
    }
    ui.painter().text(
        egui::pos2(rect.left() + 15.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(15.0),
        if selected { INK } else { MUTED },
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(crate) fn hero(ui: &mut egui::Ui, art: Option<&egui::TextureHandle>) {
    let height = (ui.available_width() * 0.28).clamp(205.0, 265.0);
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::hover(),
    );
    let paint = ui.painter();
    paint.rect_filled(rect, 0, SURFACE);
    if let Some(art) = art {
        let ratio = rect.width() / rect.height() / (art.size_vec2().x / art.size_vec2().y);
        let uv = if ratio < 1.0 {
            let left = (1.0 - ratio) * 0.72;
            egui::Rect::from_min_max(egui::pos2(left, 0.0), egui::pos2(left + ratio, 1.0))
        } else {
            let top = (1.0 - 1.0 / ratio) * 0.63;
            egui::Rect::from_min_max(egui::pos2(0.0, top), egui::pos2(1.0, top + 1.0 / ratio))
        };
        paint.image(art.id(), rect, uv, Color32::WHITE);
    }
    paint.rect_stroke(rect, 0, Stroke::new(1.0, BORDER), egui::StrokeKind::Inside);
    let left = rect.left() + 26.0;
    let center = rect.center().y;
    paint.text(
        egui::pos2(left, center - 13.0),
        egui::Align2::LEFT_CENTER,
        APP_NAME,
        FontId::proportional(44.0),
        INK,
    );
    paint.rect_filled(
        egui::Rect::from_min_size(egui::pos2(left + 3.0, center + 40.0), egui::vec2(48.0, 3.0)),
        2,
        PINK,
    );
}
