//! The streamToken rotation loop.
//!
//! Trace: RT-22. Parity: `framework/server/streamtoken_refresh.py`
//! (`_refresh_loop`, `try_refresh_now`, `_sleep_with_force`, `_read_current_token`,
//! `_save_token`); reference `go_hive/go-hive/internal/streamtoken/refresher.go`.
//!
//! Semantics preserved from upstream:
//!
//! * A missing `hive` credential sleeps the 60s floor and re-checks.
//! * The loop reads the token, sleeps to `exp - 2h`, re-reads it (the desktop
//!   may have pushed a fresh one), and only refreshes when the token is inside
//!   the window or a forced refresh was requested.
//! * A failed refresh leaves the stored credential untouched; the next tick
//!   computes the 60s floor again, giving bounded retry behaviour.
//! * `refresh_now` serialises concurrent callers: one POST, the rest observe
//!   the fresh credential left behind by the first caller.
//! * Cancellation is observed before and during every sleep.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hive_credentials::{CredentialObject, CredentialStore as EncryptedCredentialStore};
use tokio::sync::{Mutex, Notify};

use crate::client::RefreshClient;
use crate::token::{Policy, decode_jwt_exp};

/// Credential the runtime's hive streamToken lives in.
///
/// Parity: `streamtoken_refresh.py::CREDENTIAL_ID`.
pub const CREDENTIAL_ID: &str = "hive";
/// Key inside that credential.
///
/// Parity: `streamtoken_refresh.py::KEY_NAME`.
pub const KEY_NAME: &str = "api_key";

/// The slice of the credential store the refresher needs.
///
/// Errors are collapsed to `None`/`Err` because upstream catches every store
/// exception and logs it; a broken store must not kill the loop.
pub trait CredentialStore: Send + Sync {
    fn get_credential(&self, credential_id: &str) -> Option<CredentialObject>;
    fn save_credential(&self, credential: &CredentialObject) -> Result<(), String>;
}

impl CredentialStore for EncryptedCredentialStore {
    fn get_credential(&self, credential_id: &str) -> Option<CredentialObject> {
        EncryptedCredentialStore::get_credential(self, credential_id, false)
            .ok()
            .flatten()
    }

    fn save_credential(&self, credential: &CredentialObject) -> Result<(), String> {
        EncryptedCredentialStore::save_credential(self, credential)
            .map_err(|error| error.to_string())
    }
}

/// Clock seam: unix seconds as `f64` (fractional like Python's `time.time()`).
pub type NowFn = Arc<dyn Fn() -> f64 + Send + Sync>;
/// Log seam; upstream uses `logger`.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

/// Cancellation signal shared with the loop.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Request cancellation; wakes a sleeping loop.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_one();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Resolve when cancellation is requested.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            self.notify.notified().await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

/// Forced-refresh signal. Idempotent: multiple requests between ticks collapse
/// into one forced tick.
///
/// Parity: `streamtoken_refresh.py::_force_refresh` / the
/// `streamtoken_force_refresh` app hook.
#[derive(Default)]
pub struct ForceFlag {
    pending: AtomicBool,
    notify: Notify,
}

impl ForceFlag {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set(&self) {
        self.pending.store(true, Ordering::SeqCst);
        // Wakes a sleeper that has already registered its `Notified` future.
        // `TokioSleeper` enables that registration before checking `pending`,
        // so this pair cannot lose a force (and leaves no stale permit behind).
        self.notify.notify_waiters();
    }

    pub fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    pub fn clear(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }
}

/// Result of one interruptible sleep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SleepResult {
    /// The full duration elapsed.
    Slept,
    /// A forced refresh cut the sleep short.
    Forced,
    /// Cancellation was requested.
    Cancelled,
}

/// Sleep seam. Production uses [`TokioSleeper`]; tests inject a fake clock.
#[async_trait]
pub trait AsyncSleeper: Send + Sync {
    async fn sleep(
        &self,
        duration: Duration,
        cancel: &CancelToken,
        force: &ForceFlag,
    ) -> SleepResult;
}

/// Production sleep: a tokio timer cut short by cancellation or force.
///
/// Parity: `streamtoken_refresh.py::_sleep_with_force`.
pub struct TokioSleeper;

