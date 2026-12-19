//! Background loading of podcast cover art into terminal image protocols.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use futures::StreamExt;
use image::{DynamicImage, Rgba, RgbaImage, imageops::FilterType};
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

pub struct Loaded {
    pub target: Target,
    pub result: anyhow::Result<Protocol>,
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
) -> anyhow::Result<Protocol> {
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
) -> anyhow::Result<Protocol> {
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

fn encode(picker: &Picker, img: DynamicImage, cell_size: Size) -> anyhow::Result<Protocol> {
    picker
        .new_protocol(img, cell_size, Resize::Scale(Some(FilterType::Lanczos3)))
        .context("encoding artwork for terminal")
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
