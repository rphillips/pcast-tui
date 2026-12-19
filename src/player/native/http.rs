//! An episode's audio file over HTTP, as a blocking reader for the decoder.
//!
//! Data is requested only as it's read, so a paused episode stops
//! downloading. Seeking, and picking up after a dropped connection, use
//! range requests; from a server without those, the part before the current
//! position is downloaded again and skipped.

use std::future::Future;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::Duration;

use pcast_tui::pocketcasts::USER_AGENT;
use reqwest::header::{ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Response, StatusCode, Url};
use symphonia::core::io::MediaSource;
use tokio::runtime::Handle;
use tokio::sync::watch;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for response headers or for the next piece of the file.
const READ_TIMEOUT: Duration = Duration::from_secs(20);
/// Waits between attempts to get a lost connection back.
const RETRY_DELAYS: [Duration; 6] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
];
/// Retries when first opening a file, where someone is waiting to hear why
/// it won't play.
const OPEN_RETRIES: usize = 2;
/// Podcast URLs often go through a chain of analytics redirects.
const MAX_REDIRECTS: usize = 20;
/// Read through short forward seeks rather than making a new request.
const MAX_READ_THROUGH: u64 = 256 * 1024;

pub fn client() -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::limited(MAX_REDIRECTS))
        .build()
}

pub struct HttpSource {
    http: reqwest::Client,
    runtime: Handle,
    /// Becomes true when playback is stopped.
    cancel: watch::Receiver<bool>,
    url: Url,
    /// Where redirects led, so later requests go straight there.
    resolved: Option<Url>,
    len: Option<u64>,
    ranges: bool,
    content_type: Option<String>,

    /// Offset of the next byte to return.
    pos: u64,
    body: Option<Response>,
    /// Bytes of `body` to discard before `pos`.
    skip: u64,
    chunk: Vec<u8>,
    /// How much of `chunk` has been returned.
    chunk_pos: usize,
    /// Attempts since data last arrived, and how many to make.
    retries: usize,
    max_retries: usize,
}

enum Failure {
    /// Trying again may help.
    Temporary(String),
    Permanent(String),
    Cancelled,
}

impl HttpSource {
    /// Request the file. Fails if it can't be fetched.
    pub fn open(
        http: reqwest::Client,
        runtime: Handle,
        cancel: watch::Receiver<bool>,
        url: &str,
    ) -> io::Result<Self> {
        let url = Url::parse(url).map_err(|e| io::Error::other(format!("bad audio URL: {e}")))?;
        let mut source = Self {
            http,
            runtime,
            cancel,
            url,
            resolved: None,
            len: None,
            ranges: false,
            content_type: None,
            pos: 0,
            body: None,
            skip: 0,
            chunk: Vec::new(),
            chunk_pos: 0,
            retries: 0,
            max_retries: OPEN_RETRIES,
        };
        while source.body.is_none() {
            source.connect()?;
        }
        source.max_retries = RETRY_DELAYS.len();
        Ok(source)
    }

    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// The file name extension in the URL, if any.
    pub fn extension(&self) -> Option<&str> {
        let name = self.url.path().rsplit('/').next()?;
        name.rsplit_once('.').map(|(_, ext)| ext)
    }

    /// Run `future`, giving up after `timeout` or when playback stops.
    fn block_on<T>(
        &mut self,
        timeout: Duration,
        future: impl Future<Output = reqwest::Result<T>>,
    ) -> Result<T, Failure> {
        let cancel = &mut self.cancel;
        self.runtime.block_on(async {
            tokio::select! {
                biased;
                // An error means the player is gone, which also cancels.
                _ = cancel.wait_for(|&cancelled| cancelled) => Err(Failure::Cancelled),
                result = tokio::time::timeout(timeout, future) => match result {
                    Ok(Ok(value)) => Ok(value),
                    Ok(Err(err)) => Err(Failure::Temporary(describe(&err))),
                    Err(_) => Err(Failure::Temporary("the server stopped responding".into())),
                },
            }
        })
    }

    /// Wait before another attempt, or fail if there have been enough.
    fn retry_after(&mut self, failure: Failure) -> io::Result<()> {
        let message = match failure {
            Failure::Cancelled => return Err(cancelled()),
            Failure::Permanent(message) => return Err(io::Error::other(message)),
            Failure::Temporary(message) => message,
        };
        if self.retries >= self.max_retries {
            return Err(io::Error::other(message));
        }
        let delay = RETRY_DELAYS[self.retries];
        self.retries += 1;
        let wait = async {
            tokio::time::sleep(delay).await;
            Ok(())
        };
        match self.block_on(delay * 2, wait) {
            Err(Failure::Cancelled) => Err(cancelled()),
            _ => Ok(()),
        }
    }

    /// Try once to request the file from `pos` on, waiting if that fails.
    fn connect(&mut self) -> io::Result<()> {
        let url = self.resolved.as_ref().unwrap_or(&self.url).clone();
        let request = self
            .http
            .get(url)
            .header(RANGE, format!("bytes={}-", self.pos))
            // Offsets must be those of the file itself.
            .header(ACCEPT_ENCODING, "identity")
            .send();
        match self
            .block_on(READ_TIMEOUT, request)
            .and_then(|response| self.accept(response))
        {
            Ok(()) => Ok(()),
            // The address a redirect gave may have expired: start over
            // from the original one.
            Err(Failure::Permanent(_)) if self.resolved.take().is_some() => Ok(()),
            Err(failure) => self.retry_after(failure),
        }
    }

