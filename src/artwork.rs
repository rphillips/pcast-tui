//! Background loading of podcast cover art into terminal image protocols.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use futures::StreamExt;
use image::{DynamicImage, ImageFormat, ImageReader, Pixel, Rgba, RgbaImage, imageops::FilterType};
use ratatui::layout::Size;
use ratatui_image::{Resize, picker::Picker, protocol::Protocol};
use tokio::sync::mpsc::UnboundedSender;

use pcast_tui::pocketcasts::Client;

/// Pixel size requested from the artwork CDN.
const FETCH_SIZE: u32 = 280;
/// Limits for episode images, which can be anything that a publisher made.
const MAX_DOWNLOAD: usize = 20 << 20;
const MAX_EDGE: u32 = 8000;
const MAX_MEMORY: u64 = 256 << 20;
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
    picker: Arc<Picker>,
    cell_size: Size,
    jobs: Vec<Job>,
    tx: UnboundedSender<Loaded>,
) {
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
    Ok(Cover {
        badged: encode_plain(picker, with_badge(&img), cell_size)?,
        plain: encode_plain(picker, img, cell_size)?,
    })
}

fn encode_plain(picker: &Picker, img: DynamicImage, cell_size: Size) -> anyhow::Result<Protocol> {
    picker
        .new_protocol(img, cell_size, Resize::Scale(Some(FilterType::Lanczos3)))
        .context("encoding artwork for terminal")
}

/// Load an episode's image, from the on-disk cache if it's there.
pub async fn load_episode(
    client: &Client,
    picker: Arc<Picker>,
    cell_size: Size,
    episode_uuid: &str,
    url: &str,
) -> anyhow::Result<Protocol> {
    let path = cache_path("episodes", episode_uuid);
    let img = fetch_small(client, url, path).await?;
    tokio::task::spawn_blocking(move || encode_plain(&picker, img, cell_size)).await?
}

/// Download an image and make it small. The small version is kept at `path`
/// and used from then on, as the original can be many megabytes.
async fn fetch_small(
    client: &Client,
    url: &str,
    path: Option<PathBuf>,
) -> anyhow::Result<DynamicImage> {
    if let Some(path) = &path
        && let Ok(bytes) = tokio::fs::read(path).await
        && let Ok(img) = image::load_from_memory(&bytes)
    {
        return Ok(img);
    }
    let bytes = client.download_image(url, MAX_DOWNLOAD).await?;
    tokio::task::spawn_blocking(move || {
        let img = decode_small(&bytes)?;
        if let Some(path) = &path {
            // As with covers, it's fine if this fails.
            let _ = save(&img, path);
        }
        Ok(img)
    })
    .await?
}

fn decode_small(bytes: &[u8]) -> anyhow::Result<DynamicImage> {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_EDGE);
    limits.max_image_height = Some(MAX_EDGE);
    limits.max_alloc = Some(MAX_MEMORY);
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    reader.limits(limits);
    let img = reader.decode().context("decoding artwork")?;
    let img = match img.width().max(img.height()) > FETCH_SIZE {
        true => img.thumbnail(FETCH_SIZE, FETCH_SIZE),
        false => img,
    };
    Ok(img.to_rgb8().into())
}

fn save(img: &DynamicImage, path: &Path) -> anyhow::Result<()> {
    let mut bytes = Cursor::new(Vec::new());
    img.write_to(&mut bytes, ImageFormat::Jpeg)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes.into_inner())?;
    Ok(())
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
    let path = cache_path(&FETCH_SIZE.to_string(), uuid);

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

fn cache_path(dir: &str, uuid: &str) -> Option<PathBuf> {
    // UUIDs come from the API; refuse anything that could escape the cache dir.
    if uuid.is_empty() || !uuid.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    let mut path = dirs::cache_dir()?;
    path.push(env!("CARGO_PKG_NAME"));
    path.push("artwork");
    path.push(dir);
    path.push(format!("{uuid}.jpg"));
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_server::Server;

    #[tokio::test]
    async fn episode_images_are_kept_small() {
        let dir = format!("{}-image-{}", env!("CARGO_PKG_NAME"), std::process::id());
        let dir = std::env::temp_dir().join(dir);
        let path = dir.join("new").join("e.jpg");
        let server = Server::start().await;
        let client = Client::with_base_url(&server.url).unwrap();
        let url = format!("{}/e", server.url);
        // An image in a text format.
        let large = format!("P1 600 300 {}", "0 ".repeat(600 * 300));
        server.reply("GET /e", 200, large);
        server.reply("GET /e", 200, "not an image");

        let load = || fetch_small(&client, &url, Some(path.clone()));
        for _ in 0..2 {
            let img = load().await.unwrap();
            assert_eq!((img.width(), img.height()), (280, 140));
        }
        assert_eq!(server.take_requests().len(), 1);

        // A broken file is replaced, and what isn't an image isn't kept.
        std::fs::write(&path, "broken").unwrap();
        assert!(load().await.is_err());
        assert_eq!(server.take_requests().len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refuses_huge_images() {
        assert!(decode_small(b"P1 2 1 0 1").is_ok());
        let err = decode_small(b"P1 100000 1 0").unwrap_err();
        assert!(
            format!("{err:#}").to_lowercase().contains("limit"),
            "{err:#}"
        );
    }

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
