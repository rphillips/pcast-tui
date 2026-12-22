# AGENTS.md

Guidance for coding agents working on pcast-tui, a terminal client for the
unofficial Pocket Casts API, written in Rust. `README.md` describes it for
users; `TODO.md` lists the planned work.

## Commands

The toolchain is pinned in `rust-toolchain.toml`. On NixOS, `nix develop` gives
the same environment.

```sh
cargo fmt --all --check
cargo clippy --all-targets --all-features --locked -- -D warnings
timeout -k 2 120 cargo test --locked
```

CI runs exactly these three (`.github/workflows/lint.yml` and `test.yml`), so
run them all before calling a change done.

- Once built, the whole test suite takes a few seconds. If it runs much longer,
  something hangs: stop it rather than wait. The time limit above also covers
  the build, so after a dependency change, build first with
  `cargo test --locked --no-run`. Don't add stress loops or slow tests.
- `cargo test -- --ignored` also plays audio through mpv and the native backend.
  It needs mpv and a working audio output, so it's only run by hand.
- `SHOW=1 cargo test <name> -- --nocapture` prints the screens that a test
  draws.
- Don't make release builds just to check a change: with LTO they're slow.

## Layout

| Path | What it is |
|---|---|
| `src/pocketcasts/` | The API client, a library (`src/lib.rs`): login and fresh tokens (`auth.rs`), requests (`client.rs`), episodes, Up Next |
| `src/main.rs` | Options, login, then the app |
| `src/app.rs` | `App`: its state, the run loop, keys and shared helpers |
| `src/app/*.rs` | One file per screen or feature: `grid`, `episodes`, `new_releases`, `up_next`, `info`, `help`, `playback`, `archive`, `played`, `sort`, `notes`, `episode_art` |
| `src/app/tests.rs`, `src/app/tests/` | Tests of the app, with shared helpers in `tests.rs` |
| `src/player/` | Audio: `mpv.rs`, and `native/` (decoding, buffering, speed, output) |
| `src/artwork.rs` | Loading cover art into terminal images |
| `src/config.rs` | The config file and environment variables |
| `src/test_server.rs` | A fake Pocket Casts server for tests |

## How the app works

- **Only the run loop changes `App`.** `App::run` in `src/app.rs` hands out
  queued work, draws, then waits in one `tokio::select!` for a key, a result, a
  player event or a cover.
- **Key handlers never do I/O.** They update the state and queue work in fields
  such as `player_requests`, `progress_updates`, `up_next.changes`,
  `archive.unsent` and `pending_fetches`. The run loop sends it. This is what
  lets tests run without a network or a player.
- **Changes to the user's account keep their order.** Progress saves (and
  played marks), Up Next edits and archive changes each have one worker that
  sends one at a time. Use the same pattern for any new change: show it at
  once, send it through a worker, and take it back if it fails.
- **Quitting** sends what hasn't been confirmed, for at most 3 seconds.
- **Nothing may block the run loop.** Decode and resize images with
  `spawn_blocking`. The native audio backend uses its own threads.
- **The native backend only exists on some platforms.** The conditions in
  `Cargo.toml` and `src/player/mod.rs` must stay the same. The static musl
  builds have only the mpv backend.

## The Pocket Casts API

- It's unofficial and undocumented. Before using a request the app doesn't
  make yet, check its shape in open-source clients, for example with
  `gh api search/code`. play.pocketcasts.com refuses automated fetches; don't
  try to get around that.
- Test new requests against `src/test_server.rs`: the tests check what's sent
  and how replies are handled, including errors.

## Security and privacy

- **Never log, print or show the user's password or token**, including in
  error messages. A config parse error mustn't quote the file, because it may
  contain the password. `config.rs` has tests for this.
- The config file is created with mode 0600, and the app warns if others can
  read it. Keep both.
- Don't read or commit `.env` or a real config file.
- HTTPS uses the system's certificates (reqwest with
  `rustls-platform-verifier`). Don't add certificates or turn checking off.

## Adding a key or screen

A new key touches several places. Check all of them:

1. The screen's key handler, such as `handle_episode_key`.
2. Its footer hints. `fitting_help` picks the longest hint that fits, so add a
   shorter one when the new hint doesn't fit at 80 columns.
3. The `?` help in `src/app/help.rs`. It must fit an 80x24 terminal without
   scrolling, which a test checks.
4. The key table in `README.md`.
5. Tests: press the key and check the state, the queued work and the screen.

## Tests

- App tests use the helpers in `src/app/tests.rs`: `library()`, `press`,
  `draw`, `loaded`, `server_queue`, `send_saves`, `send_archives` and so on.
  They act like the run loop without starting it.
- Put a test with the feature it tests, under `src/app/tests/`.
- Tests that send requests use `test_server.rs` and `tokio::test`.

## Style

- Each module starts with a `//!` comment saying what it's for. Comments
  explain why, in plain English. Keep them in step with the code.
- Prefer small changes that follow the existing patterns over new
  abstractions.
- The licence is MPL-2.0. Non-Rust files such as workflows have an
  `SPDX-License-Identifier: MPL-2.0` line.
- Commit or push only when asked.
