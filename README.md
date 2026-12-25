# pcast-tui

A terminal client for [Pocket Casts](https://pocketcasts.com). Browse your
subscribed podcasts by cover art, play episodes, and manage Up Next. Playback
progress is saved to your account.

It uses the unofficial API behind the Pocket Casts web player, and isn't
affiliated with Pocket Casts.

![Grid of podcast covers and folders, with the current episode at the bottom](contrib/screenshots/screenshot1.png)

![Episodes of a podcast, sorted oldest first, next to its cover art](contrib/screenshots/screenshot2.png)

![New Releases](contrib/screenshots/screenshot3.png)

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

## Configuration

`pcast-tui` needs your Pocket Casts email and password. Put them in a config
file or in environment variables.

### Config file

Run `pcast-tui` once without a login and it creates the file, readable only by
you on Linux and macOS:

| Platform | Config file |
|---|---|
| Linux, macOS | `~/.config/pcast-tui/config.yaml` (or under `$XDG_CONFIG_HOME`, if set) |
| Windows | `%APPDATA%\pcast-tui\config.yaml` |

Fill in both values, then run `pcast-tui` again:

```yaml
email: 'you@example.com'
password: 'your password'
```

Keep the single quotes, so that special characters such as `#` and `:` work. If
your password contains a single quote, write it twice: `'it''s'`.

The password is stored as plain text, so keep this file out of backups and
dotfiles repositories that others can read. If you create the file yourself,
make it private with `chmod 600 ~/.config/pcast-tui/config.yaml`.

### Playback speed

To always start at another speed, add it to the config file:

```yaml
speed: 1.3
```

It can be from 0.5 to 3. Voices keep their normal pitch with both audio
backends.

### Environment variables

| Variable | Value |
|---|---|
| `POCKETCASTS_EMAIL` | Your Pocket Casts email |
| `POCKETCASTS_PASSWORD` | Your Pocket Casts password |

In bash or zsh:

```sh
export POCKETCASTS_EMAIL='you@example.com'
export POCKETCASTS_PASSWORD='your password'
pcast-tui
```

In PowerShell:

```powershell
$env:POCKETCASTS_EMAIL = 'you@example.com'
$env:POCKETCASTS_PASSWORD = 'your password'
pcast-tui
```

Environment variables take precedence over the config file, each on its own. For
example, you can keep the email in the file and set only the password in the
environment.

## Usage

```sh
pcast-tui                  # play with mpv
pcast-tui --audio native   # play with the built-in backend
```

Cover art looks best in a terminal with kitty, Sixel or iTerm2 graphics. Others
get a rougher version drawn with block characters.

### Tested terminals

I've tested pcast-tui in these terminals on macOS and Linux, and they work:

- [Ghostty](https://ghostty.org)
- [tmux](https://github.com/tmux/tmux) inside Ghostty
- [WezTerm](https://wezterm.org)

### New episodes

A cyan dot on a podcast's cover means that you haven't started, played or
archived its latest episode. Folders have one if any podcast in them does.

Press `*` on the cover grid to turn the dots off or on until you quit. To start
with them off, add this to the config file:

```yaml
new_episode_badge: false
```

### Episode images

Many episodes have an image of their own. The episode list and an episode's page
show it instead of the podcast's cover, if the terminal is at least 70 columns
wide.

These images come from the podcast's own servers, which can see your IP address,
as they can when you play an episode. To only use covers from Pocket Casts, add
this to the config file:

```yaml
episode_images: false
```

### Keys

Press `?` in the app to see the keys for the current view.

| Key | Action |
|---|---|
| `?` | Show or close the keyboard shortcuts |
| Arrows or `h` `j` `k` `l` | Move, or scroll an episode's page |
| `PgUp` `PgDn` `Home` `End` `g` `G` | Move by page, or to the first or last item |
| `Enter` | Open the selected folder or podcast, or play the selected episode now. What was playing becomes next in Up Next |
| `i` | Open the selected episode's page, with its details and show notes, or close it |
| `Space` | Play or pause the episode in the bar at the bottom, whatever is selected |
| `←` `→` | Skip back 10 seconds, or ahead 30 (except on the cover grid) |
| `Shift`+`←` `→` | The same, from any screen |
| `]` `[` | Play faster or slower, in steps of 0.1 from 0.5x to 3x |
| `\` | Play at normal speed |
| `Esc` or `Backspace` | Go back |
| `N` | Show or hide New Releases: recent episodes of all your podcasts |
| `u` | Show or hide Up Next |
| `n` | Add the episode to Up Next, to play next |
| `e` | Add the episode to the end of Up Next |
| `x` | Remove the episode from Up Next |
| `Shift`+`↑` `↓`, or `K` `J` | Reorder Up Next |
| `a` | Archive the episode, which also removes it from Up Next. In a podcast's episode list or on an episode's page, unarchives an archived one |
| `m` | Mark the episode as played, which also removes it from Up Next, or a played one as unplayed |
| `s` | Sort by the next order. Podcasts: your Pocket Casts order, name, latest episode, date added. Episodes: newest first, oldest first, longest first, title (New Releases: podcast) |
| `S` | Reverse the sort order |
| `A` | Show or hide archived episodes |
| `*` | Show or hide the new episode dots on the cover grid |
| `r` | Refresh the episode list, New Releases or Up Next. On an episode's page, retry show notes that didn't load |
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

## License

[Mozilla Public License 2.0](LICENSE.md)
