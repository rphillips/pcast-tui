//! Sending the user's changes: what reaches the server, in which order, and
//! what the app hears back.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

use crate::app::archive::{ArchiveUpdate, archive_worker};
use crate::app::playback::{ProgressUpdate, progress_worker};
use crate::app::up_next::up_next_worker;
use crate::test_server::Server;
use pcast_tui::pocketcasts::{Client, PlayingStatus, UpNextChange, UpNextEpisode};

const SYNC: &str = "POST /up_next/sync";
const REMOVE: &str = "POST /up_next/remove";
const LIST: &str = "POST /up_next/list";
const ARCHIVE: &str = "POST /sync/update_episodes_archive";
const PROGRESS: &str = "POST /sync/update_episode";

async fn start() -> (Arc<Server>, Arc<Client>) {
    let server = Server::start().await;
    let client = Client::with_base_url(&server.url).unwrap();
    client.set_token("token").await.unwrap();
    (server, Arc::new(client))
}

async fn next<T>(results: &mut UnboundedReceiver<T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), results.recv())
        .await
        .expect("timed out")
        .expect("the worker stopped")
}

fn episode(uuid: &str) -> UpNextEpisode {
    serde_json::from_value(json!({"uuid": uuid, "podcast": "p"})).unwrap()
}

/// Where each request went, and the episode it was about.
fn sent(server: &Server) -> Vec<(String, String)> {
    let requests = server.take_requests().into_iter();
    requests
        .map(|r| {
            let change = &r.body["upNext"]["changes"][0];
            let uuid = [
                &change["uuid"],
                &change["episodes"][0]["uuid"],
                &r.body["uuids"][0],
            ]
            .into_iter()
            .find_map(|uuid| uuid.as_str());
            (r.to, uuid.unwrap_or_default().to_string())
        })
        .collect()
}

fn expected(requests: &[(&str, &str)]) -> Vec<(String, String)> {
    let requests = requests.iter();
    requests
        .map(|(to, uuid)| (to.to_string(), uuid.to_string()))
        .collect()
}