#[async_trait]
impl AsyncSleeper for TokioSleeper {
    async fn sleep(
        &self,
        duration: Duration,
        cancel: &CancelToken,
        force: &ForceFlag,
    ) -> SleepResult {
        if cancel.is_cancelled() {
            return SleepResult::Cancelled;
        }
        // Register for the force notification *before* checking the flag: a
        // force that lands in between is then either visible as a pending flag
        // or wakes the enabled future in the select below.
        let notified = force.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if force.pending() {
            return SleepResult::Forced;
        }
        if duration.is_zero() {
            return SleepResult::Slept;
        }
        tokio::select! {
            _ = cancel.cancelled() => SleepResult::Cancelled,
            _ = tokio::time::sleep(duration) => SleepResult::Slept,
            _ = &mut notified => SleepResult::Forced,
        }
    }
}

/// Options for a [`Refresher`]. Defaults select production behaviour.
#[derive(Default)]
pub struct RefresherOptions {
    /// Cloud base URL (`HIVE_CLOUD_BASE`); empty disables the loop.
    pub base_url: String,
    /// Persists the rotated token. `None` disables refresh entirely.
    pub store: Option<Arc<dyn CredentialStore>>,
    /// Refresh client. `None` builds the production client.
    pub client: Option<Arc<RefreshClient>>,
    /// Policy override.
    pub policy: Option<Policy>,
    /// Clock. `None` uses wall-clock unix seconds.
    pub now: Option<NowFn>,
    /// Sleep seam. `None` uses [`TokioSleeper`].
    pub sleeper: Option<Arc<dyn AsyncSleeper>>,
    /// Log sink. `None` writes lines to stderr.
    pub log: Option<LogFn>,
}

/// Rotates the managed `hive` streamToken before its TTL expires.
pub struct Refresher {
    base_url: String,
    store: Option<Arc<dyn CredentialStore>>,
    client: Arc<RefreshClient>,
    policy: Policy,
    now: NowFn,
    sleeper: Arc<dyn AsyncSleeper>,
    log: LogFn,
    force: ForceFlag,
    refresh_mu: Mutex<()>,
}

