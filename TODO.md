# TODO

In rough order of priority.

- [ ] **Add to and remove from Up Next.** The queue can be reordered, but an
      episode can't be added without playing it, or removed.
  - Suggested keys: `n` play next, `e` add to the end, `x` remove.
  - The API client already has `UpNextChange::PlayNext` and `Remove`. Adding to
    the end still needs a request, or `Replace` with the whole queue.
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
