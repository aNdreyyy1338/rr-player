//! Small background image loader for station logos and cover art.
//!
//! Logos are downloaded once, shrunk and stored in a disk cache whose file
//! name contains a hash of the logo URL, so a changed logo on the website
//! automatically results in a new download. Images are handed to the UI as
//! premultiplied RGBA already scaled to their display size, keeping GPU and
//! RAM usage tiny.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;

use egui::ColorImage;
use image::imageops::FilterType;
use image::RgbaImage;

use crate::api::{self, Msg, Station};

/// Size of the images stored in the logo disk cache.
const CACHE_PX: u32 = 160;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ImgKey {
    Logo(u32),
    Cover(String),
}

pub struct ImageJob {
    pub key: ImgKey,
    pub url: String,
    /// Longest side in physical pixels the image is displayed at.
    pub px: u32,
    pub cache_path: Option<PathBuf>,
}

pub struct ImageResult {
    pub key: ImgKey,
    pub url: String,
    pub image: Option<ColorImage>,
}

/// Logos and covers use separate queues so a cover never waits behind the
/// initial batch of logo downloads.
pub struct ImageLoader {
    logos: Sender<ImageJob>,
    covers: Sender<ImageJob>,
}

impl ImageLoader {
    pub fn new(agent: ureq::Agent, out: Sender<Msg>, ctx: egui::Context, logo_workers: usize) -> Self {
        Self {
            logos: spawn_pool("rr-logo", logo_workers.max(1), &agent, &out, &ctx),
            covers: spawn_pool("rr-cover", 1, &agent, &out, &ctx),
        }
    }

    pub fn request(&self, job: ImageJob) {
        let queue = match job.key {
            ImgKey::Logo(_) => &self.logos,
            ImgKey::Cover(_) => &self.covers,
        };
        let _ = queue.send(job);
    }
}

fn spawn_pool(
    name: &str,
    workers: usize,
    agent: &ureq::Agent,
    out: &Sender<Msg>,
    ctx: &egui::Context,
) -> Sender<ImageJob> {
    let (tx, rx) = mpsc::channel::<ImageJob>();
    let rx = Arc::new(Mutex::new(rx));
    for i in 0..workers {
        let rx = Arc::clone(&rx);
        let out = out.clone();
        let ctx = ctx.clone();
        let agent = agent.clone();
        let _ = thread::Builder::new()
            .name(format!("{name}-{i}"))
            .spawn(move || {
                loop {
                    let job = match rx.lock() {
                        Ok(guard) => guard.recv(),
                        Err(_) => break,
                    };
                    let Ok(job) = job else { break };
                    let image = load(&agent, &job);
                    let result = ImageResult {
                        key: job.key,
                        url: job.url,
                        image,
                    };
                    if out.send(Msg::Image(result)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
    }
    tx
}

fn logo_dir() -> PathBuf {
    let dir = api::cache_dir().join("logos");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn logo_file_name(station_id: u32, url: &str) -> String {
    format!("{station_id}_{:016x}.png", fnv1a(url))
}

pub fn logo_cache_path(station_id: u32, url: &str) -> PathBuf {
    logo_dir().join(logo_file_name(station_id, url))
}

/// Removes cached logos that no longer belong to a current station/logo URL.
pub fn prune_logo_cache(stations: &[Station]) {
    let keep: HashSet<String> = stations
        .iter()
        .filter_map(|s| s.logo_url().map(|u| logo_file_name(s.id, u)))
        .collect();
    let Ok(entries) = std::fs::read_dir(logo_dir()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !keep.contains(&name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn load(agent: &ureq::Agent, job: &ImageJob) -> Option<ColorImage> {
    // Disk cache holds already premultiplied, shrunk images.
    if let Some(path) = &job.cache_path
        && let Ok(bytes) = std::fs::read(path) {
            if let Ok(img) = image::load_from_memory(&bytes) {
                return Some(to_color_image(&shrink(img.into_rgba8(), job.px)));
            }
            let _ = std::fs::remove_file(path);
        }

    let bytes = api::get_bytes(agent, &job.url, 8 << 20).ok()?;
    let mut img = premultiply(image::load_from_memory(&bytes).ok()?.into_rgba8());
    drop(bytes);

    if let Some(path) = &job.cache_path {
        img = shrink(img, CACHE_PX);
        let tmp = path.with_extension("tmp");
        if img.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    Some(to_color_image(&shrink(img, job.px)))
}

/// Premultiplied alpha avoids dark fringes when scaling transparent logos.
fn premultiply(mut img: RgbaImage) -> RgbaImage {
    for p in img.pixels_mut() {
        let a = u16::from(p[3]);
        if a < 255 {
            for c in 0..3 {
                p[c] = ((u16::from(p[c]) * a + 127) / 255) as u8;
            }
        }
    }
    img
}

fn shrink(img: RgbaImage, max_side: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    let max_side = max_side.max(8);
    if w <= max_side && h <= max_side {
        return img;
    }
    let scale = max_side as f32 / w.max(h) as f32;
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    // Triangle has no negative lobes, so premultiplied data stays valid.
    image::imageops::resize(&img, nw, nh, FilterType::Triangle)
}

fn to_color_image(img: &RgbaImage) -> ColorImage {
    let (w, h) = img.dimensions();
    ColorImage::from_rgba_premultiplied([w as usize, h as usize], img.as_raw())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn loads_cover() {
        let url = std::env::var("RR_TEST_URL").unwrap();
        let agent = api::api_agent();
        let bytes = api::get_bytes(&agent, &url, 8 << 20);
        match &bytes {
            Ok(b) => println!("{} bytes, head {:02x?}", b.len(), &b[..b.len().min(12)]),
            Err(e) => println!("download error: {e}"),
        }
        let img = image::load_from_memory(&bytes.unwrap());
        println!("decode: {:?}", img.as_ref().map(|i| (i.width(), i.height())).map_err(|e| e.to_string()));
    }
}
