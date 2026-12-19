# TODO

In rough order of priority.

- [x] **Add to and remove from Up Next.** `n` plays an episode next, `e` adds it
      to the end and `x` removes it.
- [x] **Archive episodes.** `a` in an episode list, New Releases or Up Next.
- [ ] **Mark as played and star episodes.** The app shows both but can't change
      them.
  - Marking as played can reuse `Client::update_episode_progress`.
  - Starring is probably `POST /sync/update_episode_star` with `uuid`, `podcast`
    and `starred`, but check that against clients that use it.
- [x] **New Releases.** `N` lists recent episodes across all subscriptions, to play,
      queue or archive from.
- [ ] **Playback speed.**
  - mpv: set its `speed` property.
  - Native: needs time-stretching, so that voices keep their pitch.
- [ ] **Filter by name** with `/`, for podcasts and episodes.