impl Refresher {
    /// Build a refresher from [`RefresherOptions`]; nothing is started until
    /// [`Refresher::run`] is awaited.
    pub fn new(options: RefresherOptions) -> Self {
        let now = options.now.unwrap_or_else(|| {
            Arc::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|duration| duration.as_secs_f64())
                    .unwrap_or(0.0)
            })
        });
        Self {
            base_url: options.base_url.trim().trim_end_matches('/').to_string(),
            store: options.store,
            client: options
                .client
                .unwrap_or_else(|| Arc::new(RefreshClient::new())),
            policy: options.policy.unwrap_or_default(),
            now,
            sleeper: options.sleeper.unwrap_or_else(|| Arc::new(TokioSleeper)),
            log: options
                .log
                .unwrap_or_else(|| Arc::new(|line: &str| eprintln!("{line}"))),
            force: ForceFlag::new(),
            refresh_mu: Mutex::new(()),
        }
    }

    /// Whether the loop has somewhere to refresh against.
    pub fn enabled(&self) -> bool {
        !self.base_url.is_empty() && self.store.is_some()
    }

    /// The background loop. Returns immediately when not in cloud mode and on
    /// cancellation; a failed refresh never kills it.
    ///
    /// Parity: `streamtoken_refresh.py::_refresh_loop`.
    pub async fn run(&self, cancel: &CancelToken) {
        if self.base_url.is_empty() {
            (self.log)("streamtoken: disabled (no HIVE_CLOUD_BASE — runtime not in cloud mode)");
            return;
        }
        if self.store.is_none() {
            (self.log)("streamtoken: disabled (no credential store)");
            return;
        }
        (self.log)(&format!(
            "streamtoken: started (threshold={}s, min_sleep={}s, max_sleep={}s, base={})",
            self.policy.refresh_before_seconds,
            self.policy.min_sleep_seconds,
            self.policy.max_sleep_seconds,
            self.base_url,
        ));
        loop {
            if cancel.is_cancelled() {
                (self.log)("streamtoken: cancelled");
                return;
            }
            match self.tick(cancel).await {
                TickOutcome::Continue => {}
                TickOutcome::Stop => {
                    (self.log)("streamtoken: cancelled");
                    return;
                }
            }
        }
    }

    /// Wake the loop and mark the next tick as forced.
    ///
    /// Parity: `streamtoken_refresh.py::start_streamtoken_refresh`
    /// (`_force_refresh` / `app["streamtoken_force_refresh"]`).
    pub fn force_refresh(&self) {
        self.force.set();
    }

    /// Force a refresh now. Concurrent callers serialise: exactly one POST,
    /// and the rest observe the rotated credential.
    ///
    /// Returns the token to retry with on success (including "already fresh"),
    /// or `None` when refresh is not configured, no credential is stored, or
    /// the backend failed.
    ///
    /// Parity: `streamtoken_refresh.py::try_refresh_now`.
    pub async fn refresh_now(&self) -> Option<String> {
        if !self.enabled() {
            return None;
        }
        let _guard = self.refresh_mu.lock().await;
        let current = self.read_token()?;
        if let Some(exp) = decode_jwt_exp(&current)
            && !self.policy.needs_refresh(Some(exp), self.now_unix())
        {
            (self.log)(&format!(
                "streamtoken: forced refresh skipped — credential was already refreshed concurrently (exp={exp})"
            ));
            return Some(current);
        }
        match self.client.refresh(&self.base_url, &current).await {
            Ok(new_token) => {
                if !self.save_token(&new_token) {
                    // Saved-but-failed should not happen with the encrypted
                    // store; return the live token so the caller can retry.
                    return Some(new_token);
                }
                (self.log)("streamtoken: forced refresh succeeded");
                Some(new_token)
            }
            Err(error) => {
                (self.log)(&format!("streamtoken: forced refresh failed: {error}"));
                None
            }
        }
    }

    /// One read → sleep → re-read → refresh cycle.
    ///
    /// Parity: `streamtoken_refresh.py::_refresh_loop` body.
    async fn tick(&self, cancel: &CancelToken) -> TickOutcome {
        let Some(token) = self.read_token() else {
            // No hive credential yet: the desktop has not pushed one via
            // configureRemoteLlm. Wait briefly and re-check.
            return match self.sleep(self.min_sleep(), cancel).await {
                SleepResult::Cancelled => TickOutcome::Stop,
                _ => TickOutcome::Continue,
            };
        };
        let exp = decode_jwt_exp(&token);
        let sleep_seconds = self.policy.sleep_seconds(exp, self.now_unix());
        let slept = self
            .sleep(Duration::from_secs(sleep_seconds.unsigned_abs()), cancel)
            .await;
        if slept == SleepResult::Cancelled {
            return TickOutcome::Stop;
        }
        if cancel.is_cancelled() {
            return TickOutcome::Stop;
        }
        // Re-read after the sleep: the desktop may have pushed a fresh token in
        // the meantime, in which case ours may already be valid again.
        let Some(current) = self.read_token() else {
            return TickOutcome::Continue;
        };
        let current_exp = decode_jwt_exp(&current);
        let forced = self.force.pending() || slept == SleepResult::Forced;
        let still_fresh =
            current_exp.is_some_and(|exp| !self.policy.needs_refresh(Some(exp), self.now_unix()));
        if still_fresh && !forced {
            return TickOutcome::Continue;
        }
        self.force.clear();
        match self.client.refresh(&self.base_url, &current).await {
            Ok(new_token) => {
                if self.save_token(&new_token) {
                    let new_exp = decode_jwt_exp(&new_token).unwrap_or(0);
                    (self.log)(&format!(
                        "streamtoken: rotated token (new_exp={new_exp}, {}s from now)",
                        new_exp - self.now_unix() as i64,
                    ));
                }
            }
            Err(error) => {
                // The stored credential stays as it was; the next tick retries.
                // The force flag is cleared so an outage is not a busy loop.
                (self.log)(&format!("streamtoken: refresh failed: {error}"));
            }
        }
        self.force.clear();
        TickOutcome::Continue
    }

    async fn sleep(&self, duration: Duration, cancel: &CancelToken) -> SleepResult {
        self.sleeper.sleep(duration, cancel, &self.force).await
    }

    fn min_sleep(&self) -> Duration {
        Duration::from_secs(self.policy.min_sleep_seconds.unsigned_abs())
    }

    fn now_unix(&self) -> f64 {
        (self.now)()
    }

    fn read_token(&self) -> Option<String> {
        let store = self.store.as_ref()?;
        let credential = store.get_credential(CREDENTIAL_ID)?;
        credential
            .get_key(KEY_NAME)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    /// Write the rotated token back under the same credential id. The store's
    /// write path refreshes its own cache, so the next LLM call reads the new
    /// value.
    ///
    /// Parity: `streamtoken_refresh.py::_save_token`.
    fn save_token(&self, token: &str) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        let mut credential = CredentialObject::new(CREDENTIAL_ID);
        credential.set_key(KEY_NAME, token, None, None);
        match store.save_credential(&credential) {
            Ok(()) => true,
            Err(error) => {
                (self.log)(&format!("streamtoken: failed to save credential: {error}"));
                false
            }
        }
    }
}

