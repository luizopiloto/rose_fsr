//! Visual do rose_calc (que segue o próprio jogo): fundo violeta do espaço
//! entre os planetas, painel de pergaminho com borda dourada, o rosa e o
//! dourado do ROSE; Fredoka nos títulos e Barlow no texto.

use crate::i18n::Lang;
use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Pos2,
    RichText, Shadow, Stroke, TextStyle, Vec2, epaint::Mesh,
};
use std::sync::Arc;

// Fundo: o espaço entre os sete planetas.
pub const VOID: Color32 = Color32::from_rgb(0x19, 0x10, 0x33);
// Painéis do jogo: pergaminho com acabamento dourado.
pub const PARCHMENT: Color32 = Color32::from_rgb(0xf8, 0xec, 0xd6);
pub const PARCHMENT_DIM: Color32 = Color32::from_rgb(0xec, 0xe0, 0xc6);
pub const FIELD: Color32 = Color32::from_rgb(0xff, 0xfa, 0xf0);
pub const FIELD_EDGE: Color32 = Color32::from_rgb(0xcd, 0xb8, 0x8f);
pub const RULE: Color32 = Color32::from_rgb(0xd3, 0xc0, 0x9a);
pub const INK: Color32 = Color32::from_rgb(0x2a, 0x1c, 0x4d);
pub const INK_SOFT: Color32 = Color32::from_rgb(0x7c, 0x6a, 0x4e);
// O rosa do ROSE, o dourado da moeda.
pub const ROSE: Color32 = Color32::from_rgb(0xff, 0x5b, 0x87);
pub const ROSE_DEEP: Color32 = Color32::from_rgb(0xb3, 0x3a, 0x5c);
pub const SUN: Color32 = Color32::from_rgb(0xff, 0xc4, 0x4d);
pub const OK: Color32 = Color32::from_rgb(0x3f, 0x9a, 0x52);
pub const ON_VOID_SOFT: Color32 = Color32::from_rgb(0xa4, 0x93, 0xc6);

const R_PANEL: u8 = 20;
const R_CONTROL: u8 = 10;

fn display() -> FontFamily {
    FontFamily::Name("display".into())
}

fn label_family() -> FontFamily {
    FontFamily::Name("label".into())
}

fn strong_family() -> FontFamily {
    FontFamily::Name("strong".into())
}

/// Fredoka 600 (títulos e números).
pub fn title(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .family(display())
        .size(size)
        .color(color)
}

/// Rótulo de campo: Fredoka 500, tinta.
pub fn label(text: impl Into<String>) -> RichText {
    RichText::new(text)
        .family(label_family())
        .size(16.0)
        .color(INK)
}

/// Barlow 600.
pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).family(strong_family())
}

/// Nota pequena sob um campo.
pub fn note(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).color(INK_SOFT)
}

