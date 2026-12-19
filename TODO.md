# TODO

In rough order of priority.

- [x] **Add to and remove from Up Next.** `n` plays an episode next, `e` adds it
      to the end and `x` removes it.
- [ ] **Archive, mark as played and star episodes.** The app shows all three but
      can't change them.
  - Marking as played can reuse `Client::update_episode_progress`.
  - Archiving and starring need the web player's requests captured first.
- [ ] **New Releases.** One list of recent episodes across all subscriptions, to
      play, queue or archive from.
- [ ] **Playback speed.**
  - mpv: set its `speed` property.
  - Native: needs time-stretching, so that voices keep their pitch.
- [ ] **Filter by name** with `/`, for podcasts and episodes.
