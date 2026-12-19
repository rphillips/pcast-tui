//! Adds the user's token to requests, and logs in again when it expires.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use http::Extensions;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Request, Response, StatusCode};
use reqwest_middleware::{Middleware, Next};
use tokio::sync::RwLock;

use super::client::check;
use super::error::{Error, Result};
use super::models::{LoginRequest, LoginResponse};

/// Log in again at most this often, so that a changed password or an account
/// the API keeps refusing doesn't cause a stream of logins.
const RELOGIN_INTERVAL: Duration = Duration::from_secs(60);

pub(super) struct Auth {
    /// Has no middleware: a login must not wait for another login.
    http: reqwest::Client,
    login_url: String,
    state: RwLock<State>,
}

#[derive(Default)]
struct State {
    token: Option<Token>,
    /// For logging in again once the token expires.
    credentials: Option<Credentials>,
    /// When the API last answered a login, whether or not it accepted it.
    last_login: Option<Instant>,
}

#[derive(Clone)]
struct Token {
    header: HeaderValue,
    /// Goes up with every new token.
    generation: u64,
}

#[derive(Clone)]
struct Credentials {
    email: String,
    password: String,
}

impl Auth {
    pub fn new(http: reqwest::Client, base_url: &str) -> Self {
        Self {
            http,
            login_url: format!("{base_url}/user/login"),
            state: RwLock::default(),
        }
    }

    pub async fn has_token(&self) -> bool {
        self.state.read().await.token.is_some()
    }

    /// Use a token without knowing the credentials for another.
    pub async fn set_token(&self, token: &str) -> Result<()> {
        let mut state = self.state.write().await;
        state.store(token)?;
        state.credentials = None;
        state.last_login = None;
        Ok(())
    }

    pub async fn login(&self, email: &str, password: &str) -> Result<LoginResponse> {
        let mut state = self.state.write().await;
        let credentials = Credentials {
            email: email.into(),
            password: password.into(),
        };
        let resp = self.request_token(&credentials, &mut state).await?;
        state.credentials = Some(credentials);
        Ok(resp)
    }

    async fn request_token(
        &self,
        credentials: &Credentials,
        state: &mut State,
    ) -> Result<LoginResponse> {
        let body = LoginRequest {
            email: &credentials.email,
            password: &credentials.password,
            scope: "webplayer",
        };
        // If it never gets through, there's no harm in trying again soon.
        let resp = self.http.post(&self.login_url).json(&body).send().await?;
        state.last_login = Some(Instant::now());
        let resp: LoginResponse = check(resp).await?.json().await?;
        state.store(&resp.token)?;
        Ok(resp)
    }

    /// Get a token to replace the one of `generation`, which the API has
    /// refused. Returns `None` if that isn't possible, or was tried only
    /// just now.
    ///
    /// Other requests wait meanwhile, and then use the new token, so there's
    /// one login however many requests are refused together.
    async fn renew(&self, generation: u64) -> Result<Option<Token>> {
        let mut state = self.state.write().await;
        if state
            .token
            .as_ref()
            .is_some_and(|t| t.generation != generation)
        {
            return Ok(state.token.clone());
        }
        if state
            .last_login
            .is_some_and(|at| at.elapsed() < RELOGIN_INTERVAL)
        {
            return Ok(None);
        }
        // Cloned, not taken: this may be cancelled while logging in.
        let Some(credentials) = state.credentials.clone() else {
            return Ok(None);
        };
        self.request_token(&credentials, &mut state)
            .await
            .map_err(|err| Error::SessionExpired(Box::new(err)))?;
        Ok(state.token.clone())
    }
}

impl State {
    fn store(&mut self, token: &str) -> Result<()> {
        let mut header =
            HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| Error::InvalidToken)?;
        // Keep it out of debug output.
        header.set_sensitive(true);
        let generation = self.token.as_ref().map_or(0, |t| t.generation + 1);
        self.token = Some(Token { header, generation });
        Ok(())
    }
}

