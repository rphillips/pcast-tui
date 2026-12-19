//! Background loading of podcast cover art into terminal image protocols.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use futures::StreamExt;
use image::{DynamicImage, Pixel, Rgba, RgbaImage, imageops::FilterType};
use ratatui::layout::Size;
use ratatui_image::{Resize, picker::Picker, protocol::Protocol};
use tokio::sync::mpsc::UnboundedSender;

use pcast_tui::pocketcasts::Client;

/// Pixel size requested from the artwork CDN.
const FETCH_SIZE: u32 = 280;
/// How many artwork jobs run at once.
const CONCURRENCY: usize = 8;
/// Folder collages show at most this many covers (2×2).
pub const FOLDER_COVERS: usize = 4;
const COLLAGE_GUTTER: u32 = 8;
const BADGE_COLOR: Rgba<u8> = Rgba([45, 212, 230, 255]);
const BADGE_RING_COLOR: Rgba<u8> = Rgba([20, 20, 28, 255]);
/// Radius of the badge, radius with its ring, and distance from the edges,
/// relative to the cover's size.
const BADGE_RADIUS: f32 = 0.068;
const BADGE_RING_RADIUS: f32 = 0.09;
const BADGE_MARGIN: f32 = 0.03;
const COLLAGE_BACKGROUND: Rgba<u8> = Rgba([40, 40, 40, 255]);

/// What a piece of artwork belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Podcast(usize),
    Folder(usize),
}

pub struct Job {
    pub target: Target,
    /// One uuid for a podcast; up to `FOLDER_COVERS` for a folder collage.
    pub uuids: Vec<String>,
}

/// A cover, ready to draw. The badge is part of the picture, as terminals
/// don't reliably show text on top of one.
pub struct Cover {
    pub plain: Protocol,
    /// With a dot in the corner, for a new episode.
    pub badged: Protocol,
}

pub struct Loaded {
    pub target: Target,
    pub result: anyhow::Result<Cover>,
}

/// Run every job, sending each result on `tx` as soon as it is ready. Jobs
/// start in the order given. Returns when all are done or the receiver is
/// dropped.
pub async fn load_all(
    client: Arc<Client>,
    picker: Picker,
    cell_size: Size,
    jobs: Vec<Job>,
    tx: UnboundedSender<Loaded>,
) {
    let picker = Arc::new(picker);
    let mut results = futures::stream::iter(jobs)
        .map(|job| {
            let client = client.clone();
            let picker = picker.clone();
            async move {
                let result = match job.target {
                    Target::Podcast(_) => load_cover(&client, picker, cell_size, &job.uuids).await,
                    Target::Folder(_) => load_collage(&client, picker, cell_size, &job.uuids).await,
                };
                Loaded {
                    target: job.target,
                    result,
                }
            }
        })
        .buffer_unordered(CONCURRENCY);

    while let Some(loaded) = results.next().await {
        if tx.send(loaded).is_err() {
            break;
        }
    }
}

async fn load_cover(
    client: &Client,
    picker: Arc<Picker>,
    cell_size: Size,
    uuids: &[String],
) -> anyhow::Result<Cover> {
    let uuid = uuids.first().context("no podcast uuid")?;
    let bytes = fetch_cached(client, uuid).await?;

    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).context("decoding artwork")?;
        encode(&picker, img, cell_size)
    })
    .await?
}

/// Build a 2×2 collage from the first few podcasts in a folder. Covers that
/// fail to load leave an empty slot rather than failing the whole folder.
async fn load_collage(
    client: &Client,
    picker: Arc<Picker>,
    cell_size: Size,
    uuids: &[String],
) -> anyhow::Result<Cover> {
    let fetches = uuids
        .iter()
        .take(FOLDER_COVERS)
        .map(|uuid| fetch_cached(client, uuid));
    let covers: Vec<Vec<u8>> = futures::future::join_all(fetches)
        .await
        .into_iter()
        .filter_map(Result::ok)
        .collect();

    tokio::task::spawn_blocking(move || {
        let slot = (FETCH_SIZE - 3 * COLLAGE_GUTTER) / 2;
        let mut canvas = RgbaImage::from_pixel(FETCH_SIZE, FETCH_SIZE, COLLAGE_BACKGROUND);

        for (i, bytes) in covers.iter().enumerate() {
            let Ok(cover) = image::load_from_memory(bytes) else {
                continue;
            };
            let cover = cover.resize_to_fill(slot, slot, FilterType::Lanczos3);
            let col = (i % 2) as u32;
            let row = (i / 2) as u32;
            let x = COLLAGE_GUTTER + col * (slot + COLLAGE_GUTTER);
            let y = COLLAGE_GUTTER + row * (slot + COLLAGE_GUTTER);
            image::imageops::overlay(&mut canvas, &cover.to_rgba8(), x.into(), y.into());
        }

        encode(&picker, DynamicImage::ImageRgba8(canvas), cell_size)
    })
    .await?
}

