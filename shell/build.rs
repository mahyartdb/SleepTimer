//! Generates assets/icon.ico from the same procedural moon as the runtime
//! icon, as a run-once build step. A real .ico carries multiple sizes so
//! Explorer, taskbar, and title bar all get crisp pixels.

use std::fs;
use std::path::Path;

/// BMP-in-ICO entry (no PNG), 32bpp BGRA with alpha. Windows supports this
/// for Vista+; sizes 16/24/32/48/64/256 cover every surface.
fn bmp_entry(size: u32, rgba: &[u8]) -> Vec<u8> {
    // BITMAPINFOHEADER (40 bytes) with doubled height (XOR + AND masks).
    let mut bmp = Vec::new();
    let mut h = vec![0u8; 40];
    h[0..4].copy_from_slice(&40u32.to_le_bytes()); // header size
    h[4..8].copy_from_slice(&(size as i32).to_le_bytes()); // width
    h[8..12].copy_from_slice(&((size as i32) * 2).to_le_bytes()); // doubled height
    h[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
    h[14..16].copy_from_slice(&32u16.to_le_bytes()); // bpp
    bmp.extend_from_slice(&h);

    // XOR mask: rows bottom-up, BGRA.
    for y in (0..size).rev() {
        for x in 0..size {
            let i = ((y * size + x) * 4) as usize;
            bmp.push(rgba[i + 2]); // B
            bmp.push(rgba[i + 1]); // G
            bmp.push(rgba[i]); // R
            bmp.push(rgba[i + 3]); // A
        }
    }

    // AND mask: 1bpp, rows bottom-up, padded to 32 bits per row. Alpha is
    // authoritative at 32bpp, but the mask must still be present and all
    // zero (not transparent) or some renderers blank the image.
    let row_bytes = size.div_ceil(32) * 4;
    let zeros = vec![0u8; row_bytes as usize];
    for _ in 0..size {
        bmp.extend_from_slice(&zeros);
    }
    bmp
}

/// Assemble an ICO from multiple RGBA square images.
pub fn assemble_ico(images: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0u8, 0]); // reserved
    out.extend_from_slice(&[1u8, 0]); // type: icon
    out.extend_from_slice(&(images.len() as u16).to_le_bytes());

    // Directory: 16 bytes per entry. Offsets follow the directory.
    let dir_size = 6 + 16 * images.len();
    let mut offset = dir_size as u32;
    for (size, rgba) in images {
        let data_len = bmp_entry(*size, rgba).len() as u32;
        let size_byte = if *size >= 256 { 0u8 } else { *size as u8 };
        out.extend_from_slice(&[size_byte, size_byte, 0, 0]); // w, h, colors, reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bpp
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += data_len;
    }
    for (size, rgba) in images {
        out.extend_from_slice(&bmp_entry(*size, rgba));
    }
    out
}

/// The moon renderer lives in shell/theme; replicate the math here to
/// avoid a crate dependency from a build script. Keep in sync.
fn moon_rgba(size: u32) -> Vec<u8> {
    let accent = (0x7e, 0xb8, 0xe0);
    let bg = (0x0b, 0x12, 0x20);
    let mut px = vec![0u8; (size * size * 4) as usize];
    let c = size as f32 / 2.0;
    let r = size as f32 * 0.40;
    let bite = (r * 0.46, -r * 0.34);
    let cover = |radius: f32, distance: f32| ((radius - distance) + 0.5).clamp(0.0, 1.0);
    for y in 0..size {
        for x in 0..size {
            let pxf = x as f32 + 0.5;
            let pyf = y as f32 + 0.5;
            let outer = cover(r, (pxf - c).hypot(pyf - c));
            let inner = cover(r * 0.94, (pxf - (c + bite.0)).hypot(pyf - (c + bite.1)));
            let alpha = (outer * (1.0 - inner) * 255.0).round() as u8;
            let i = ((y * size + x) * 4) as usize;
            // Over the dark app background like the runtime icon.
            let a = alpha as f32 / 255.0;
            px[i] = (accent.0 as f32 * a + bg.0 as f32 * (1.0 - a)) as u8;
            px[i + 1] = (accent.1 as f32 * a + bg.1 as f32 * (1.0 - a)) as u8;
            px[i + 2] = (accent.2 as f32 * a + bg.2 as f32 * (1.0 - a)) as u8;
            px[i + 3] = 255;
        }
    }
    px
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let images: Vec<(u32, Vec<u8>)> = [16u32, 24, 32, 48, 64, 128, 256]
        .iter()
        .map(|&s| (s, moon_rgba(s)))
        .collect();
    let ico = assemble_ico(&images);
    let ico_path = Path::new(&out_dir).join("icon.ico");
    fs::write(&ico_path, &ico).expect("write icon.ico");

    // The .rc must reference the generated file. RC.EXE parses `\t` in
    // quoted paths as a tab escape, so use forward slashes.
    let ico_forward = ico_path.display().to_string().replace('\\', "/");
    let rc_path = Path::new(&out_dir).join("icon.rc");
    let rc = format!("1 ICON \"{ico_forward}\"\n");
    fs::write(&rc_path, rc).expect("write icon.rc");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        match embed_resource::compile_for(&rc_path, ["SleepTimer"], embed_resource::NONE) {
            embed_resource::CompilationResult::Ok => {}
            other => eprintln!("cargo:warning=icon embed not applied: {other:?}"),
        }
    }
}
