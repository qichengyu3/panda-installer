use eframe::egui;

const PANDA_RGBA_64: &[u8] = include_bytes!("../assets/panda_64.rgba");
const PANDA_RGBA_128: &[u8] = include_bytes!("../assets/panda_128.rgba");

/// 加载内嵌的 64x64 动漫熊猫图标，用于窗口标题栏和 Windows 任务栏
pub fn panda_window_icon() -> egui::IconData {
    egui::IconData {
        rgba: PANDA_RGBA_64.to_vec(),
        width: 64,
        height: 64,
    }
}

/// 加载内嵌的 128x128 动漫熊猫头像纹理
pub fn load_panda_avatar_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied([128, 128], PANDA_RGBA_128);
    ctx.load_texture("panda_avatar", image, egui::TextureOptions::LINEAR)
}

/// 生成 Gemini 桌面端标志性的深邃靛紫极光渐变背景纹理（128x128 GPU 线性插值，<1ms 启动）
/// `translucent = true` 时（Win11 原生 Acrylic）采用半透明叠加；Win10 或软件渲染模式用不透明深靛紫保证丝滑与高对比
pub fn load_gemini_nebula_texture(ctx: &egui::Context, translucent: bool) -> egui::TextureHandle {
    let w = 128usize;
    let h = 128usize;
    let mut pixels = Vec::with_capacity(w * h * 4);
    let bg_alpha = if translucent { 158u8 } else { 255u8 };

    for y in 0..h {
        let v = y as f32 / (h - 1) as f32;
        for x in 0..w {
            let u = x as f32 / (w - 1) as f32;

            // 基底深黑靛色 (#0a0a11)
            let mut r = 10.0_f32;
            let mut g = 10.0_f32;
            let mut b = 17.0_f32;

            // 主光晕：中央偏下的柔和靛紫色极光 (0.52, 0.56)
            let dx1 = (u - 0.52) / 0.54;
            let dy1 = (v - 0.56) / 0.48;
            let g1 = (-(dx1 * dx1 + dy1 * dy1) * 1.45).exp();
            r += g1 * 34.0;
            g += g1 * 28.0;
            b += g1 * 96.0;

            // 副光晕：偏右中的深宝蓝微光 (0.68, 0.46)
            let dx2 = (u - 0.68) / 0.48;
            let dy2 = (v - 0.46) / 0.44;
            let g2 = (-(dx2 * dx2 + dy2 * dy2) * 1.75).exp();
            r += g2 * 16.0;
            g += g2 * 24.0;
            b += g2 * 64.0;

            // 轻微紫罗兰核心柔光 (0.46, 0.66)
            let dx3 = (u - 0.46) / 0.36;
            let dy3 = (v - 0.66) / 0.34;
            let g3 = (-(dx3 * dx3 + dy3 * dy3) * 2.1).exp();
            r += g3 * 22.0;
            g += g3 * 14.0;
            b += g3 * 52.0;

            pixels.push(r.clamp(0.0, 255.0) as u8);
            pixels.push(g.clamp(0.0, 255.0) as u8);
            pixels.push(b.clamp(0.0, 255.0) as u8);
            pixels.push(bg_alpha);
        }
    }

    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels);
    ctx.load_texture("gemini_nebula_bg", image, egui::TextureOptions::LINEAR)
}
