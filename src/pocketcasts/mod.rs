//! Minimal client for the (unofficial) Pocket Casts API.

mod auth;
mod client;
mod episodes;
mod error;
mod models;
mod up_next;

pub use client::{Client, DEFAULT_BASE_URL, USER_AGENT, artwork_url};
pub use episodes::{Episode, NewRelease, PlayingStatus};
pub use error::{Error, Result};
pub use models::{Folder, LoginResponse, Podcast, PodcastList};
pub use up_next::{UpNextChange, UpNextEpisode, UpNextList, UpNextProgress};
