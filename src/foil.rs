use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, Vec2};

/// 纯白高透毛玻璃 + 亮银镭射箔设计系统色板（premultiplied alpha 常量）
pub const GLASS_CANVAS: Color32 = Color32::from_rgba_premultiplied(62, 62, 62, 62); // 极致通透纯白玻璃底
pub const GLASS_NAV: Color32 = Color32::from_rgba_premultiplied(118, 118, 118, 118); // 顶/底栏磨砂白
pub const GLASS_CARD: Color32 = Color32::from_rgba_premultiplied(138, 138, 138, 138); // 卡片磨砂白
pub const GLASS_INSET: Color32 = Color32::from_rgba_premultiplied(130, 131, 133, 135); // 输入框/日志浅磨砂
pub const GLASS_PILL: Color32 = Color32::from_rgba_premultiplied(165, 165, 165, 165);
pub const FOIL_INK: Color32 = Color32::from_rgb(22, 21, 28); // #16151c 深墨主字
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(22, 21, 28); // 高对比深墨字
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(76, 75, 90); // 清晰次级灰字
pub const FOCUS_SILVER: Color32 = Color32::from_rgb(138, 138, 156); // 焦点银边
pub const GLASS_EDGE_BRIGHT: Color32 = Color32::from_rgba_premultiplied(210, 210, 210, 210); // 玻璃高光白边
pub const GLASS_EDGE_SUBTLE: Color32 = Color32::from_rgba_premultiplied(4, 4, 6, 32); // 极细暗银裁切线
pub const SPECTRAL_GREEN: Color32 = Color32::from_rgb(16, 148, 86); // 清透翠绿状态
pub const SPECTRAL_RED: Color32 = Color32::from_rgb(202, 28, 56); // 状态红
pub const SPECTRAL_AMBER: Color32 = Color32::from_rgb(186, 112, 16); // 状态暖琥珀

const GRATING_PERIOD_NM: f32 = 1500.0;
const LAMP_Z_PX: f32 = 300.0;

/// 按物理光栅方程 λ = d × |dot(h, k)| / m 计算单点衍射光谱 RGB (0..1)
/// 1/2/3 级衍射分别按 1.0, 0.5, 0.3 加权；银色基底保持为主体
pub fn compute_diffraction_rgb(
    point: Pos2,
    lamp: Pos2,
    grating_angle_rad: f32,
    normal_tilt_deg: f32,
) -> ([f32; 3], f32) {
    let lx = lamp.x - point.x;
    let ly = lamp.y - point.y;
    let lz = LAMP_Z_PX;
    let l_len = (lx * lx + ly * ly + lz * lz).sqrt().max(1.0);
    let l = [lx / l_len, ly / l_len, lz / l_len];

    // 视线向量 v = (0, 0, 1)，半角向量 h = normalize(l + v)
    let hx = l[0];
    let hy = l[1];
    let hz = l[2] + 1.0;
    let h_len = (hx * hx + hy * hy + hz * hz).sqrt().max(1.0);
    let mut h = [hx / h_len, hy / h_len, hz / h_len];

    // 按压时法线倾斜（最多 14°），通过等效旋转半角向量模拟光照法线弯曲
    if normal_tilt_deg.abs() > 0.01 {
        let rad = normal_tilt_deg.to_radians();
        let (s, c) = rad.sin_cos();
        let ny = h[1] * c - h[2] * s;
        let nz = h[1] * s + h[2] * c;
        h[1] = ny;
        h[2] = nz;
    }

    // 光栅刻槽方向向量 k
    let kx = grating_angle_rad.cos();
    let ky = grating_angle_rad.sin();
    let dot_hk = (h[0] * kx + h[1] * ky).abs();

    // 1、2、3 级衍射按 1.0、0.5、0.3 叠加
    let orders = [(1.0_f32, 1.0_f32), (2.0_f32, 0.5_f32), (3.0_f32, 0.3_f32)];
    let mut spec = [0.0_f32; 3];
    for (m, w) in orders {
        let lambda = GRATING_PERIOD_NM * dot_hk / m;
        let c = wavelength_to_rgb(lambda);
        spec[0] += c[0] * w;
        spec[1] += c[1] * w;
        spec[2] += c[2] * w;
    }

    // 距共享灯 150px 内高光更明显，远处自然衰减保留银底
    let dist_2d = (lx * lx + ly * ly).sqrt();
    let lamp_falloff = (1.0 - (dist_2d / 520.0).powi(2)).clamp(0.18, 1.0);
    let specular = (1.0 - (dist_2d / 180.0)).clamp(0.0, 1.0).powi(2);

    spec[0] = (spec[0] * lamp_falloff).min(1.0);
    spec[1] = (spec[1] * lamp_falloff).min(1.0);
    spec[2] = (spec[2] * lamp_falloff).min(1.0);

    (spec, specular)
}

