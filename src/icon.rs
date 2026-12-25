use eframe::egui;

const PANDA_RGBA_64: &[u8] = include_bytes!("../assets/panda_64.rgba");
const PANDA_RGBA_128: &[u8] = include_bytes!("../assets/panda_128.rgba");

/// 加载内嵌的 64x64 真实熊猫圆形图标，用于窗口标题栏和 Windows 任务栏
pub fn panda_window_icon() -> egui::IconData {
    egui::IconData {
        rgba: PANDA_RGBA_64.to_vec(),
        width: 64,
        height: 64,
    }
}

/// 加载内嵌的 128x128 真实熊猫圆形头像纹理，用于软件界面顶部与空状态展示
pub fn load_panda_avatar_texture(ctx: &egui::Context) -> egui::TextureHandle {
    let image = egui::ColorImage::from_rgba_unmultiplied([128, 128], PANDA_RGBA_128);
    ctx.load_texture("panda_avatar", image, egui::TextureOptions::LINEAR)
}