/// Sends requests with the token, and once more with a new one if the API
/// refuses it.
pub(super) struct Reauth(pub Arc<Auth>);

#[async_trait]
impl Middleware for Reauth {
    async fn handle(
        &self,
        mut req: Request,
        extensions: &mut Extensions,
        next: Next<'_>,
    ) -> reqwest_middleware::Result<Response> {
        let token = self.0.state.read().await.token.clone();
        let token = token.ok_or_else(|| into_middleware(Error::NotAuthenticated))?;
        // Streamed bodies can't be cloned, and so aren't sent again.
        let retry = req.try_clone();
        req.headers_mut().insert(AUTHORIZATION, token.header);

        let resp = next.clone().run(req, extensions).await?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            return Ok(resp);
        }
        let Some(mut retry) = retry else {
            return Ok(resp);
        };
        // A refused request had no effect, so it's safe to repeat.
        match self.0.renew(token.generation).await {
            Ok(Some(token)) => {
                retry.headers_mut().insert(AUTHORIZATION, token.header);
                next.run(retry, extensions).await
            }
            Ok(None) => Ok(resp),
            Err(err) => Err(into_middleware(err)),
        }
    }
}

/// `From<reqwest_middleware::Error>` for `Error` turns it back.
fn into_middleware(err: Error) -> reqwest_middleware::Error {
    reqwest_middleware::Error::middleware(err)
}

#[cfg(test)]
mod tests {
    use super::super::{Client, PlayingStatus};
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// A stand-in for the API. Logins hand out "token-1", "token-2" and so
    /// on, and other requests need the token in `valid`.
    #[derive(Default)]
    struct Api {
        valid: Mutex<String>,
        refuse_logins: Mutex<bool>,
        logins: Mutex<usize>,
        /// Path and token of each other request.
        requests: Mutex<Vec<(String, String)>>,
    }

    impl Api {
        async fn start() -> (Arc<Self>, Client) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                Client::with_base_url(format!("http://{}", listener.local_addr().unwrap()))
                    .unwrap();
            let api = Arc::new(Self::default());
            tokio::spawn({
                let api = api.clone();
                async move {
                    while let Ok((socket, _)) = listener.accept().await {
                        tokio::spawn(api.clone().serve(socket));
                    }
                }
            });
            (api, client)
        }

