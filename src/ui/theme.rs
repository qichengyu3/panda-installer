use crate::model::InstallerKind;
use eframe::egui::{self, Color32, CornerRadius, RichText, Shadow, Stroke, Vec2};
use std::time::Duration;

// 极简纯白双色设计系统（主色调统一为：浅蓝色 + 浅红色）
pub(super) const UI_WHITE: Color32 = Color32::from_rgb(255, 255, 255); // 纯白主画布 #FFFFFF
pub(super) const UI_SURFACE_SUBTLE: Color32 = Color32::from_rgb(247, 248, 252); // 极轻悬停灰 #F7F8FC
pub(super) const UI_SELECTED_BG: Color32 = Color32::from_rgb(241, 247, 255); // 勾选行柔和浅蓝底 #F1F7FF
pub(super) const UI_BORDER: Color32 = Color32::from_rgb(228, 231, 240); // 极细描边 #E4E7F0
pub(super) const UI_TRACK: Color32 = Color32::from_rgb(232, 235, 244); // 进度条底轨 #E8EBF4
pub(super) const UI_INK: Color32 = Color32::from_rgb(29, 32, 42); // #1D202A 主标题与深墨字
pub(super) const UI_SLATE: Color32 = Color32::from_rgb(78, 84, 98); // #4E5462 次级正文
pub(super) const UI_MUTED: Color32 = Color32::from_rgb(112, 120, 138); // #70788A 清晰柔和的次级说明文字
pub(super) const UI_ACTIVE_ROW_BG: Color32 = Color32::from_rgb(239, 246, 255); // #EFF6FF 运行中行卡清爽浅蓝底
pub(super) const UI_BLUE: Color32 = Color32::from_rgb(96, 165, 250); // #60A5FA 清爽浅蓝色主色
pub(super) const UI_BLUE_HOVER: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6 浅蓝悬停加深
pub(super) const UI_BLUE_SOFT: Color32 = Color32::from_rgb(236, 244, 255); // #ECF4FF 浅蓝徽章底
pub(super) const UI_BLUE_TEXT: Color32 = Color32::from_rgb(59, 130, 246); // #3B82F6 浅蓝徽章文字
pub(super) const UI_CORAL: Color32 = Color32::from_rgb(248, 113, 128); // #F87180 柔和浅红色强调
pub(super) const UI_CORAL_HOVER: Color32 = Color32::from_rgb(239, 86, 104); // #EF5668 浅红悬停加深
pub(super) const UI_CORAL_SOFT: Color32 = Color32::from_rgb(255, 240, 242); // #FFF0F2 浅红徽章底
pub(super) const UI_CORAL_TEXT: Color32 = Color32::from_rgb(225, 76, 94); // #E14C5E 浅红徽章文字
pub(super) const UI_CORAL_BORDER: Color32 = Color32::from_rgb(253, 207, 212); // #FDCFD4 浅红细描边

pub(super) fn royal_blue_shadow() -> Shadow {
    Shadow {
        offset: [0, 7],
        blur: 18,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(96, 165, 250, 86),
    }
}

pub(super) fn soft_red_shadow() -> Shadow {
    Shadow {
        offset: [0, 6],
        blur: 16,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(248, 113, 128, 86),
    }
}

pub(super) fn dock_upward_shadow() -> Shadow {
    Shadow {
        offset: [0, -4],
        blur: 22,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(52, 52, 96, 14),
    }
}

/// 右上角醒目「本地软件提取」独立胶囊按钮（柔和浅红色 + 柔光投影，与浅蓝主按钮形成双色和谐配对）
pub(super) fn top_extract_action_btn(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let text = format!("⬆ {}", label);
    let galley = ui
        .painter()
        .layout_no_wrap(text.clone(), font.clone(), UI_WHITE);
    let desired = Vec2::new(galley.size().x + 28.0, 32.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());

    let fill = if active || resp.hovered() {
        UI_CORAL_HOVER
    } else {
        UI_CORAL
    };

    ui.painter()
        .add(soft_red_shadow().as_shape(rect, CornerRadius::same(99)));
    ui.painter()
        .rect_filled(rect, CornerRadius::same(99), fill);
    if active {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(99),
            Stroke::new(1.5_f32, UI_CORAL_SOFT),
            egui::StrokeKind::Inside,
        );
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        UI_WHITE,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 顶部分类标签（激活态对齐原版 #3C7BF6 皇室蓝 + 蓝光浮起阴影）
pub(super) fn top_cat_pill(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.5);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), UI_WHITE);
    let desired = Vec2::new(galley.size().x + 24.0, 29.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if active {
        ui.painter()
            .add(royal_blue_shadow().as_shape(rect, CornerRadius::same(6)));
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_BLUE);
    } else if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_SURFACE_SUBTLE);
    }
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        font,
        if active { UI_WHITE } else { UI_SLATE },
    );
    resp
}

