# TODO

In rough order of priority.

## Features

- [ ] **Filter by name** with `/`, for the cover grid and episode lists.
  - Share the code of the three episode lists first (see Cleanups), so that
    filtering only needs writing once.
- [ ] **Star episodes** with `*` in episode lists. The app shows stars but
      can't change them.
  - Probably `POST /sync/update_episode_star` with `uuid`, `podcast` and
    `star`, but check it against an open-source client that uses it.
- [ ] **Skip intros and outros**, using each podcast's "skip first" and "skip
      last" times from the user's account. The app loads them
      (`auto_start_from`, `auto_skip_last`) but doesn't use them.
- [ ] **Remember where you were**: on restart, open the screen and podcast that
      were open last, rather than the cover grid.
- [ ] **Search for podcasts and subscribe.** A bigger job.
- [ ] **Licence notices in the release downloads.** The archives hold only the
      program: add `LICENSE.md` and the notices of the libraries built into it.

## Cleanups

- [ ] **Share code between the three episode lists** (episodes, New Releases,
      Up Next): selection and scrolling, "loading" and "empty" messages, and
      date formatting.
  - Keep your place when pressing `r` in an episode list, as New Releases
    does.
- [ ] **Retry failed "played" saves.** If the save at the end of an episode
      fails, nothing follows it, so the episode stays in progress in the user's
      account.
- [ ] Write the check for which platforms have the native player once, instead
      of four times in `src/player/mod.rs`.
- [ ] Use the shared fake server in `src/test_server.rs` for the login tests in
      `src/pocketcasts/auth.rs`.
- [ ] Remove the model fields that are never used: `description`, `color` and
      `podcasts_sort_type`.