        async fn serve(self: Arc<Self>, mut socket: TcpStream) {
            let mut request = Vec::new();
            let (head, body) = loop {
                if socket.read_buf(&mut request).await.unwrap_or(0) == 0 {
                    return;
                }
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = header(head, "content-length").unwrap_or("0");
                    if body.len() >= length.parse().unwrap() {
                        break (head.to_string(), body.to_string());
                    }
                }
            };
            let path = head.split(' ').nth(1).unwrap();
            let (status, reply) = self.reply(path, &head, &body);
            // Let requests made together overlap.
            tokio::time::sleep(Duration::from_millis(20)).await;
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            );
            let _ = socket.write_all(reply.as_bytes()).await;
        }

        fn reply(&self, path: &str, head: &str, body: &str) -> (&'static str, String) {
            let refused = ("401 Unauthorized", "Unauthorized".to_string());
            if path == "/user/login" {
                assert!(body.contains("me@example.com") && body.contains("secret"));
                assert_eq!(header(head, "authorization"), None);
                let mut logins = self.logins.lock().unwrap();
                *logins += 1;
                if *self.refuse_logins.lock().unwrap() {
                    return refused;
                }
                let token = format!("token-{logins}");
                *self.valid.lock().unwrap() = token.clone();
                return ("200 OK", format!(r#"{{"token":"{token}","uuid":"u"}}"#));
            }
            let token = header(head, "authorization").unwrap();
            let token = token.strip_prefix("Bearer ").unwrap().to_string();
            let valid = token == *self.valid.lock().unwrap();
            self.requests.lock().unwrap().push((path.into(), token));
            if valid {
                ("200 OK", r#"{"podcasts":[],"folders":[]}"#.into())
            } else {
                refused
            }
        }

        fn expire(&self) {
            *self.valid.lock().unwrap() = "another".into();
        }

        fn logins(&self) -> usize {
            *self.logins.lock().unwrap()
        }
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines()
            .filter_map(|line| line.split_once(": "))
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| value)
    }

    /// Pretend that the last login was a while ago.
    async fn age_login(client: &Client) {
        client.auth.state.write().await.last_login = None;
    }

    fn is_refused(err: &Error) -> bool {
        matches!(err, Error::Api { status, .. } if *status == StatusCode::UNAUTHORIZED)
    }

    async fn save(client: &Client) -> Result<()> {
        client
            .update_episode_progress("e", "p", 1, 2, PlayingStatus::InProgress)
            .await
    }

    #[tokio::test]
    async fn logs_in_again_when_the_token_expires() {
        let (api, client) = Api::start().await;
        client.login("me@example.com", "secret").await.unwrap();
        client.subscribed_podcasts().await.unwrap();
        assert_eq!(api.logins(), 1);

        api.expire();
        age_login(&client).await;
        api.requests.lock().unwrap().clear();
        save(&client).await.unwrap();
        assert_eq!(api.logins(), 2);
        // The same request again, with the new token.
        let path = "/sync/update_episode".to_string();
        assert_eq!(
            *api.requests.lock().unwrap(),
            [(path.clone(), "token-1".into()), (path, "token-2".into())]
        );

        // Which is kept.
        save(&client).await.unwrap();
        assert_eq!(api.logins(), 2);
    }

    #[tokio::test]
    async fn requests_share_one_login() {
        let (api, client) = Api::start().await;
        client.login("me@example.com", "secret").await.unwrap();
        api.expire();
        age_login(&client).await;
        let (a, b, c) = tokio::join!(save(&client), save(&client), client.subscribed_podcasts());
        a.unwrap();
        b.unwrap();
        c.unwrap();
        assert_eq!(api.logins(), 2);
    }

    #[tokio::test]
    async fn refused_login_is_reported_and_not_repeated() {
        let (api, client) = Api::start().await;
        client.login("me@example.com", "secret").await.unwrap();
        api.expire();
        *api.refuse_logins.lock().unwrap() = true;
        age_login(&client).await;

        let err = save(&client).await.unwrap_err();
        assert!(matches!(&err, Error::SessionExpired(err) if is_refused(err)));
        assert!(!format!("{err} {err:?} {client:?}").contains("secret"));
        assert!(is_refused(&save(&client).await.unwrap_err()));
        assert_eq!(api.logins(), 2);

        // It recovers once logins work again.
        *api.refuse_logins.lock().unwrap() = false;
        age_login(&client).await;
        save(&client).await.unwrap();
    }

    #[tokio::test]
    async fn needs_a_token() {
        let (api, client) = Api::start().await;
        assert!(!client.is_authenticated().await);
        let err = save(&client).await.unwrap_err();
        assert!(matches!(err, Error::NotAuthenticated));
        assert!(api.requests.lock().unwrap().is_empty());

        // One that can't be sent is an error, not a panic.
        let err = client.set_token("new\nline").await.unwrap_err();
        assert!(matches!(err, Error::InvalidToken));
    }

    #[tokio::test]
    async fn a_fresh_or_given_token_is_not_renewed() {
        let (api, client) = Api::start().await;
        client.login("me@example.com", "secret").await.unwrap();
        api.expire();
        assert!(is_refused(&save(&client).await.unwrap_err()));
        assert_eq!(api.logins(), 1);

        client.set_token("given").await.unwrap();
        assert!(is_refused(&save(&client).await.unwrap_err()));
        assert_eq!(api.logins(), 1);
    }
}