/// 380nm - 740nm 可见光波长平滑转 RGB (0..1)
fn wavelength_to_rgb(nm: f32) -> [f32; 3] {
    if !(380.0..=740.0).contains(&nm) {
        return [0.0, 0.0, 0.0];
    }
    let (r, g, b) = if nm < 440.0 {
        (-(nm - 440.0) / 60.0, 0.0, 1.0)
    } else if nm < 490.0 {
        (0.0, (nm - 440.0) / 50.0, 1.0)
    } else if nm < 510.0 {
        (0.0, 1.0, -(nm - 510.0) / 20.0)
    } else if nm < 580.0 {
        ((nm - 510.0) / 70.0, 1.0, 0.0)
    } else if nm < 645.0 {
        (1.0, -(nm - 645.0) / 65.0, 0.0)
    } else {
        (1.0, 0.0, 0.0)
    };

    // 两端人眼灵敏度衰减
    let edge = if nm < 420.0 {
        0.25 + 0.75 * (nm - 380.0) / 40.0
    } else if nm > 680.0 {
        0.25 + 0.75 * (740.0 - nm) / 60.0
    } else {
        1.0
    };

    [r * edge, g * edge, b * edge]
}

fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t.clamp(0.0, 1.0)).round() as u8
}

/// 浅银箔多层金属基底：#b4b3bf -> #e9e8f0 -> #bdbcc8 -> #ecebf2 -> #b6b5c1
fn sample_light_silver_base(t: f32) -> [f32; 3] {
    let stops: [(f32, [u8; 3]); 5] = [
        (0.00, [0xb4, 0xb3, 0xbf]),
        (0.30, [0xe9, 0xe8, 0xf0]),
        (0.52, [0xbd, 0xbc, 0xc8]),
        (0.78, [0xec, 0xeb, 0xf2]),
        (1.00, [0xb6, 0xb5, 0xc1]),
    ];
    sample_stops(&stops, t)
}

/// 暗银箔多层金属基底：#4f4e59 -> #a3a2af -> #5e5d68 -> #adacb9 -> #575661
fn sample_dark_silver_base(t: f32) -> [f32; 3] {
    let stops: [(f32, [u8; 3]); 5] = [
        (0.00, [0x4f, 0x4e, 0x59]),
        (0.28, [0xa3, 0xa2, 0xaf]),
        (0.50, [0x5e, 0x5d, 0x68]),
        (0.76, [0xad, 0xac, 0xb9]),
        (1.00, [0x57, 0x56, 0x61]),
    ];
    sample_stops(&stops, t)
}

fn sample_stops(stops: &[(f32, [u8; 3])], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    for win in stops.windows(2) {
        let (t0, c0) = win[0];
        let (t1, c1) = win[1];
        if u <= t1 {
            let local = if (t1 - t0).abs() < 1e-5 {
                0.0
            } else {
                (u - t0) / (t1 - t0)
            };
            return [
                lerp_u8(c0[0], c1[0], local) as f32 / 255.0,
                lerp_u8(c0[1], c1[1], local) as f32 / 255.0,
                lerp_u8(c0[2], c1[2], local) as f32 / 255.0,
            ];
        }
    }
    let last = stops.last().unwrap().1;
    [
        last[0] as f32 / 255.0,
        last[1] as f32 / 255.0,
        last[2] as f32 / 255.0,
    ]
}

fn overlay_blend(base: f32, blend: f32) -> f32 {
    if base < 0.5 {
        2.0 * base * blend
    } else {
        1.0 - 2.0 * (1.0 - base) * (1.0 - blend)
    }
}

fn screen_blend(base: f32, blend: f32) -> f32 {
    1.0 - (1.0 - base) * (1.0 - blend)
}

fn to_color32(rgb: [f32; 3]) -> Color32 {
    Color32::from_rgb(
        (rgb[0].clamp(0.0, 1.0) * 255.0) as u8,
        (rgb[1].clamp(0.0, 1.0) * 255.0) as u8,
        (rgb[2].clamp(0.0, 1.0) * 255.0) as u8,
    )
}

