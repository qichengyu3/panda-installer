use eframe::egui;

/// 运行时生成 64x64 熊猫原色可爱 RGBA 像素数据，用于窗口左上角和任务栏图标
pub fn panda_window_icon() -> egui::IconData {
    let size = 64u32;
    let rgba = render_panda_rgba(size);
    egui::IconData {
        rgba,
        width: size,
        height: size,
    }
}

fn render_panda_rgba(size: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let cx = s * 0.5;
    let cy = s * 0.54;
    let r = s * 0.39;

    let ink = [34u8, 38, 44, 255];
    let white = [255u8, 255, 255, 255];
    let blush = [244u8, 143, 177, 195];

    let blend = |dst: &mut [u8], src: [u8; 4]| {
        let a = src[3] as f32 / 255.0;
        let inv = 1.0 - a;
        let da = dst[3] as f32 / 255.0;
        let out_a = a + da * inv;
        if out_a > 0.001 {
            for i in 0..3 {
                dst[i] = ((src[i] as f32 * a + dst[i] as f32 * da * inv) / out_a)
                    .clamp(0.0, 255.0) as u8;
            }
            dst[3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
        }
    };

    let dist = |x: f32, y: f32, ax: f32, ay: f32| ((x - ax).powi(2) + (y - ay).powi(2)).sqrt();

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let idx = ((y * size + x) * 4) as usize;
            let px = &mut buf[idx..idx + 4];

            // 1. 两只圆滚滚的黑耳朵
            let ear_r = r * 0.36;
            if dist(fx, fy, cx - r * 0.72, cy - r * 0.68) <= ear_r
                || dist(fx, fy, cx + r * 0.72, cy - r * 0.68) <= ear_r
            {
                blend(px, ink);
            }

            // 2. 奶白圆脸 + 墨黑描边
            let d_face = dist(fx, fy, cx, cy);
            if d_face <= r {
                blend(px, white);
            }
            if d_face <= r + s * 0.045 && d_face >= r - s * 0.015 {
                blend(px, ink);
            }

            // 3. 两个大黑眼圈
            let eye_r = r * 0.25;
            let le = (cx - r * 0.36, cy - r * 0.05);
            let re = (cx + r * 0.36, cy - r * 0.05);
            if dist(fx, fy, le.0, le.1) <= eye_r || dist(fx, fy, re.0, re.1) <= eye_r {
                blend(px, ink);
            }

            // 4. 亮晶晶的白眼珠
            let pupil_r = eye_r * 0.36;
            if dist(fx, fy, le.0 + eye_r * 0.20, le.1 - eye_r * 0.20) <= pupil_r
                || dist(fx, fy, re.0 - eye_r * 0.20, re.1 - eye_r * 0.20) <= pupil_r
            {
                blend(px, white);
            }

            // 5. 粉扑扑小腮红
            let blush_r = r * 0.16;
            if dist(fx, fy, cx - r * 0.56, cy + r * 0.26) <= blush_r
                || dist(fx, fy, cx + r * 0.56, cy + r * 0.26) <= blush_r
            {
                blend(px, blush);
            }

            // 6. 小黑鼻子
            if dist(fx, fy, cx, cy + r * 0.18) <= r * 0.11 {
                blend(px, ink);
            }
        }
    }
    buf
}