enum TickOutcome {
    Continue,
    Stop,
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use serde_json::Value;

    use super::*;
    use crate::client::{HttpReply, RefreshTransport};

    const EPOCH: f64 = 1_767_225_600.0; // 2026-01-01T00:00:00Z

    fn make_jwt(claims: Value) -> String {
        fn encode(bytes: Vec<u8>) -> String {
            const ALPHABET: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in bytes.chunks(3) {
                let a = chunk[0] as u32;
                let b = chunk.get(1).copied().unwrap_or(0) as u32;
                let c = chunk.get(2).copied().unwrap_or(0) as u32;
                let triple = (a << 16) | (b << 8) | c;
                out.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
                out.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
                if chunk.len() > 1 {
                    out.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
                }
                if chunk.len() > 2 {
                    out.push(ALPHABET[(triple & 0x3F) as usize] as char);
                }
            }
            out
        }
        let header = encode(
            serde_json::to_vec(&serde_json::json!({"alg": "HS256", "typ": "JWT"})).expect("header"),
        );
        let body = encode(serde_json::to_vec(&claims).expect("claims"));
        format!("{header}.{body}.fake-signature")
    }

    fn token_expiring_at(offset_seconds: i64) -> String {
        make_jwt(serde_json::json!({
            "sub": "u@e.com",
            "exp": (EPOCH as i64) + offset_seconds,
        }))
    }

    #[derive(Clone)]
    struct FakeClock(Arc<std::sync::Mutex<f64>>);

    impl FakeClock {
        fn new(now: f64) -> Self {
            Self(Arc::new(std::sync::Mutex::new(now)))
        }

        fn now(&self) -> f64 {
            *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        }

        fn advance(&self, duration: Duration) {
            *self
                .0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) += duration.as_secs_f64();
        }