#[tokio::test]
async fn queue_edits_are_sent_in_order() {
    let (server, client) = start().await;
    server.reply(SYNC, 200, "{}");
    server.reply(REMOVE, 200, "{}");
    server.reply(LIST, 200, json!({"episodes": [{"uuid": "first"}]}));
    server.reply(LIST, 200, json!({"episodes": [{"uuid": "second"}]}));
    let (requests, rx) = unbounded_channel();
    let (tx, mut results) = unbounded_channel();
    let worker = tokio::spawn(up_next_worker(client, rx, tx));

    // All there before the first is sent.
    let changes = vec![
        UpNextChange::PlayNext(episode("a")),
        UpNextChange::Remove(episode("b")),
        UpNextChange::Replace(vec![episode("c"), episode("a")]),
    ];
    requests.send((1, changes)).unwrap();
    requests
        .send((2, vec![UpNextChange::PlayLast(episode("d"))]))
        .unwrap();
    for (id, top) in [(1, "first"), (2, "second")] {
        let synced = next(&mut results).await;
        assert_eq!((synced.id, synced.error), (id, None));
        assert_eq!(synced.list.unwrap().episodes[0].uuid, top);
    }
    // The queue is read again after each batch.
    assert_eq!(
        sent(&server),
        expected(&[
            (SYNC, "a"),
            (REMOVE, "b"),
            (SYNC, "c"),
            (LIST, ""),
            (SYNC, "d"),
            (LIST, "")
        ])
    );
    assert!(!server.overlapped());

    drop(requests);
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn quitting_finishes_the_queue_edits() {
    let (server, client) = start().await;
    server.reply(SYNC, 200, "{}");
    server.reply(REMOVE, 500, "problem");
    let (requests, rx) = unbounded_channel();
    let (tx, _results) = unbounded_channel();
    let worker = tokio::spawn(up_next_worker(client, rx, tx));
    let edits = [
        UpNextChange::PlayNext(episode("a")),
        UpNextChange::Remove(episode("b")),
        UpNextChange::PlayLast(episode("c")),
    ];
    for (id, edit) in (1..).zip(edits) {
        requests.send((id, vec![edit])).unwrap();
    }
    drop(requests);
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
    // Without reading the queue, which nobody would see.
    assert_eq!(
        sent(&server),
        expected(&[(SYNC, "a"), (REMOVE, "b"), (SYNC, "c")])
    );
}

#[tokio::test]
async fn failed_queue_edits_are_reported() {
    let (server, client) = start().await;
    server.reply(SYNC, 500, "first problem");
    server.reply(SYNC, 500, "second problem");
    server.reply(SYNC, 200, "{}");
    server.reply(LIST, 200, json!({"episodes": [{"uuid": "now"}]}));
    server.reply(LIST, 503, "down");
    server.reply(LIST, 200, json!({"episodes": []}));
    let (requests, rx) = unbounded_channel();
    let (tx, mut results) = unbounded_channel();
    tokio::spawn(up_next_worker(client, rx, tx));

    // The other edits still go out, and the app gets the server's queue.
    let changes = ["a", "b", "c"].map(|uuid| UpNextChange::PlayLast(episode(uuid)));
    requests.send((1, changes.into())).unwrap();
    let synced = next(&mut results).await;
    let error = synced.error.unwrap();
    assert!(error.contains("first problem"), "{error}");
    assert_eq!(synced.list.unwrap().episodes[0].uuid, "now");
    assert_eq!(
        sent(&server),
        expected(&[(SYNC, "a"), (SYNC, "b"), (SYNC, "c"), (LIST, "")])
    );

    // Without one, what's on screen stays.
    requests.send((2, vec![])).unwrap();
    let synced = next(&mut results).await;
    assert!(synced.list.is_none());
    assert!(synced.error.unwrap().contains("down"));

    // It carries on afterwards.
    requests.send((3, vec![])).unwrap();
    let synced = next(&mut results).await;
    assert_eq!((synced.id, synced.error), (3, None));
    assert!(synced.list.unwrap().episodes.is_empty());
}

#[tokio::test]
async fn archive_changes_are_sent_in_order() {
    let (server, client) = start().await;
    server.reply(ARCHIVE, 200, "{}");
    server.reply(ARCHIVE, 500, "problem");
    server.reply(ARCHIVE, 200, "{}");
    let (updates, rx) = unbounded_channel();
    let (tx, mut results) = unbounded_channel();
    let worker = tokio::spawn(archive_worker(client, rx, tx));

    let changes = [("a", true), ("a", false), ("b", true)];
    for (uuid, archived) in changes {
        let update = ArchiveUpdate {
            episode_uuid: uuid.into(),
            podcast_uuid: "p".into(),
            archived,
        };
        updates.send(update).unwrap();
    }
    // One result each, in the same order.
    assert_eq!(next(&mut results).await, Ok(()));
    let error = next(&mut results).await.unwrap_err();
    assert!(error.contains("problem"), "{error}");
    assert_eq!(next(&mut results).await, Ok(()));
    let bodies: Vec<_> = server.take_requests().into_iter().map(|r| r.body).collect();
    assert_eq!(
        bodies,
        changes.map(|(uuid, archived)| {
            json!({"episodes": [{"uuid": uuid, "podcast": "p"}], "archive": archived})
        })
    );
    assert!(!server.overlapped());

    drop(updates);
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn progress_is_sent_in_order() {
    let (server, client) = start().await;
    server.reply(PROGRESS, 200, "{}");
    server.reply(PROGRESS, 500, "problem");
    server.reply(PROGRESS, 200, "{}");
    let (updates, rx) = unbounded_channel();
    let (tx, mut results) = unbounded_channel();
    let worker = tokio::spawn(progress_worker(client, rx, tx));

    let saves = [
        (65, PlayingStatus::InProgress, 2),
        (95, PlayingStatus::InProgress, 2),
        (3600, PlayingStatus::Played, 3),
    ];
    for (position, status, _) in saves {
        let update = ProgressUpdate {
            episode_uuid: "e".into(),
            podcast_uuid: "p".into(),
            position,
            duration: 3600,
            status,
            undo: None,
        };
        updates.send(update).unwrap();
    }
    // One result each, and a failure doesn't hold up the rest.
    assert_eq!(next(&mut results).await, Ok(()));
    let error = next(&mut results).await.unwrap_err();
    assert!(error.contains("problem"), "{error}");
    assert_eq!(next(&mut results).await, Ok(()));
    let bodies: Vec<_> = server.take_requests().into_iter().map(|r| r.body).collect();
    assert_eq!(
        bodies,
        saves.map(|(position, _, status)| {
            json!({"uuid": "e", "podcast": "p", "position": position, "duration": 3600, "status": status})
        })
    );
    assert!(!server.overlapped());

    drop(updates);
    tokio::time::timeout(Duration::from_secs(10), worker)
        .await
        .unwrap()
        .unwrap();
}
