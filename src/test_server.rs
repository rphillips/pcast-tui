//! A stand-in for the Pocket Casts servers that records what it's sent. The
//! library's and the app's tests each include this file.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    /// Method and path, such as "POST /up_next/list".
    pub to: String,
    /// The `Authorization` header.
    pub auth: Option<String>,
    /// `Null` if there's none.
    pub body: Value,
}

#[derive(Default)]
pub struct Server {
    pub url: String,
    requests: Mutex<Vec<Request>>,
    replies: Mutex<HashMap<String, VecDeque<(u16, String)>>>,
    busy: AtomicUsize,
    overlapped: AtomicBool,
}

impl Server {
    pub async fn start() -> Arc<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = Arc::new(Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            ..Self::default()
        });
        let accepting = server.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                tokio::spawn(accepting.clone().serve(socket));
            }
        });
        server
    }

    /// Answer requests `to` this with `status` and `body`. Several replies to
    /// the same are used in turn, and the last one from then on. Anything
    /// else gets a 501.
    pub fn reply(&self, to: &str, status: u16, body: impl ToString) {
        let mut replies = self.replies.lock().unwrap();
        let queue = replies.entry(to.to_string()).or_default();
        queue.push_back((status, body.to_string()));
    }

    /// The requests since the last call, in the order they arrived.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(&mut self.requests.lock().unwrap())
    }

    /// Whether a request ever arrived before the previous one was answered.
    #[allow(dead_code)] // by the library's tests
    pub fn overlapped(&self) -> bool {
        self.overlapped.load(Ordering::SeqCst)
    }

    async fn serve(self: Arc<Self>, mut socket: TcpStream) {
        let mut data = Vec::new();
        let (head, body) = loop {
            if socket.read_buf(&mut data).await.unwrap_or(0) == 0 {
                return;
            }
            let text = String::from_utf8_lossy(&data);
            if let Some((head, body)) = text.split_once("\r\n\r\n") {
                let length = header(head, "content-length").unwrap_or("0");
                if body.len() >= length.parse().unwrap() {
                    break (head.to_string(), body.to_string());
                }
            }
        };
        if self.busy.fetch_add(1, Ordering::SeqCst) > 0 {
            self.overlapped.store(true, Ordering::SeqCst);
        }
        let (to, _) = head.split_once(" HTTP/").unwrap();
        self.requests.lock().unwrap().push(Request {
            to: to.to_string(),
            auth: header(&head, "authorization").map(Into::into),
            body: serde_json::from_str(&body).unwrap_or_default(),
        });
        let (status, reply) = self.next_reply(to);
        // Long enough for a request that doesn't wait its turn to show.
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.busy.fetch_sub(1, Ordering::SeqCst);
        let reply = format!(
            "HTTP/1.1 {status} Status\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        let _ = socket.write_all(reply.as_bytes()).await;
    }

    fn next_reply(&self, to: &str) -> (u16, String) {
        let mut replies = self.replies.lock().unwrap();
        match replies.get_mut(to) {
            Some(queue) if queue.len() > 1 => queue.pop_front().unwrap(),
            Some(queue) => queue[0].clone(),
            None => (501, format!("unexpected request: {to}")),
        }
    }
}

fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines()
        .filter_map(|line| line.split_once(": "))
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, value)| value)
}