        fn now_fn(&self) -> NowFn {
            let clock = self.clone();
            Arc::new(move || clock.now())
        }
    }

    struct FakeStore {
        credential: std::sync::Mutex<Option<CredentialObject>>,
        saves: AtomicUsize,
        saved: Notify,
    }

    impl FakeStore {
        fn new(token: &str) -> Self {
            let credential = if token.is_empty() {
                None
            } else {
                let mut object = CredentialObject::new(CREDENTIAL_ID);
                object.set_key(KEY_NAME, token, None, None);
                Some(object)
            };
            Self {
                credential: std::sync::Mutex::new(credential),
                saves: AtomicUsize::new(0),
                saved: Notify::new(),
            }
        }

        fn token(&self) -> String {
            self.credential
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .as_ref()
                .and_then(|credential| credential.get_key(KEY_NAME).map(str::to_string))
                .unwrap_or_default()
        }

        fn save_count(&self) -> usize {
            self.saves.load(Ordering::SeqCst)
        }
    }

    impl CredentialStore for FakeStore {
        fn get_credential(&self, credential_id: &str) -> Option<CredentialObject> {
            self.credential
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
                .filter(|credential| credential.id == credential_id)
        }

        fn save_credential(&self, credential: &CredentialObject) -> Result<(), String> {
            self.saves.fetch_add(1, Ordering::SeqCst);
            *self
                .credential
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(credential.clone());
            self.saved.notify_one();
            Ok(())
        }
    }

    struct ScriptedSleeper {
        clock: FakeClock,
        durations: std::sync::Mutex<Vec<Duration>>,
        calls: AtomicUsize,
        limit: std::sync::Mutex<Option<usize>>,
    }

    impl ScriptedSleeper {
        fn new(clock: FakeClock) -> Self {
            Self {
                clock,
                durations: std::sync::Mutex::new(Vec::new()),
                calls: AtomicUsize::new(0),
                limit: std::sync::Mutex::new(None),
            }
        }

        fn limit(&self, ticks: usize) {
            *self
                .limit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(ticks);
        }

        fn sleeps(&self) -> Vec<Duration> {
            self.durations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    #[async_trait]
    impl AsyncSleeper for ScriptedSleeper {
        async fn sleep(
            &self,
            duration: Duration,
            cancel: &CancelToken,
            _force: &ForceFlag,
        ) -> SleepResult {
            if cancel.is_cancelled() {
                return SleepResult::Cancelled;
            }
            let calls = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            let limit = *self
                .limit
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(limit) = limit
                && calls > limit
            {
                cancel.cancel();
                return SleepResult::Cancelled;
            }
            self.durations
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(duration);
            self.clock.advance(duration);
            SleepResult::Slept
        }
    }

    #[derive(Clone)]
    enum Reply {
        Ok(u16, String),
        Err(String),
    }

    struct FakeTransport {
        replies: std::sync::Mutex<VecDeque<Reply>>,
        requests: std::sync::Mutex<Vec<Value>>,
        delay: std::sync::Mutex<Option<Duration>>,
        arrived: Notify,
    }

    impl FakeTransport {
        fn new(replies: Vec<Reply>) -> Self {
            Self {
                replies: std::sync::Mutex::new(replies.into()),
                requests: std::sync::Mutex::new(Vec::new()),
                delay: std::sync::Mutex::new(None),
                arrived: Notify::new(),
            }
        }

        fn set_delay(&self, delay: Duration) {
            *self
                .delay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(delay);
        }

        fn requests(&self) -> Vec<Value> {
            self.requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    #[async_trait]
    impl RefreshTransport for FakeTransport {
        async fn post_json(&self, _url: &str, body: &Value) -> Result<HttpReply, String> {
            self.requests
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(body.clone());
            let delay = *self
                .delay
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(delay) = delay {
                tokio::time::sleep(delay).await;
            }
            self.arrived.notify_one();
            let reply = {
                let mut replies = self
                    .replies
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if replies.len() > 1 {
                    replies.pop_front()
                } else {
                    replies.front().cloned()
                }
            };
            match reply {
                Some(Reply::Ok(status, token)) => Ok(HttpReply {
                    status,
                    body: serde_json::json!({"success": true, "streamToken": token})
                        .to_string()
                        .into_bytes(),
                }),
                Some(Reply::Err(message)) => Err(message),
                None => Err("no scripted reply".into()),
            }
        }
    }

    struct Harness {
        refresher: Refresher,
        store: Arc<FakeStore>,
        transport: Arc<FakeTransport>,
        sleeper: Arc<ScriptedSleeper>,
    }

    fn harness(store: Arc<FakeStore>, replies: Vec<Reply>) -> Harness {
        let clock = FakeClock::new(EPOCH);
        let transport = Arc::new(FakeTransport::new(replies));
        let sleeper = Arc::new(ScriptedSleeper::new(clock.clone()));
        let refresher = Refresher::new(RefresherOptions {
            base_url: "http://backend.test/".into(),
            store: Some(store.clone()),
            client: Some(Arc::new(RefreshClient::with_transport(transport.clone()))),
            now: Some(clock.now_fn()),
            sleeper: Some(sleeper.clone()),
            log: Some(Arc::new(|_| {})),
            ..RefresherOptions::default()
        });
        Harness {
            refresher,
            store,
            transport,
            sleeper,
        }
    }

    async fn run_ticks(harness: &Harness, ticks: usize) {
        harness.sleeper.limit(ticks);
        let cancel = CancelToken::new();
        tokio::time::timeout(Duration::from_secs(5), harness.refresher.run(&cancel))
            .await
            .expect("loop stops");
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn rotates_before_expiry() {
        let old = token_expiring_at(3600);
        let new = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, new.clone())],
        );
        run_ticks(&harness, 1).await;

        let requests = harness.transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["streamToken"], old);
        assert_eq!(harness.store.token(), new);
        assert_eq!(harness.store.save_count(), 1);
        assert_eq!(harness.sleeper.sleeps(), vec![Duration::from_secs(60)]);
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn refreshes_an_expired_token() {
        let old = token_expiring_at(-3600);
        let new = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, new.clone())],
        );
        run_ticks(&harness, 1).await;

        assert_eq!(harness.transport.requests().len(), 1);
        assert_eq!(harness.store.token(), new);
        assert_eq!(harness.sleeper.sleeps(), vec![Duration::from_secs(60)]);
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn retries_a_transient_failure_on_the_next_tick() {
        let old = token_expiring_at(3600);
        let new = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(500, String::new()), Reply::Ok(200, new.clone())],
        );
        run_ticks(&harness, 2).await;

        let requests = harness.transport.requests();
        assert_eq!(requests.len(), 2);
        // The failed attempt must not clobber the credential the retry sends.
        assert_eq!(requests[1]["streamToken"], old);
        assert_eq!(harness.store.token(), new);
        assert_eq!(harness.store.save_count(), 1);
        assert_eq!(
            harness.sleeper.sleeps(),
            vec![Duration::from_secs(60), Duration::from_secs(60)]
        );
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn keeps_the_credential_on_permanent_failure() {
        let old = token_expiring_at(3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(401, String::new())],
        );
        run_ticks(&harness, 2).await;

        assert_eq!(harness.transport.requests().len(), 2);
        assert_eq!(harness.store.token(), old);
        assert_eq!(harness.store.save_count(), 0);
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    // (a transport failure is logged and retried; the credential stays).
    #[tokio::test]
    async fn transport_failures_keep_the_credential_and_back_off() {
        let old = token_expiring_at(3600);
        let store = Arc::new(FakeStore::new(&old));
        let harness = harness(store.clone(), vec![Reply::Err("connection refused".into())]);
        run_ticks(&harness, 2).await;

        assert_eq!(harness.transport.requests().len(), 2);
        assert_eq!(store.save_count(), 0);
        assert_eq!(store.token(), old);
        assert_eq!(
            harness.sleeper.sleeps(),
            vec![Duration::from_secs(60), Duration::from_secs(60)]
        );
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn skips_a_token_that_is_still_fresh() {
        let old = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, token_expiring_at(48 * 3600))],
        );
        run_ticks(&harness, 2).await;

        assert!(harness.transport.requests().is_empty());
        assert_eq!(harness.store.token(), old);
        assert_eq!(
            harness.sleeper.sleeps(),
            vec![Duration::from_secs(3600), Duration::from_secs(3600)]
        );
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn does_not_overwrite_on_a_missing_token() {
        let old = token_expiring_at(3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, String::new())],
        );
        run_ticks(&harness, 1).await;

        assert_eq!(harness.store.token(), old);
        assert_eq!(harness.store.save_count(), 0);
    }

    // Parity: core/framework/server/streamtoken_refresh.py::_refresh_loop
    #[tokio::test]
    async fn waits_when_the_credential_is_absent() {
        let harness = harness(
            Arc::new(FakeStore::new("")),
            vec![Reply::Ok(200, token_expiring_at(24 * 3600))],
        );
        run_ticks(&harness, 2).await;

        assert!(harness.transport.requests().is_empty());
        assert_eq!(
            harness.sleeper.sleeps(),
            vec![Duration::from_secs(60), Duration::from_secs(60)]
        );
    }

    // Parity-exempt: Python cancellation is asyncio.CancelledError; the Rust
    // loop must observe cancellation both before and inside its sleep.
    #[tokio::test]
    async fn stops_on_cancellation() {
        let harness = harness(
            Arc::new(FakeStore::new(&token_expiring_at(3600))),
            vec![Reply::Ok(200, token_expiring_at(24 * 3600))],
        );

        // Cancelled before the first tick.
        let cancel = CancelToken::new();
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), harness.refresher.run(&cancel))
            .await
            .expect("run returns on a cancelled token");

        // Cancelled inside the injected sleep.
        harness.sleeper.limit(0);
        let cancel = CancelToken::new();
        tokio::time::timeout(Duration::from_secs(5), harness.refresher.run(&cancel))
            .await
            .expect("run returns after cancellation inside sleep");

        assert!(harness.transport.requests().is_empty());
        assert_eq!(harness.store.save_count(), 0);
    }

    // Parity-exempt: the forced-refresh wake path needs the production
    // interruptible sleep; the fake clock cannot observe it.
    #[tokio::test]
    async fn force_refresh_wakes_the_sleep() {
        let old = token_expiring_at(10 * 3600);
        let new = token_expiring_at(24 * 3600);
        let store = Arc::new(FakeStore::new(&old));
        let transport = Arc::new(FakeTransport::new(vec![Reply::Ok(200, new.clone())]));
        let clock = FakeClock::new(EPOCH);
        let refresher = Arc::new(Refresher::new(RefresherOptions {
            base_url: "http://backend.test".into(),
            store: Some(store.clone()),
            client: Some(Arc::new(RefreshClient::with_transport(transport.clone()))),
            now: Some(clock.now_fn()),
            log: Some(Arc::new(|_| {})),
            ..RefresherOptions::default()
        }));
        let cancel = CancelToken::new();
        let handle = {
            let refresher = refresher.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { refresher.run(&cancel).await })
        };
        refresher.force_refresh();

        tokio::time::timeout(Duration::from_secs(5), transport.arrived.notified())
            .await
            .expect("forced refresh reaches the backend");
        tokio::time::timeout(Duration::from_secs(5), store.saved.notified())
            .await
            .expect("forced refresh response is persisted");
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(5), handle)
            .await
            .expect("run returns after cancel")
            .expect("join");

        assert_eq!(store.token(), new);
        assert_eq!(transport.requests().len(), 1);
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestTryRefreshNow::test_no_op_when_module_refs_unset
    #[tokio::test]
    async fn refresh_now_noops_when_not_configured() {
        let refresher = Refresher::new(RefresherOptions::default());
        assert_eq!(refresher.refresh_now().await, None);
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestTryRefreshNow::test_no_op_when_credential_missing
    #[tokio::test]
    async fn refresh_now_noops_without_a_credential() {
        let harness = harness(
            Arc::new(FakeStore::new("")),
            vec![Reply::Ok(200, token_expiring_at(24 * 3600))],
        );
        assert_eq!(harness.refresher.refresh_now().await, None);
        assert!(harness.transport.requests().is_empty());
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestTryRefreshNow::test_happy_path_writes_new_token_to_store
    #[tokio::test]
    async fn refresh_now_writes_the_token_back() {
        let old = token_expiring_at(-60);
        let new = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, new.clone())],
        );
        assert_eq!(harness.refresher.refresh_now().await, Some(new.clone()));
        let requests = harness.transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["streamToken"], old);
        assert_eq!(harness.store.token(), new);
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestTryRefreshNow::test_backend_failure_does_not_overwrite_existing_token
    #[tokio::test]
    async fn refresh_now_keeps_the_token_on_failure() {
        let old = token_expiring_at(-60);
        let store = Arc::new(FakeStore::new(&old));
        let harness = harness(store.clone(), vec![Reply::Ok(401, String::new())]);
        assert_eq!(harness.refresher.refresh_now().await, None);
        assert_eq!(harness.transport.requests().len(), 1);
        assert_eq!(store.save_count(), 0);
        assert_eq!(store.token(), old);
    }

    // The forced refresh also skips when another caller already rotated the
    // token to something comfortably fresh.
    #[tokio::test]
    async fn refresh_now_returns_an_already_fresh_token_without_posting() {
        let fresh = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&fresh)),
            vec![Reply::Ok(200, token_expiring_at(48 * 3600))],
        );
        assert_eq!(harness.refresher.refresh_now().await, Some(fresh));
        assert!(harness.transport.requests().is_empty());
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestTryRefreshNow::test_concurrent_callers_serialize_to_a_single_refresh
    #[tokio::test]
    async fn concurrent_refresh_now_callers_serialise() {
        let old = token_expiring_at(-60);
        let new = token_expiring_at(24 * 3600);
        let harness = harness(
            Arc::new(FakeStore::new(&old)),
            vec![Reply::Ok(200, new.clone())],
        );
        harness.transport.set_delay(Duration::from_millis(10));
        let refresher = Arc::new(harness.refresher);

        let mut handles = Vec::new();
        for _ in 0..3 {
            let refresher = refresher.clone();
            handles.push(tokio::spawn(async move { refresher.refresh_now().await }));
        }
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.await.expect("join"));
        }
        assert_eq!(harness.transport.requests().len(), 1);
        assert!(
            results
                .iter()
                .all(|result| result.as_deref() == Some(new.as_str()))
        );
    }
}