/// 浅银箔主行动按钮（Light Foil Button）：
/// - 多层亮银基底 + overlay 衍射光谱 + screen 指针高光
/// - 深色油墨字 #16151c，12px 圆角，min-height 40px
/// - 按下时仅弯曲光照法线 14°，按钮版面位置纹丝不动
pub fn light_foil_button(
    ui: &mut egui::Ui,
    label: &str,
    min_width: f32,
    enabled: bool,
    lamp: Pos2,
) -> egui::Response {
    let desired = Vec2::new(min_width, 40.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    let painter = ui.painter();
    let radius = CornerRadius::same(12);

    if !enabled {
        painter.rect_filled(rect, radius, Color32::from_rgba_unmultiplied(235, 236, 242, 140));
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE),
            egui::StrokeKind::Inside,
        );
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            egui::FontId::proportional(14.0),
            Color32::from_rgb(138, 138, 152),
        );
        return resp;
    }

    // 按下时法线最多倾斜 14°（使用平滑动画）
    let press_t = ui
        .ctx()
        .animate_bool(resp.id.with("foil_press"), resp.is_pointer_button_down_on());
    let hover_t = ui.ctx().animate_bool(resp.id.with("foil_hover"), resp.hovered());
    let tilt_deg = press_t * 14.0;

    // 水平切分 24 条细带，按真实光栅方程逐带着色（保留银色主导 + 角度吻合处虹彩）
    let strips = 24;
    let strip_w = rect.width() / strips as f32;
    let clip_painter = painter.with_clip_rect(rect);

    // 先铺圆角基底色
    painter.rect_filled(rect, radius, Color32::from_rgb(225, 224, 234));

    for i in 0..strips {
        let t = (i as f32 + 0.5) / strips as f32;
        let x0 = rect.min.x + i as f32 * strip_w;
        let x1 = if i + 1 == strips {
            rect.max.x
        } else {
            x0 + strip_w + 0.5
        };
        let s_rect = Rect::from_min_max(Pos2::new(x0, rect.min.y), Pos2::new(x1, rect.max.y));

        let base = sample_light_silver_base((t + press_t * 0.08).fract());
        let (spec, highlight) =
            compute_diffraction_rgb(s_rect.center(), lamp, 0.32, tilt_deg);

        // 浅银箔用温和 overlay 保持深色油墨高对比，大部分表面读作银色
        let spec_strength = 0.28 + hover_t * 0.14 + press_t * 0.12;
        let mut out = [0.0_f32; 3];
        for c in 0..3 {
            let ov = overlay_blend(base[c], spec[c]);
            let mixed = base[c] * (1.0 - spec_strength) + ov * spec_strength;
            // screen 局部灯光高光
            out[c] = screen_blend(mixed, highlight * 0.22);
        }
        // 首尾条用圆角裁切近似：内缩 1px 避免越界，外框描边收口
        clip_painter.rect_filled(s_rect, CornerRadius::ZERO, to_color32(out));
    }

    // 用外背景色柔和收口圆角 + 顶部 1px 亮白高光 + 外框细银边
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(
            if resp.has_focus() { 2.0_f32 } else { 1.0_f32 },
            if resp.has_focus() || resp.hovered() {
                FOCUS_SILVER
            } else {
                Color32::from_rgba_unmultiplied(255, 255, 255, 95)
            },
        ),
        egui::StrokeKind::Inside,
    );

    // 顶部内侧细白高光（inset 0 1px 0 rgba(255,255,255,0.6)）
    painter.line_segment(
        [
            Pos2::new(rect.min.x + 12.0, rect.min.y + 1.5),
            Pos2::new(rect.max.x - 12.0, rect.min.y + 1.5),
        ],
        Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
    );

    // 深色油墨字 #16151c（严禁压在高饱和纯彩虹上）
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(14.0),
        FOIL_INK,
    );

    resp
}

