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

/// 生成明亮通透的白天浅瓷雾渐变背景纹理（128x128 GPU 线性插值，<1ms 启动）
pub fn load_daylight_canvas_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let w = 128usize;
    let h = 128usize;
    let mut pixels = Vec::with_capacity(w * h * 4);

    for y in 0..h {
        let v = y as f32 / (h - 1) as f32;
        for x in 0..w {
            let u = x as f32 / (w - 1) as f32;

            // 清爽浅瓷灰白基底 (#F5F7FB)
            let mut r = 245.0_f32;
            let mut g = 247.0_f32;
            let mut b = 251.0_f32;

            // 顶部偏左极轻盈的晴空淡蓝柔光
            let dx1 = (u - 0.22) / 0.62;
            let dy1 = (v - 0.12) / 0.50;
            let g1 = (-(dx1 * dx1 + dy1 * dy1) * 1.4).exp();
            r -= g1 * 9.0;
            g -= g1 * 3.0;
            b += g1 * 4.0;

            // 右下角极柔和的暖玉白高光，增强层次与大气通透感
            let dx2 = (u - 0.82) / 0.58;
            let dy2 = (v - 0.86) / 0.55;
            let g2 = (-(dx2 * dx2 + dy2 * dy2) * 1.5).exp();
            r += g2 * 6.0;
            g += g2 * 5.0;
            b += g2 * 3.0;

            pixels.push(r.clamp(0.0, 255.0) as u8);
            pixels.push(g.clamp(0.0, 255.0) as u8);
            pixels.push(b.clamp(0.0, 255.0) as u8);
            pixels.push(255u8);
        }
    }

    let image = egui::ColorImage::from_rgba_unmultiplied([w, h], &pixels);
    ctx.load_texture("daylight_canvas_bg", image, egui::TextureOptions::LINEAR)
}
