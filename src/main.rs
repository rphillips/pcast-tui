mod app;
mod artwork;
mod config;
mod player;
#[cfg(test)]
mod test_server;

use std::sync::Arc;

use anyhow::Context;
use clap::Parser;
use ratatui_image::picker::Picker;
use tokio::sync::mpsc;

use app::App;
use pcast_tui::pocketcasts;
use player::BackendKind;

/// A terminal client for Pocket Casts.
#[derive(Debug, Parser)]
#[command(
    version,
    after_help = "Environment:\n  POCKETCASTS_EMAIL, POCKETCASTS_PASSWORD  Pocket Casts login\n\nWithout these, the login comes from ~/.config/pcast-tui/config.yaml\n(%APPDATA%\\pcast-tui\\config.yaml on Windows). It's created the first time it's needed."
)]
struct Options {
    /// Audio backend to play episodes with.
    #[arg(long, value_name = "BACKEND", value_enum, default_value_t = BackendKind::default())]
    audio: BackendKind,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let opts = Options::parse();

    let settings = config::load()?;

    eprintln!("Logging in to Pocket Casts…");
    let client = pocketcasts::Client::new()?;
    client
        .login(&settings.email, &settings.password)
        .await
        .context("login failed")?;

    let list = client
        .subscribed_podcasts()
        .await
        .context("fetching subscribed podcasts failed")?;

    // Detect the terminal's graphics protocol (kitty/sixel/iTerm2) and font
    // size. This must happen before entering the alternate screen. Fall back
    // to unicode half-blocks if the terminal doesn't answer.
    let picker = Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks());
    let font = picker.font_size();
    let art_size = app::art_size(font.width, font.height);

    let app = App::new(list.podcasts, list.folders, art_size)
        .with_speed(settings.speed)
        .with_badges(settings.new_episode_badge)
        .with_episode_images(settings.episode_images);
    let jobs = app.artwork_jobs();

    let client = Arc::new(client);
    let picker = Arc::new(picker);
    let (tx, rx) = mpsc::unbounded_channel();
    let loader = tokio::spawn(artwork::load_all(
        client.clone(),
        picker.clone(),
        art_size,
        jobs,
        tx,
    ));

    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal, rx, client, opts.audio, picker).await;
    ratatui::restore();

    loader.abort();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;
    use clap::error::ErrorKind;

    fn parse(args: &[&str]) -> Result<Options, clap::Error> {
        Options::try_parse_from(std::iter::once("pcast-tui").chain(args.iter().copied()))
    }

    #[test]
    fn cli_is_well_formed() {
        Options::command().debug_assert();
    }

    #[test]
    fn parses_audio_flag() {
        assert_eq!(parse(&[]).unwrap().audio, BackendKind::Mpv);
        assert_eq!(parse(&["--audio", "mpv"]).unwrap().audio, BackendKind::Mpv);
        assert_eq!(parse(&["--audio=mpv"]).unwrap().audio, BackendKind::Mpv);

        let kind = |args: &[&str]| parse(args).unwrap_err().kind();
        assert_eq!(kind(&["--audio"]), ErrorKind::InvalidValue);
        assert_eq!(kind(&["--audio", "vlc"]), ErrorKind::InvalidValue);
        assert_eq!(kind(&["--audoi=mpv"]), ErrorKind::UnknownArgument);
        assert_eq!(kind(&["--help"]), ErrorKind::DisplayHelp);
    }
}