/// 亮银箔衍射进度条（透明白玻璃轨道 + 亮银光栅衍射进度填充）
pub fn dark_foil_progress_bar(
    ui: &mut egui::Ui,
    progress: f32,
    width: f32,
    text: &str,
    lamp: Pos2,
    active: bool,
) {
    let desired = Vec2::new(width.max(120.0), 28.0);
    let (rect, _resp) = ui.allocate_exact_size(desired, Sense::hover());
    let painter = ui.painter();
    let radius = CornerRadius::same(10);

    // 透亮白玻璃轨道
    painter.rect_filled(rect, radius, GLASS_INSET);
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, GLASS_EDGE_SUBTLE),
        egui::StrokeKind::Inside,
    );

    let clamped = progress.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_w = (rect.width() * clamped).max(16.0).min(rect.width());
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        let strips = 20;
        let sw = fill_rect.width() / strips as f32;
        let clip = painter.with_clip_rect(fill_rect.shrink(1.0));

        let shimmer_phase = if active {
            (ui.ctx().input(|i| i.time) as f32 * 0.6).sin() * 4.0
        } else {
            0.0
        };

        for i in 0..strips {
            let t = (i as f32 + 0.5) / strips as f32;
            let x0 = fill_rect.min.x + i as f32 * sw;
            let x1 = if i + 1 == strips {
                fill_rect.max.x
            } else {
                x0 + sw + 0.5
            };
            let s_rect =
                Rect::from_min_max(Pos2::new(x0, fill_rect.min.y), Pos2::new(x1, fill_rect.max.y));

            let base = sample_light_silver_base(t);
            let (spec, hl) =
                compute_diffraction_rgb(s_rect.center(), lamp, 0.25, shimmer_phase);

            let mut out = [0.0_f32; 3];
            for c in 0..3 {
                let ov = overlay_blend(base[c], spec[c]);
                out[c] = screen_blend(base[c] * 0.62 + ov * 0.38, hl * 0.22);
            }
            clip.rect_filled(s_rect, CornerRadius::ZERO, to_color32(out));
        }

        painter.rect_stroke(
            fill_rect,
            radius,
            Stroke::new(1.0_f32, GLASS_EDGE_BRIGHT),
            egui::StrokeKind::Inside,
        );
    }

    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::monospace(11.5),
        FOIL_INK,
    );
}

/// 卡片左侧 3px 暗银箔衍射饰条（选中或安装中时响应共享灯光）
pub fn draw_foil_accent_strip(painter: &egui::Painter, rect: Rect, lamp: Pos2, intensity: f32) {
    let strips = 8;
    let sh = rect.height() / strips as f32;
    for i in 0..strips {
        let t = (i as f32 + 0.5) / strips as f32;
        let y0 = rect.min.y + i as f32 * sh;
        let y1 = if i + 1 == strips {
            rect.max.y
        } else {
            y0 + sh + 0.5
        };
        let sr = Rect::from_min_max(Pos2::new(rect.min.x, y0), Pos2::new(rect.max.x, y1));
        let base = sample_dark_silver_base(t);
        let (spec, hl) = compute_diffraction_rgb(sr.center(), lamp, 1.15, 0.0);
        let mut out = [0.0_f32; 3];
        for c in 0..3 {
            out[c] = screen_blend(base[c] * 0.8, (spec[c] * 0.75 + hl * 0.2) * intensity);
        }
        painter.rect_filled(sr, CornerRadius::same(2), to_color32(out));
    }
}

/// 顶部导航栏细银箔光谱裁切线（1px 随灯光微弱流动）
pub fn draw_foil_hairline(painter: &egui::Painter, rect: Rect, lamp: Pos2) {
    let strips = 36;
    let sw = rect.width() / strips as f32;
    let y = rect.max.y - 0.5;
    for i in 0..strips {
        let x0 = rect.min.x + i as f32 * sw;
        let x1 = x0 + sw;
        let mid = Pos2::new((x0 + x1) * 0.5, y);
        let (spec, hl) = compute_diffraction_rgb(mid, lamp, 0.15, 0.0);
        let dist = (mid.x - lamp.x).abs();
        let glow = (1.0 - dist / 280.0).clamp(0.0, 1.0);
        let alpha = (26.0 + glow * 95.0) as u8;
        let col = Color32::from_rgba_unmultiplied(
            ((0.78 + spec[0] * 0.22 + hl * 0.2).min(1.0) * 255.0) as u8,
            ((0.78 + spec[1] * 0.22 + hl * 0.2).min(1.0) * 255.0) as u8,
            ((0.83 + spec[2] * 0.17 + hl * 0.2).min(1.0) * 255.0) as u8,
            alpha,
        );
        painter.line_segment([Pos2::new(x0, y), Pos2::new(x1, y)], Stroke::new(1.0_f32, col));
    }
}

/// 克制的等宽技术标签（Monospace 11px, 0.15em 视觉呼吸感）
pub fn mono_label(text: &str) -> RichText {
    RichText::new(text)
        .monospace()
        .size(11.0)
        .color(TEXT_SECONDARY)
}
