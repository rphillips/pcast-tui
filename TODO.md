# TODO

In rough order of priority.

- [ ] **Mark as played and star episodes.** The app shows both but can't change
      them.
  - Marking as played can reuse `Client::update_episode_progress`.
  - Starring is probably `POST /sync/update_episode_star` with `uuid`, `podcast`
    and `starred`, but check that against clients that use it.
- [ ] **Filter by name** with `/`, for podcasts and episodes.