    fn accept(&mut self, response: Response) -> Result<(), Failure> {
        let status = response.status();
        let header = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
        if status == StatusCode::PARTIAL_CONTENT {
            let (start, len) = header(CONTENT_RANGE)
                .and_then(parse_content_range)
                .ok_or_else(|| Failure::Permanent("bad range in the server's reply".into()))?;
            if start != self.pos {
                return Err(Failure::Permanent("the server sent the wrong range".into()));
            }
            self.ranges = true;
            self.len = len.or(self.len);
            self.skip = 0;
        } else if status == StatusCode::OK {
            // The whole file, from the start.
            self.ranges = header(ACCEPT_RANGES) == Some("bytes");
            self.len = response.content_length().or(self.len);
            self.skip = self.pos;
        } else if status == StatusCode::RANGE_NOT_SATISFIABLE && self.pos > 0 {
            // The file is shorter than we were told.
            self.len = Some(self.pos);
            return Ok(());
        } else if status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT
        {
            return Err(Failure::Temporary(format!("the server replied {status}")));
        } else {
            return Err(Failure::Permanent(format!("the server replied {status}")));
        }
        self.content_type = header(CONTENT_TYPE).map(str::to_string);
        self.resolved = Some(response.url().clone());
        self.body = Some(response);
        Ok(())
    }

    /// Drop the connection; the next read makes a new one.
    fn disconnect(&mut self) {
        self.body = None;
        self.skip = 0;
        self.chunk.clear();
        self.chunk_pos = 0;
    }

    /// Make `chunk` hold the bytes at `pos`. Returns false at the end.
    fn next_chunk(&mut self) -> io::Result<bool> {
        loop {
            if self.len.is_some_and(|len| self.pos >= len) {
                return Ok(false);
            }
            let Some(mut body) = self.body.take() else {
                self.connect()?;
                continue;
            };
            match self.block_on(READ_TIMEOUT, body.chunk()) {
                Ok(Some(bytes)) => {
                    self.body = Some(body);
                    self.retries = 0;
                    let skipped = self.skip.min(bytes.len() as u64);
                    self.skip -= skipped;
                    self.chunk = bytes.into();
                    self.chunk_pos = skipped as usize;
                    if self.chunk_pos < self.chunk.len() {
                        return Ok(true);
                    }
                }
                // Without a length, the end of the reply is the end.
                Ok(None) if self.len.is_none() => {
                    self.len = Some(self.pos);
                }
                Ok(None) => {
                    self.disconnect();
                    self.retry_after(Failure::Temporary("the connection was cut off".into()))?;
                }
                Err(failure) => {
                    self.disconnect();
                    self.retry_after(failure)?;
                }
            }
        }
    }
}

impl Read for HttpSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || (self.chunk_pos == self.chunk.len() && !self.next_chunk()?) {
            return Ok(0);
        }
        let available = &self.chunk[self.chunk_pos..];
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.chunk_pos += n;
        self.pos += n as u64;
        Ok(n)
    }
}

impl Seek for HttpSource {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.pos.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len.and_then(|len| len.checked_add_signed(delta)),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek out of range"))?;

        let buffered = (self.chunk.len() - self.chunk_pos) as u64;
        match target.checked_sub(self.pos) {
            Some(ahead) if ahead <= buffered => self.chunk_pos += ahead as usize,
            Some(ahead) if self.body.is_some() && ahead <= MAX_READ_THROUGH => {
                self.chunk_pos = self.chunk.len();
                self.skip += ahead - buffered;
            }
            _ => self.disconnect(),
        }
        self.pos = target;
        Ok(target)
    }
}

impl MediaSource for HttpSource {
    fn is_seekable(&self) -> bool {
        self.ranges && self.len.is_some()
    }

    fn byte_len(&self) -> Option<u64> {
        self.len
    }
}

fn cancelled() -> io::Error {
    // Not `Interrupted`, which readers retry.
    io::Error::other("playback stopped")
}

/// The start and total length in `bytes 0-99/1234`.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (range, len) = value.strip_prefix("bytes ")?.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    Some((start.trim().parse().ok()?, len.trim().parse().ok()))
}

/// What went wrong, without the URL: these are long, and may carry keys.
fn describe(err: &reqwest::Error) -> String {
    if err.is_timeout() {
        return "the server stopped responding".into();
    }
    // The innermost cause is the useful part ("Connection refused").
    let mut cause: &dyn std::error::Error = err;
    while let Some(source) = cause.source() {
        cause = source;
    }
    if err.is_connect() {
        format!("couldn't connect: {cause}")
    } else if err.is_redirect() {
        "too many redirects".into()
    } else {
        format!("download failed: {cause}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_content_range() {
        assert_eq!(parse_content_range("bytes 5-99/100"), Some((5, Some(100))));
        assert_eq!(parse_content_range("bytes 0-99/*"), Some((0, None)));
        assert_eq!(parse_content_range("bytes */100"), None);
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }
}
