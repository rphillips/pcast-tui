# pcast-tui

A terminal client for [Pocket Casts](https://pocketcasts.com). Browse your
subscribed podcasts by cover art, play episodes, and manage Up Next. Playback
progress is saved to your account.

It uses the unofficial API behind the Pocket Casts web player, and isn't
affiliated with Pocket Casts.

![Grid of podcast covers and folders, with the current episode at the bottom](contrib/screenshots/screenshot1.png)

## Supported targets

| Target | Platform | Release binary | `--audio mpv` | `--audio native` | Native output |
|---|---|:---:|:---:|:---:|---|
| `x86_64-unknown-linux-musl` | Linux x86-64, static | ✅ | ✅ | ❌ | – |
| `aarch64-unknown-linux-musl` | Linux ARM64, static | ✅ | ✅ | ❌ | – |
| `x86_64-unknown-linux-gnu` | Linux x86-64, glibc | from source | ✅ | ✅ | PulseAudio or PipeWire |
| `aarch64-unknown-linux-gnu` | Linux ARM64, glibc | from source | ✅ | ✅ | PulseAudio or PipeWire |
| `x86_64-pc-windows-msvc` | Windows x86-64 | ✅ | ✅ | ✅ | WASAPI |
| `aarch64-apple-darwin` | macOS 14.2+, Apple silicon | ✅ | ✅ | ✅ | Core Audio |

Intel Macs aren't supported.

## Audio backends

Choose one with `--audio`. The default is `mpv`.

| | `mpv` | `native` |
|---|---|---|
| Needs | [mpv](https://mpv.io) on your `PATH` | nothing else installed |
| MP3, AAC (M4A), Ogg Vorbis, FLAC, WAV | ✅ | ✅ |
| Opus | ✅ | ❌ |

- On Linux, `native` needs a running PulseAudio or PipeWire server (with
  PipeWire's PulseAudio support). On systems with only ALSA, use `mpv`.
- If your `mpv.conf` sets `keep-open=yes`, mpv pauses at the end of an episode
  instead of finishing it, so Up Next doesn't advance.

## Install

Download a binary from the
[releases page](https://github.com/rphillips/pcast-tui/releases), or build from
source with the Rust version in `rust-toolchain.toml`:

```sh
cargo build --release
```

The macOS binary isn't signed with an Apple developer certificate. If macOS
blocks it after a download, clear the quarantine flag:

```sh
xattr -d com.apple.quarantine pcast-tui
```

## Usage

Set your Pocket Casts login in the environment, then run it:

```sh
export POCKETCASTS_EMAIL='you@example.com'
export POCKETCASTS_PASSWORD='...'
pcast-tui
pcast-tui --audio native
```

Cover art looks best in a terminal with kitty, Sixel or iTerm2 graphics. Others
get a rougher version drawn with block characters.

### Keys

| Key | Action |
|---|---|
| Arrows or `h` `j` `k` `l` | Move |
| `PgUp` `PgDn` `Home` `End` `g` `G` | Move by page, or to the first or last item |
| `Enter` | Open a folder or podcast, or play an episode |
| `Space` | Play or pause |
| `←` `→` | Skip back 10 seconds, or ahead 30 (in the episode list and Up Next) |
| `Shift`+`←` `→` | The same, from any screen |
| `Esc` or `Backspace` | Go back |
| `u` | Show or hide Up Next |
| `Shift`+`↑` `↓`, or `K` `J` | Reorder Up Next |
| `A` | Show or hide archived episodes |
| `r` | Refresh the episode list or Up Next |
| `q` or `Ctrl`+`C` | Quit |

## Development

```sh
cargo test
cargo test -- --ignored   # also needs mpv and a working audio output
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo fmt --all --check
```

For pull requests and pushes to `main`, CI runs the tests on Linux, Windows and
macOS and builds the release binaries. Pushing a `v*` tag publishes the binaries
as a GitHub release.
