use std::sync::Mutex;

use widget_common::{ProviderError, Usage, UsageProvider};

use crate::api;
use crate::auth::{AuthError, Credentials, OAuthToken};
use crate::http::{self, ClaudeRequest, ClaudeResponse};

#[derive(Clone, PartialEq, Eq)]
struct CachedToken {
    source: OAuthToken,
    token: OAuthToken,
}

pub struct ClaudeProvider {
    token: Mutex<Option<CachedToken>>,
    credentials: Credentials,
    client: widget_common::http::Client,
}

impl ClaudeProvider {
    pub fn new() -> Self {
        Self {
            token: Mutex::new(None),
            credentials: Credentials::new(),
            client: http::client(),
        }
    }

    fn fetch_with(
        &self,
        load: impl Fn() -> Result<OAuthToken, AuthError>,
        send: impl Fn(ClaudeRequest) -> Result<ClaudeResponse, ProviderError>,
    ) -> Result<Usage, AuthError> {
        let cached = self
            .token
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let mut source = load()?;
        let mut initial = cached
            .as_ref()
            .filter(|cached| cached.source == source)
            .map_or_else(|| source.clone(), |cached| cached.token.clone());
        let (usage, token) = match api::fetch_usage(initial.clone(), &send) {
            Err(AuthError::RefreshRejected) => {
                source = load()?;
                initial = source.clone();
                api::fetch_usage(initial.clone(), &send)?
            }
            result => result?,
        };
        let mut cache = self.token.lock().unwrap_or_else(|error| error.into_inner());
        if *cache == cached
            || cache
                .as_ref()
                .is_some_and(|current| current.source == source && current.token == initial)
        {
            *cache = Some(CachedToken { source, token });
        }
        Ok(usage)
    }
}

impl UsageProvider for ClaudeProvider {
    fn fetch_usage(&self) -> Result<Usage, ProviderError> {
        self.fetch_with(
            || self.credentials.load(),
            |request| http::send(&self.client, request),
        )
        .map_err(provider_error)
    }
}

