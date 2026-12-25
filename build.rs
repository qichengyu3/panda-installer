use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn main() {
    #[cfg(target_os = "windows")]
    {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_else(|_| ".".into()));
        let ico_path = out_dir.join("panda.ico");
        let has_ico = generate_panda_ico(&ico_path).is_ok();

        let profile = std::env::var("PROFILE").unwrap_or_default();
        let mut res = winresource::WindowsResource::new();
        if has_ico {
            res.set_icon(ico_path.to_str().unwrap());
        }

        // Release 构建自动嵌入管理员提权 Manifest，启动时只弹一次 UAC
        // Debug 构建不强制提权，方便 cargo run 调试
        if profile == "release" {
            res.set_manifest(
                r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="requireAdministrator" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
            );
        }

        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile failed: {}", e);
        }
    }
}

/// 生成 64x64 32-bit BGRA BMP-in-ICO 熊猫原色图标文件（零外部依赖）
#[cfg(target_os = "windows")]
fn generate_panda_ico(path: &PathBuf) -> std::io::Result<()> {
    let size = 64u32;
    let rgba = render_panda_rgba(size);

    let xor_bytes = (size * size * 4) as usize;
    let and_row_bytes = (((size + 31) / 32) * 4) as usize;
    let and_bytes = and_row_bytes * size as usize;
    let dib_header_size = 40u32;
    let image_size = dib_header_size + (xor_bytes + and_bytes) as u32;

    let mut data: Vec<u8> = Vec::with_capacity(22 + image_size as usize);

    // ICONDIR (6 bytes)
    data.extend_from_slice(&0u16.to_le_bytes()); // reserved
    data.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    data.extend_from_slice(&1u16.to_le_bytes()); // count = 1

    // ICONDIRENTRY (16 bytes)
    data.push(size as u8);
    data.push(size as u8);
    data.push(0); // color count
    data.push(0); // reserved
    data.extend_from_slice(&1u16.to_le_bytes()); // planes
    data.extend_from_slice(&32u16.to_le_bytes()); // bit count
    data.extend_from_slice(&image_size.to_le_bytes());
    data.extend_from_slice(&22u32.to_le_bytes()); // offset

    // BITMAPINFOHEADER (40 bytes)
    data.extend_from_slice(&dib_header_size.to_le_bytes());
    data.extend_from_slice(&(size as i32).to_le_bytes());
    data.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // height * 2 (XOR + AND)
    data.extend_from_slice(&1u16.to_le_bytes()); // planes
    data.extend_from_slice(&32u16.to_le_bytes()); // bpp
    data.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    data.extend_from_slice(&((xor_bytes + and_bytes) as u32).to_le_bytes());
    data.extend_from_slice(&0i32.to_le_bytes());
    data.extend_from_slice(&0i32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());

    // XOR mask: bottom-up BGRA
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            data.push(rgba[i + 2]); // B
            data.push(rgba[i + 1]); // G
            data.push(rgba[i]); // R
            data.push(rgba[i + 3]); // A
        }
    }

    // AND mask: bottom-up 1bpp (0 = opaque/use alpha, 1 = transparent)
    for y in (0..size).rev() {
        let mut row = vec![0u8; and_row_bytes];
        for x in 0..size {
            let a = rgba[((y * size + x) * 4 + 3) as usize];
            if a < 16 {
                row[(x / 8) as usize] |= 1 << (7 - (x % 8));
            }
        }
        data.extend_from_slice(&row);
    }

    let mut f = File::create(path)?;
    f.write_all(&data)?;
    Ok(())
}

#[cfg(target_os = "windows")]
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

            let ear_r = r * 0.36;
            if dist(fx, fy, cx - r * 0.72, cy - r * 0.68) <= ear_r
                || dist(fx, fy, cx + r * 0.72, cy - r * 0.68) <= ear_r
            {
                blend(px, ink);
            }

            let d_face = dist(fx, fy, cx, cy);
            if d_face <= r {
                blend(px, white);
            }
            if d_face <= r + s * 0.045 && d_face >= r - s * 0.015 {
                blend(px, ink);
            }

            let eye_r = r * 0.25;
            let le = (cx - r * 0.36, cy - r * 0.05);
            let re = (cx + r * 0.36, cy - r * 0.05);
            if dist(fx, fy, le.0, le.1) <= eye_r || dist(fx, fy, re.0, re.1) <= eye_r {
                blend(px, ink);
            }

            let pupil_r = eye_r * 0.36;
            if dist(fx, fy, le.0 + eye_r * 0.20, le.1 - eye_r * 0.20) <= pupil_r
                || dist(fx, fy, re.0 - eye_r * 0.20, re.1 - eye_r * 0.20) <= pupil_r
            {
                blend(px, white);
            }

            let blush_r = r * 0.16;
            if dist(fx, fy, cx - r * 0.56, cy + r * 0.26) <= blush_r
                || dist(fx, fy, cx + r * 0.56, cy + r * 0.26) <= blush_r
            {
                blend(px, blush);
            }

            if dist(fx, fy, cx, cy + r * 0.18) <= r * 0.11 {
                blend(px, ink);
            }
        }
    }
    buf
}