/// 顶部紧凑圆点开关（皇室蓝点 + 清晰文字，无杂乱边框）
pub(super) fn inline_dot_toggle(ui: &mut egui::Ui, label: &str, on: bool) -> egui::Response {
    let font = egui::FontId::proportional(12.0);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), UI_INK);
    let desired = Vec2::new(galley.size().x + 26.0, 26.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(6), UI_SURFACE_SUBTLE);
    }
    let dot_col = if on {
        UI_BLUE
    } else {
        Color32::from_rgb(203, 213, 225)
    };
    ui.painter()
        .circle_filled(egui::pos2(rect.min.x + 10.0, rect.center().y), 3.5, dot_col);
    ui.painter().text(
        egui::pos2(rect.min.x + 20.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        font,
        if on { UI_INK } else { UI_MUTED },
    );
    resp
}

pub(super) fn top_soft_action(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(11.5).strong().color(UI_BLUE_TEXT))
        .fill(UI_BLUE_SOFT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(99));
    ui.add(btn)
}

pub(super) fn subtle_text_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.0).color(UI_SLATE))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6));
    ui.add(btn)
}

pub(super) fn subtle_border_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).color(UI_INK))
        .fill(UI_WHITE)
        .stroke(Stroke::new(1.0_f32, UI_BORDER))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(80.0, 34.0));
    ui.add(btn)
}

/// 浅蓝色柔和浮起主按钮
pub(super) fn royal_primary_btn(ui: &mut egui::Ui, label: &str, enabled: bool) -> egui::Response {
    let desired = Vec2::new(146.0, 36.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);
    if enabled {
        ui.painter()
            .add(royal_blue_shadow().as_shape(rect, CornerRadius::same(99)));
        let bg = if resp.hovered() {
            UI_BLUE_HOVER
        } else {
            UI_BLUE
        };
        ui.painter()
            .rect_filled(rect, CornerRadius::same(99), bg);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            UI_WHITE,
        );
    } else {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(99), UI_TRACK);
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(13.0),
            UI_MUTED,
        );
    }
    resp
}

pub(super) fn danger_btn(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let btn = egui::Button::new(RichText::new(label).size(12.5).strong().color(UI_CORAL_TEXT))
        .fill(UI_CORAL_SOFT)
        .stroke(Stroke::new(1.0_f32, UI_CORAL_BORDER))
        .corner_radius(CornerRadius::same(99))
        .min_size(Vec2::new(82.0, 34.0));
    ui.add(btn)
}

pub(super) fn kind_thumb_badge(ui: &mut egui::Ui, kind: &InstallerKind, is_active: bool) {
    let (code, bg, fg) = if is_active {
        let label = match kind {
            InstallerKind::ZipPortable => "ZIP",
            InstallerKind::Msi => "MSI",
            _ => "EXE",
        };
        (label, UI_BLUE, UI_WHITE)
    } else {
        match kind {
            InstallerKind::ZipPortable => ("ZIP", UI_BLUE_SOFT, UI_BLUE_TEXT),
            InstallerKind::Msi => ("MSI", UI_BLUE_SOFT, UI_BLUE_TEXT),
            _ if kind.is_auto_silent() => ("EXE", UI_BLUE_SOFT, UI_BLUE_TEXT),
            _ => ("EXE", UI_CORAL_SOFT, UI_CORAL_TEXT),
        }
    };
    mini_thumb(ui, code, bg, fg);
}

pub(super) fn mini_thumb(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(36.0, 24.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(10.5),
        fg,
    );
}

/// 固定 22px 精致胶囊状态标签（直接绘制，绝不会被多行列表的交叉轴高度拉伸成臃肿大气泡）
pub(super) fn soft_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) -> egui::Response {
    let font = egui::FontId::proportional(11.0);
    let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), fg);
    let desired = Vec2::new((galley.size().x + 18.0).max(46.0), 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        fg,
    );
    resp
}