fn provider_error(error: AuthError) -> ProviderError {
    match error {
        AuthError::Missing => {
            ProviderError::new("Claude Code is not signed in. Run 'claude login' and try again.")
        }
        AuthError::RefreshRejected => {
            ProviderError::new("Session expired. Sign in to Claude Code again.")
        }
        AuthError::Other(error) => error,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::{fs, path::Path};

    use tempfile::tempdir;
    use ureq::http::{Method, StatusCode};

    use super::*;

    const CURRENT: &str = include_str!("../tests/fixtures/limits-current.json");
    const LEGACY: &str = include_str!("../tests/fixtures/limits-legacy.json");

    fn credentials(home: &Path) -> Credentials {
        Credentials::from_paths(home, home.as_os_str(), home.as_os_str())
    }

    fn write_credentials(path: &Path, access: &str, refresh: &str, expires_at: i64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            path,
            serde_json::to_vec(&serde_json::json!({
                "claudeAiOauth": {
                    "accessToken": access,
                    "refreshToken": refresh,
                    "expiresAt": expires_at
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    struct Exchange {
        method: Method,
        token: &'static str,
        status: StatusCode,
        body: &'static str,
    }

    impl Exchange {
        fn get(token: &'static str, status: StatusCode, body: &'static str) -> Self {
            Self {
                method: Method::GET,
                token,
                status,
                body,
            }
        }

        fn post(token: &'static str, status: StatusCode, body: &'static str) -> Self {
            Self {
                method: Method::POST,
                token,
                status,
                body,
            }
        }
    }

    struct Script(RefCell<VecDeque<Exchange>>);

    impl Script {
        fn new(exchanges: impl IntoIterator<Item = Exchange>) -> Self {
            Self(RefCell::new(exchanges.into_iter().collect()))
        }

        fn send(&self, request: ClaudeRequest) -> Result<ClaudeResponse, ProviderError> {
            let next = self.0.borrow_mut().pop_front().expect("unexpected request");
            let request = request.as_http();
            let headers = request.headers();
            assert_eq!(request.method(), next.method);
            assert!(!headers.contains_key("connection"));
            if next.method == Method::GET {
                assert_eq!(request.uri(), "https://api.anthropic.com/api/oauth/usage");
                assert_eq!(headers["anthropic-beta"], "oauth-2025-04-20");
                assert_eq!(headers["user-agent"], "claude-code/2.0.31");
                assert!(headers["authorization"].is_sensitive());
                assert_eq!(
                    headers["authorization"].to_str().unwrap(),
                    format!("Bearer {}", next.token)
                );
                assert!(request.body().is_none());
            } else {
                assert_eq!(
                    request.uri(),
                    "https://console.anthropic.com/v1/oauth/token"
                );
                assert_eq!(headers["content-type"], "application/json");
                assert!(!headers.contains_key("user-agent"));
                assert!(!headers.contains_key("authorization"));
                assert_eq!(
                    request.body().as_ref().unwrap(),
                    &format!(
                        r#"{{"grant_type": "refresh_token", "refresh_token": "{}", "client_id": "9d1c250a-e61b-44d9-88ed-5944d1962f5e"}}"#,
                        next.token
                    )
                );
            }
            Ok(ClaudeResponse {
                status: next.status,
                body: next.body.as_bytes().to_vec(),
            })
        }

        fn assert_done(&self) {
            assert!(self.0.borrow().is_empty());
        }
    }

    #[test]
    fn refreshes_expired_credentials_and_retries_the_usage_request_once_after_401() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "expired", "first", 0);
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let script = Script::new([
            Exchange::post(
                "first",
                StatusCode::OK,
                r#"{"access_token":"one","refresh_token":"second","expires_in":"3600"}"#,
            ),
            Exchange::get("one", StatusCode::UNAUTHORIZED, "{}"),
            Exchange::post("second", StatusCode::OK, r#"{"access_token":"two"}"#),
            Exchange::get("two", StatusCode::OK, LEGACY),
        ]);
        let usage = provider
            .fetch_with(
                || credentials.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| script.send(request),
            )
            .map_err(provider_error)
            .unwrap();
        script.assert_done();
        assert_eq!(usage.primary_key.as_deref(), Some("five_hour"));
        assert_eq!(usage.primary().unwrap().key, "five_hour");
        assert!(usage.details.is_empty());
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["claudeAiOauth"]["accessToken"], "two");
        assert_eq!(saved["claudeAiOauth"]["refreshToken"], "second");
    }

    #[test]
    fn reloads_credentials_again_when_refresh_is_rejected() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "cached", "previous", 4_102_444_800_000);
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let reads = Cell::new(0);
        let load = || {
            reads.set(reads.get() + 1);
            credentials.load_with("tester", |_, _| panic!("unexpected keyring read"))
        };
        let initial = Script::new([Exchange::get("cached", StatusCode::OK, CURRENT)]);
        assert!(
            provider
                .fetch_with(load, |request| initial.send(request))
                .is_ok()
        );
        initial.assert_done();
        assert_eq!(reads.get(), 1);

        let retry = Script::new([
            Exchange::get("cached", StatusCode::UNAUTHORIZED, "{}"),
            Exchange::post(
                "previous",
                StatusCode::BAD_REQUEST,
                r#"{"error":"invalid_grant"}"#,
            ),
            Exchange::get("updated", StatusCode::OK, CURRENT),
        ]);
        let usage = provider
            .fetch_with(load, |request| {
                let response = retry.send(request)?;
                if response.status == StatusCode::BAD_REQUEST {
                    write_credentials(&path, "updated", "rotated", 4_102_444_800_000);
                }
                Ok(response)
            })
            .map_err(provider_error)
            .unwrap();
        assert_eq!(usage.primary().unwrap().key, "session");
        retry.assert_done();
        assert_eq!(reads.get(), 3);
    }

    #[test]
    fn uses_new_credentials_on_account_switch_and_caches_keyring_rotation() {
        let dir = tempdir().unwrap();
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let raw = RefCell::new(serde_json::json!({
            "accessToken": "expired",
            "refreshToken": "first",
            "expiresAt": 0
        }));
        let load = || credentials.load_with("tester", |_, _| Some(raw.borrow().to_string()));
        let script = Script::new([
            Exchange::post("first", StatusCode::OK, r#"{"access_token":"replacement"}"#),
            Exchange::get("replacement", StatusCode::OK, CURRENT),
            Exchange::get("replacement", StatusCode::OK, CURRENT),
            Exchange::get("switched", StatusCode::OK, LEGACY),
        ]);

        for _ in 0..2 {
            assert!(
                provider
                    .fetch_with(load, |request| script.send(request))
                    .is_ok()
            );
        }
        *raw.borrow_mut() = serde_json::json!({
            "accessToken": "switched",
            "refreshToken": "second",
            "expiresAt": 4_102_444_800_000_i64
        });
        let usage = provider
            .fetch_with(load, |request| script.send(request))
            .map_err(provider_error)
            .unwrap();
        assert_eq!(usage.primary().unwrap().key, "five_hour");
        script.assert_done();
    }

    #[test]
    fn caches_keyring_rotation_after_an_overlapping_fetch_stores_the_original_token() {
        let dir = tempdir().unwrap();
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let raw = serde_json::json!({
            "accessToken": "original",
            "refreshToken": "refresh",
            "expiresAt": 4_102_444_800_000_i64
        });
        let load = || credentials.load_with("tester", |_, _| Some(raw.to_string()));
        let unrotated = Script::new([Exchange::get("original", StatusCode::OK, CURRENT)]);
        let rotating = Script::new([
            Exchange::get("original", StatusCode::UNAUTHORIZED, "{}"),
            Exchange::post("refresh", StatusCode::OK, r#"{"access_token":"rotated"}"#),
            Exchange::get("rotated", StatusCode::OK, CURRENT),
        ]);

        provider
            .fetch_with(load, |request| {
                let response = rotating.send(request)?;
                if response.status == StatusCode::UNAUTHORIZED {
                    provider
                        .fetch_with(load, |request| unrotated.send(request))
                        .map_err(provider_error)?;
                }
                Ok(response)
            })
            .map_err(provider_error)
            .unwrap();

        unrotated.assert_done();
        rotating.assert_done();
        let follow_up = Script::new([Exchange::get("rotated", StatusCode::OK, CURRENT)]);
        provider
            .fetch_with(load, |request| follow_up.send(request))
            .map_err(provider_error)
            .unwrap();
        follow_up.assert_done();
    }

    #[test]
    fn reports_the_v1_messages_for_missing_credentials_and_rejected_refresh() {
        let dir = tempdir().unwrap();
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let load = || credentials.load_with("tester", |_, _| None);
        assert_eq!(
            provider
                .fetch_with(load, |_| panic!("unexpected network request"))
                .map_err(provider_error)
                .unwrap_err()
                .0,
            "Claude Code is not signed in. Run 'claude login' and try again."
        );

        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "expired", "invalid", 0);
        let rejected = Script::new([
            Exchange::post(
                "invalid",
                StatusCode::BAD_REQUEST,
                r#"{"error_description":"a secret echoed by a fake server"}"#,
            ),
            Exchange::post("invalid", StatusCode::BAD_REQUEST, "invalid response JSON"),
        ]);
        assert_eq!(
            provider
                .fetch_with(load, |request| rejected.send(request))
                .map_err(provider_error)
                .unwrap_err()
                .0,
            "Session expired. Sign in to Claude Code again."
        );
        rejected.assert_done();
    }

    #[test]
    fn a_second_usage_401_is_returned_without_another_refresh() {
        let dir = tempdir().unwrap();
        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "initial", "refresh", 4_102_444_800_000);
        let credentials = credentials(dir.path());
        let provider = ClaudeProvider::new();
        let script = Script::new([
            Exchange::get("initial", StatusCode::UNAUTHORIZED, "{}"),
            Exchange::post(
                "refresh",
                StatusCode::OK,
                r#"{"access_token":"replacement"}"#,
            ),
            Exchange::get("replacement", StatusCode::UNAUTHORIZED, "{}"),
        ]);
        let error = provider
            .fetch_with(
                || credentials.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| script.send(request),
            )
            .map_err(provider_error)
            .unwrap_err();
        assert_eq!(
            error.0,
            "HTTPError: 401 Client Error: Unauthorized for url: https://api.anthropic.com/api/oauth/usage"
        );
        script.assert_done();
    }

    #[test]
    fn concurrent_refresh_rotates_once_and_reuses_the_rotated_token() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Barrier};
        use std::thread;

        let dir = tempdir().unwrap();
        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "expired", "first-refresh", 0);
        let credentials = Arc::new(credentials(dir.path()));
        let provider = Arc::new(ClaudeProvider::new());
        let load_barrier = Arc::new(Barrier::new(2));
        let post_calls = Arc::new(AtomicUsize::new(0));
        let get_tokens = Arc::new(Mutex::new(Vec::new()));

        let handles: Vec<_> = (0..2)
            .map(|_| {
                let provider = Arc::clone(&provider);
                let credentials = Arc::clone(&credentials);
                let load_barrier = Arc::clone(&load_barrier);
                let post_calls = Arc::clone(&post_calls);
                let get_tokens = Arc::clone(&get_tokens);
                thread::spawn(move || {
                    provider
                        .fetch_with(
                            || {
                                let token = credentials
                                    .load_with("tester", |_, _| panic!("unexpected keyring read"));
                                load_barrier.wait();
                                token
                            },
                            |request| {
                                let http = request.as_http();
                                if http.method() == Method::POST {
                                    let count = post_calls.fetch_add(1, Ordering::SeqCst);
                                    assert_eq!(count, 0, "expected a single refresh POST");
                                    Ok(ClaudeResponse {
                                        status: StatusCode::OK,
                                        body: br#"{"access_token":"rotated-access","refresh_token":"rotated-refresh","expires_in":3600}"#
                                            .to_vec(),
                                    })
                                } else {
                                    let auth = http.headers()["authorization"]
                                        .to_str()
                                        .unwrap()
                                        .to_owned();
                                    get_tokens.lock().unwrap().push(auth);
                                    Ok(ClaudeResponse {
                                        status: StatusCode::OK,
                                        body: CURRENT.as_bytes().to_vec(),
                                    })
                                }
                            },
                        )
                        .map_err(provider_error)
                        .unwrap()
                })
            })
            .collect();

        for handle in handles {
            assert_eq!(handle.join().unwrap().primary().unwrap().key, "session");
        }

        assert_eq!(post_calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            *get_tokens.lock().unwrap(),
            vec!["Bearer rotated-access", "Bearer rotated-access"]
        );
        let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["claudeAiOauth"]["accessToken"], "rotated-access");
        assert_eq!(saved["claudeAiOauth"]["refreshToken"], "rotated-refresh");
    }

    #[test]
    fn stale_fetch_does_not_overwrite_a_newer_cached_token() {
        use std::sync::{Arc, Barrier, mpsc};
        use std::thread;
        use std::time::Duration;

        let dir = tempdir().unwrap();
        let path = dir.path().join(".claude/.credentials.json");
        write_credentials(&path, "old-access", "old-refresh", 4_102_444_800_000);
        let credentials = Arc::new(credentials(dir.path()));
        let provider = Arc::new(ClaudeProvider::new());

        let warmup = Script::new([Exchange::get("old-access", StatusCode::OK, CURRENT)]);
        provider
            .fetch_with(
                || credentials.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| warmup.send(request),
            )
            .map_err(provider_error)
            .unwrap();
        warmup.assert_done();

        let both_started = Arc::new(Barrier::new(2));
        let (rotated_tx, rotated_rx) = mpsc::channel();

        let p1 = Arc::clone(&provider);
        let c1 = Arc::clone(&credentials);
        let b1 = Arc::clone(&both_started);
        let t1 = thread::spawn(move || {
            p1.fetch_with(
                || c1.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| {
                    let http = request.as_http();
                    if http.method() == Method::POST {
                        Ok(ClaudeResponse {
                            status: StatusCode::OK,
                            body: br#"{"access_token":"new-access","refresh_token":"new-refresh","expires_in":3600}"#
                                .to_vec(),
                        })
                    } else if http.headers()["authorization"].to_str().unwrap()
                        == "Bearer old-access"
                    {
                        b1.wait();
                        Ok(ClaudeResponse {
                            status: StatusCode::UNAUTHORIZED,
                            body: b"{}".to_vec(),
                        })
                    } else {
                        Ok(ClaudeResponse {
                            status: StatusCode::OK,
                            body: CURRENT.as_bytes().to_vec(),
                        })
                    }
                },
            )
            .map_err(provider_error)
            .unwrap();
            rotated_tx.send(()).unwrap();
        });

        let p2 = Arc::clone(&provider);
        let c2 = Arc::clone(&credentials);
        let b2 = Arc::clone(&both_started);
        let t2 = thread::spawn(move || {
            p2.fetch_with(
                || c2.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| {
                    assert_eq!(
                        request.as_http().headers()["authorization"]
                            .to_str()
                            .unwrap(),
                        "Bearer old-access"
                    );
                    b2.wait();
                    rotated_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    Ok(ClaudeResponse {
                        status: StatusCode::OK,
                        body: CURRENT.as_bytes().to_vec(),
                    })
                },
            )
            .map_err(provider_error)
            .unwrap();
        });

        t1.join().unwrap();
        t2.join().unwrap();

        let follow_up = Script::new([Exchange::get("new-access", StatusCode::OK, CURRENT)]);
        provider
            .fetch_with(
                || credentials.load_with("tester", |_, _| panic!("unexpected keyring read")),
                |request| follow_up.send(request),
            )
            .map_err(provider_error)
            .unwrap();
        follow_up.assert_done();
    }
}