pub fn encode(picker: &Picker, img: DynamicImage, cell_size: Size) -> anyhow::Result<Cover> {
    let encode = |img| {
        picker
            .new_protocol(img, cell_size, Resize::Scale(Some(FilterType::Lanczos3)))
            .context("encoding artwork for terminal")
    };
    Ok(Cover {
        badged: encode(with_badge(&img))?,
        plain: encode(img)?,
    })
}

/// Draw a dot in the top right corner, ringed to stand out on any cover.
fn with_badge(img: &DynamicImage) -> DynamicImage {
    let mut img = img.to_rgba8();
    let width = img.width() as f32;
    let size = width.min(img.height() as f32);
    let inset = (BADGE_MARGIN + BADGE_RING_RADIUS) * size;
    let (center_x, center_y) = (width - inset, inset);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let distance = (x as f32 + 0.5 - center_x).hypot(y as f32 + 0.5 - center_y);
        for (radius, mut color) in [
            (BADGE_RING_RADIUS, BADGE_RING_COLOR),
            (BADGE_RADIUS, BADGE_COLOR),
        ] {
            // Pixels on the edge are partly covered, which makes it smooth.
            let covered = (radius * size - distance + 0.5).clamp(0.0, 1.0);
            color[3] = (covered * 255.0) as u8;
            pixel.blend(&color);
        }
    }
    DynamicImage::ImageRgba8(img)
}

/// Return artwork bytes from the on-disk cache, downloading on a miss.
async fn fetch_cached(client: &Client, uuid: &str) -> anyhow::Result<Vec<u8>> {
    let path = cache_path(uuid);

    if let Some(path) = &path
        && let Ok(bytes) = tokio::fs::read(path).await
    {
        return Ok(bytes);
    }

    let bytes = client.podcast_artwork(uuid, FETCH_SIZE).await?;

    if let Some(path) = &path {
        // Caching is best-effort; a failure here shouldn't hide the artwork.
        if let Some(dir) = path.parent() {
            let _ = tokio::fs::create_dir_all(dir).await;
        }
        let _ = tokio::fs::write(path, &bytes).await;
    }

    Ok(bytes)
}

fn cache_path(uuid: &str) -> Option<PathBuf> {
    // UUIDs come from the API; refuse anything that could escape the cache dir.
    if uuid.is_empty() || !uuid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let mut path = dirs::cache_dir()?;
    path.push(env!("CARGO_PKG_NAME"));
    path.push("artwork");
    path.push(FETCH_SIZE.to_string());
    path.push(format!("{uuid}.jpg"));
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_is_a_dot_in_the_corner() {
        for (width, height) in [(280, 280), (300, 200)] {
            let white = Rgba([255; 4]);
            let img = RgbaImage::from_pixel(width, height, white);
            let badged = with_badge(&img.into()).to_rgba8();
            assert_eq!(badged.dimensions(), (width, height));
            let size = height as f32;
            let center = (size * 0.12) as u32;
            assert_eq!(*badged.get_pixel(width - center, center), BADGE_COLOR);
            // The rest of the cover is as it was.
            let corner = (size * 0.22) as u32;
            for (x, y, pixel) in badged.enumerate_pixels() {
                let in_corner = x >= width - corner && y < corner;
                assert!(in_corner || *pixel == white, "{x},{y}: {pixel:?}");
            }
        }
        with_badge(&RgbaImage::new(1, 1).into()); // too small for one
    }
}