/// Fontes da interface. O latino vem do Barlow/Fredoka; cirílico, japonês e
/// chinês, dos subconjuntos Noto (tools/subset_fonts.py). Em japonês a face
/// JP vem antes da SC (e o contrário nos outros idiomas): vários ideogramas
/// têm forma própria em cada um, e o seletor mostra os dois nomes sempre.
pub fn set_fonts(ctx: &egui::Context, lang: Lang) {
    let mut fonts = FontDefinitions::default();
    let faces: [(&str, &'static [u8]); 10] = [
        ("barlow", include_bytes!("../assets/fonts/barlow-400.ttf")),
        (
            "barlow-600",
            include_bytes!("../assets/fonts/barlow-600.ttf"),
        ),
        (
            "fredoka-500",
            include_bytes!("../assets/fonts/fredoka-500.ttf"),
        ),
        (
            "fredoka-600",
            include_bytes!("../assets/fonts/fredoka-600.ttf"),
        ),
        (
            "cyr-400",
            include_bytes!("../assets/fonts/noto-sans-cyr-400.ttf"),
        ),
        (
            "cyr-700",
            include_bytes!("../assets/fonts/noto-sans-cyr-700.ttf"),
        ),
        (
            "jp-400",
            include_bytes!("../assets/fonts/noto-cjk-jp-400.otf"),
        ),
        (
            "jp-700",
            include_bytes!("../assets/fonts/noto-cjk-jp-700.otf"),
        ),
        (
            "sc-400",
            include_bytes!("../assets/fonts/noto-cjk-sc-400.otf"),
        ),
        (
            "sc-700",
            include_bytes!("../assets/fonts/noto-cjk-sc-700.otf"),
        ),
    ];
    for (name, bytes) in faces {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    let (cjk1, cjk2) = if lang == Lang::Ja {
        ("jp", "sc")
    } else {
        ("sc", "jp")
    };
    // As fontes padrão do egui ficam no fim, para símbolos que as nossas não têm.
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let chain = |latin: &str, weight: &str| {
        let mut v = vec![
            latin.to_owned(),
            format!("cyr-{weight}"),
            format!("{cjk1}-{weight}"),
            format!("{cjk2}-{weight}"),
        ];
        v.extend(fallback.iter().cloned());
        v
    };
    fonts
        .families
        .insert(FontFamily::Proportional, chain("barlow", "400"));
    fonts
        .families
        .insert(display(), chain("fredoka-600", "700"));
    fonts
        .families
        .insert(label_family(), chain("fredoka-500", "700"));
    fonts
        .families
        .insert(strong_family(), chain("barlow-600", "700"));
    ctx.set_fonts(fonts);
}

pub fn install(ctx: &egui::Context, lang: Lang) {
    set_fonts(ctx, lang);

    let mut style = (*ctx.global_style()).clone();
    style.text_styles = [
        (TextStyle::Small, FontId::proportional(13.0)),
        (TextStyle::Body, FontId::proportional(15.0)),
        (TextStyle::Button, FontId::proportional(15.0)),
        (TextStyle::Heading, FontId::new(24.0, display())),
        (TextStyle::Monospace, FontId::monospace(14.0)),
    ]
    .into();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(12.0, 6.0);
    style.spacing.interact_size.y = 30.0;

    // Controles para o pergaminho (onde ficam todos): campo creme com borda
    // dourada clara, rosa no foco/hover.
    let v = &mut style.visuals;
    v.dark_mode = false;
    v.panel_fill = VOID;
    v.window_fill = PARCHMENT;
    v.window_stroke = Stroke::new(1.5, SUN);
    v.window_corner_radius = CornerRadius::same(R_CONTROL);
    v.menu_corner_radius = CornerRadius::same(R_CONTROL);
    v.popup_shadow = Shadow {
        offset: [3, 3],
        blur: 0,
        spread: 0,
        color: ROSE_DEEP,
    };
    v.extreme_bg_color = FIELD;
    v.text_edit_bg_color = Some(FIELD);
    v.faint_bg_color = PARCHMENT_DIM;
    v.hyperlink_color = ROSE_DEEP;
    v.warn_fg_color = ROSE_DEEP;
    v.selection.bg_fill = ROSE_DEEP;
    v.selection.stroke = Stroke::new(1.5, PARCHMENT);
    v.text_cursor.stroke = Stroke::new(2.0, INK);
    let w = &mut v.widgets;
    w.noninteractive.fg_stroke = Stroke::new(1.0, INK);
    w.noninteractive.bg_stroke = Stroke::new(1.0, RULE);
    w.noninteractive.corner_radius = CornerRadius::same(R_CONTROL);
    for (s, edge, fg) in [
        (&mut w.inactive, FIELD_EDGE, INK),
        (&mut w.hovered, ROSE, INK),
        (&mut w.active, ROSE_DEEP, ROSE_DEEP),
        (&mut w.open, ROSE, INK),
    ] {
        s.bg_fill = FIELD;
        s.weak_bg_fill = FIELD;
        s.bg_stroke = Stroke::new(1.5, edge);
        s.fg_stroke = Stroke::new(1.5, fg);
        s.corner_radius = CornerRadius::same(R_CONTROL);
        s.expansion = 0.0;
    }
    ctx.set_global_style(style);
}

/// Pinta o fundo: violeta com dois brilhos suaves no alto (como no rose_calc).
pub fn paint_background(ui: &egui::Ui) {
    let rect = ui.max_rect();
    let p = ui.painter();
    p.rect_filled(rect, 0.0, VOID);
    let glow = |c: Pos2, r: Vec2, color: Color32| {
        let mut m = Mesh::default();
        m.colored_vertex(c, color);
        const N: u32 = 48;
        for k in 0..=N {
            let a = k as f32 / N as f32 * std::f32::consts::TAU;
            m.colored_vertex(
                c + Vec2::new(a.cos() * r.x, a.sin() * r.y),
                Color32::TRANSPARENT,
            );
        }
        for k in 1..=N {
            m.add_triangle(0, k, k + 1);
        }
        p.add(egui::Shape::mesh(m));
    };
    let (w, h) = (rect.width(), rect.height());
    glow(
        rect.left_top() + Vec2::new(0.12 * w, -0.08 * h),
        Vec2::new(0.9 * w, 0.6 * h),
        Color32::from_rgb(0x2c, 0x1a, 0x5c),
    );
    glow(
        rect.left_top() + Vec2::new(0.96 * w, 0.04 * h),
        Vec2::new(0.75 * w, 0.5 * h),
        Color32::from_rgb(0x3a, 0x17, 0x46),
    );
}

/// O painel de pergaminho: borda dourada e sombra rosa dura.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(PARCHMENT)
        .stroke(Stroke::new(2.0, SUN))
        .corner_radius(CornerRadius::same(R_PANEL))
        .inner_margin(Margin::same(22))
        .shadow(Shadow {
            offset: [5, 5],
            blur: 0,
            spread: 0,
            color: ROSE_DEEP,
        })
}

/// Linha tracejada entre seções do painel.
pub fn rule(ui: &mut egui::Ui) {
    ui.add_space(10.0);
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().extend(egui::Shape::dashed_line(
        &[rect.left_center(), rect.right_center()],
        Stroke::new(1.0, RULE),
        4.0,
        3.0,
    ));
    ui.add_space(10.0);
}

/// Opção em "ficha" (como as metas do rose_calc): marcada = rosa escuro.
pub fn chip(ui: &mut egui::Ui, selected: bool, text: &str) -> egui::Response {
    let (fill, edge, fg) = if selected {
        (ROSE_DEEP, ROSE_DEEP, PARCHMENT)
    } else {
        (FIELD, FIELD_EDGE, INK)
    };
    let r = ui.add(
        egui::Button::new(title(text, 17.0, fg))
            .fill(fill)
            .stroke(Stroke::new(1.5, edge))
            .corner_radius(CornerRadius::same(8))
            .min_size(Vec2::new(64.0, 34.0)),
    );
    if r.hovered() && !selected {
        ui.painter().rect_stroke(
            r.rect,
            CornerRadius::same(8),
            Stroke::new(1.5, ROSE),
            egui::StrokeKind::Inside,
        );
    }
    r
}

/// Botão principal: rosa do ROSE com borda dourada.
pub fn primary(ui: &mut egui::Ui, enabled: bool, text: &str) -> egui::Response {
    let hovered_id = egui::Id::unique("primary-hover");
    let hot = ui
        .ctx()
        .data(|d| d.get_temp::<bool>(hovered_id).unwrap_or(false));
    let r = ui.add_enabled(
        enabled,
        egui::Button::new(title(text, 20.0, PARCHMENT))
            .fill(if hot && enabled { ROSE_DEEP } else { ROSE })
            .stroke(Stroke::new(2.0, SUN))
            .corner_radius(CornerRadius::same(R_CONTROL))
            .min_size(Vec2::new(180.0, 46.0)),
    );
    let now = r.hovered();
    if now != hot {
        ui.ctx().data_mut(|d| d.insert_temp(hovered_id, now));
        ui.ctx().request_repaint();
    }
    r
}

/// Botão secundário tracejado (como o "reset" do rose_calc), sobre o fundo.
pub fn secondary(ui: &mut egui::Ui, text: &str) -> egui::Response {
    ui.add(
        egui::Button::new(title(text, 15.0, PARCHMENT_DIM))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.5, ON_VOID_SOFT))
            .corner_radius(CornerRadius::same(R_CONTROL))
            .min_size(Vec2::new(90.0, 46.0)),
    )
}