/// 固定 22px 浅红描边行内小操作胶囊按钮（用于运行中单行精准「跳过」）
pub(super) fn inline_coral_pill_btn(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let font = egui::FontId::proportional(11.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font.clone(), UI_CORAL_TEXT);
    let desired = Vec2::new((galley.size().x + 18.0).max(46.0), 22.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    let (bg, fg, stroke_col) = if resp.hovered() {
        (UI_CORAL, UI_WHITE, UI_CORAL)
    } else {
        (UI_CORAL_SOFT, UI_CORAL_TEXT, UI_CORAL_BORDER)
    };
    ui.painter().rect_filled(rect, CornerRadius::same(99), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(99),
        Stroke::new(1.0_f32, stroke_col),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        font,
        fg,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 极简音乐播放器风格时间轴进度条（细轨 + 皇室蓝填充 + 圆形指示点 + 清晰进度文字）
pub(super) fn player_progress_bar(
    ui: &mut egui::Ui,
    progress: f32,
    width: f32,
    text: &str,
    active: bool,
) {
    let desired = Vec2::new(width.max(130.0), 32.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();

    // 上方简洁进度文案
    painter.text(
        egui::pos2(rect.min.x, rect.min.y + 7.0),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(11.5),
        if active { UI_INK } else { UI_SLATE },
    );

    let clamped = progress.clamp(0.0, 1.0);
    if active || clamped > 0.0 {
        painter.text(
            egui::pos2(rect.max.x, rect.min.y + 7.0),
            egui::Align2::RIGHT_CENTER,
            format!("{}%", (clamped * 100.0).round() as i32),
            egui::FontId::monospace(11.0),
            UI_BLUE,
        );
    }

    // 下方极细时间轴轨道（对齐 .bar 3px 优雅细线）
    let track_y = rect.max.y - 8.0;
    let track_rect = egui::Rect::from_min_max(
        egui::pos2(rect.min.x, track_y - 1.5),
        egui::pos2(rect.max.x, track_y + 1.5),
    );
    painter.rect_filled(track_rect, CornerRadius::same(99), UI_TRACK);

    if clamped > 0.005 {
        let fill_x = rect.min.x + rect.width() * clamped;
        let fill_rect = egui::Rect::from_min_max(
            egui::pos2(rect.min.x, track_y - 1.5),
            egui::pos2(fill_x, track_y + 1.5),
        );
        painter.rect_filled(fill_rect, CornerRadius::same(99), UI_BLUE);

        if active {
            ui.ctx().request_repaint_after(Duration::from_millis(33));
            let t = ui.ctx().input(|i| i.time) as f32;
            let pulse = (t * 4.0).sin() * 0.5 + 0.5;
            painter.circle_filled(
                egui::pos2(fill_x, track_y),
                6.5 + pulse * 2.5,
                Color32::from_rgba_unmultiplied(60, 123, 246, 54),
            );
        }
        painter.circle_filled(egui::pos2(fill_x, track_y), 4.0, UI_BLUE);
        painter.circle_filled(egui::pos2(fill_x, track_y), 1.8, UI_WHITE);
    }
}

pub(super) fn setup_chinese_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyh.ttf",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];

    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts.font_data.insert(
                "win_cn".to_owned(),
                egui::FontData::from_owned(bytes).into(),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "win_cn".to_owned());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "win_cn".to_owned());
            break;
        }
    }

    ctx.set_fonts(fonts);
}

pub(super) fn configure_pure_white_style(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.panel_fill = UI_WHITE;
    visuals.window_fill = UI_WHITE;
    visuals.extreme_bg_color = UI_WHITE;
    visuals.faint_bg_color = UI_SURFACE_SUBTLE;
    visuals.override_text_color = Some(UI_INK);
    visuals.selection.bg_fill = Color32::from_rgb(219, 234, 254);
    visuals.selection.stroke = Stroke::new(1.0_f32, UI_BLUE);

    visuals.widgets.noninteractive.bg_fill = UI_WHITE;
    visuals.widgets.noninteractive.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, UI_INK);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER);

    visuals.widgets.inactive.bg_fill = UI_WHITE;
    visuals.widgets.inactive.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, UI_SLATE);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, UI_BORDER);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

    visuals.widgets.hovered.bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.hovered.weak_bg_fill = UI_SURFACE_SUBTLE;
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, UI_INK);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, UI_BLUE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

    visuals.widgets.active.bg_fill = UI_BLUE_SOFT;
    visuals.widgets.active.weak_bg_fill = UI_BLUE_SOFT;
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, UI_BLUE);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, UI_BLUE);
    visuals.widgets.active.corner_radius = CornerRadius::same(8);

    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.text_cursor.stroke = Stroke::new(1.5_f32, UI_BLUE);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);

    // 锁定纯白白天主题并同时覆写 Light / Dark，保证任何系统主题下都干净通透一致
    ctx.set_theme(egui::Theme::Light);
    ctx.set_style_of(egui::Theme::Light, style.clone());
    ctx.set_style_of(egui::Theme::Dark, style);
}
