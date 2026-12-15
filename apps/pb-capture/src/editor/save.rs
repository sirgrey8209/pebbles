//! PNG 저장: 사진 폴더\pb-capture\capture-YYYYMMDD-HHMMSS.png (macOS: ~/Pictures/pb-capture)

use std::path::PathBuf;

#[cfg(windows)]
use windows::Win32::UI::Shell::FOLDERID_Pictures;

use crate::util;

pub fn save_png(w: u32, h: u32, rgba: &[u8]) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let dir = util::known_folder(&FOLDERID_Pictures, "Pictures").join("pb-capture");
    #[cfg(not(windows))]
    let dir = util::pictures_dir().join("pb-capture");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = util::unique_path(&dir, "capture", "png");
    let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(rgba).map_err(|e| e.to_string())?;
    Ok(path)
}
