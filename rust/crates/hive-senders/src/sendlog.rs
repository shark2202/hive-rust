//! The send log: reserve a slot, send, then report the outcome.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/sendlog.py`. Reference:
//! `go_hive/go-hive/internal/senders/sendlog.go` (local-mode adaptation).
//!
//! Two surfaces live here:
//!
//! - **Cloud** ([`reserve_send`], [`complete_send`], [`sender_usage_today`],
//!   [`suppress_recipient`], [`suppressions`], [`send_history`]) — the upstream
//!   behaviour. The cloud counts rows in an append-only log inside a
//!   per-sender transaction and hands back a paid slot. Failure policy is
//!   deliberately asymmetric: a sender *with* a `daily_limit` whose
//!   reservation cannot be made does **not** send; a sender with no limit
//!   does, flagged `unlogged`.
//! - **Local** ([`SendLog`]) — a `$HIVE_HOME/senders/sends.json` append-only
//!   log mirroring `go_hive`'s offline mode. Upstream has no local file; this
//!   is recorded as a deliberate adaptation so the tool surface keeps working
//!   without an Aden connection. It fails closed on a cap, refuses duplicate
//!   reservations, and releases a slot after a provider failure.
//!
//! JSON keys, truncation limits (subject 998, provider id 998, error 2000) and
//! error strings follow the Python module.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::SenderError;
use crate::atomic::write_atomic;
use crate::pyjson;
use crate::registry::{CloudError, SenderRegistry};

/// `default_idempotency_key` returns the first 40 hex characters.
pub const DEFAULT_IDEMPOTENCY_KEY_LEN: usize = 40;
/// Subject truncation in the reservation payload.
pub const SUBJECT_LIMIT: usize = 998;
/// Provider message id truncation in the completion outcome.
pub const PROVIDER_ID_LIMIT: usize = 998;
/// Error truncation in the completion outcome.
pub const ERROR_LIMIT: usize = 2000;

/// Local send-log file name.
pub const SENDS_FILE: &str = "sends.json";
/// A reservation exists but the provider verdict is not known yet.
pub const STATUS_RESERVED: &str = "reserved";
/// The provider accepted the message.
pub const STATUS_SENT: &str = "sent";
/// The provider rejected the message (releases the slot).
pub const STATUS_FAILED: &str = "failed";

/// `default_idempotency_key`: a stable key for "this logical message to this
/// person", so a retry after a network blip does not deliver twice.
pub fn default_idempotency_key(
    colony_id: &str,
    to_email: &str,
    subject: &str,
    campaign_id: &str,
    step: i64,
) -> String {
    let lowered = to_email.trim().to_lowercase();
    let step = step.to_string();
    let raw = [
        colony_id,
        campaign_id,
        lowered.as_str(),
        subject.trim(),
        step.as_str(),
    ]
    .join("|");
    let digest = Sha256::digest(raw.as_bytes());
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex.truncate(DEFAULT_IDEMPOTENCY_KEY_LEN);
    hex
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}

fn error_dict(message: impl Into<String>) -> Value {
    let mut map = Map::new();
    map.insert("error".into(), Value::String(message.into()));
    Value::Object(map)
}

/// Arguments for [`reserve_send`] (upstream keyword-only parameters).
#[derive(Clone, Copy, Debug)]
pub struct ReserveArgs<'a> {
    /// Sender row id.
    pub sender_id: &'a str,
    /// Recipient address.
    pub to_email: &'a str,
    /// Optional subject.
    pub subject: &'a str,
    /// Owning colony.
    pub colony_id: &'a str,
    /// Conversation token attached to the message id.
    pub conversation_token: Option<&'a str>,
    /// RFC 5322 Message-ID.
    pub message_id: Option<&'a str>,
    /// Campaign id.
    pub campaign_id: &'a str,
    /// Sequence step (default 1; `1` is omitted from the payload).
    pub step: i64,
    /// Caller-supplied idempotency key; empty -> derived.
    pub idempotency_key: &'a str,
}

impl<'a> Default for ReserveArgs<'a> {
    fn default() -> Self {
        Self {
            sender_id: "",
            to_email: "",
            subject: "",
            colony_id: "",
            conversation_token: None,
            message_id: None,
            campaign_id: "",
            step: 1,
            idempotency_key: "",
        }
    }
}

fn no_cloud_verdict(has_limit: bool) -> Value {
    if has_limit {
        let mut map = Map::new();
        map.insert("allowed".into(), Value::Bool(false));
        map.insert("send_id".into(), Value::Null);
        map.insert(
            "reason".into(),
            Value::String(
                "Cannot reach Aden cloud to check this sender's daily limit, and it has one. Refusing to send rather than risk exceeding it — a burned sending domain can't be undone. Sign in and retry."
                    .to_string(),
            ),
        );
        return Value::Object(map);
    }
    let mut map = Map::new();
    map.insert("allowed".into(), Value::Bool(true));
    map.insert("send_id".into(), Value::Null);
    map.insert("daily_limit".into(), Value::Null);
    Value::Object(map)
}

fn cloud_error_verdict(has_limit: bool, error: &CloudError) -> Value {
    if has_limit {
        let mut map = Map::new();
        map.insert("allowed".into(), Value::Bool(false));
        map.insert("send_id".into(), Value::Null);
        map.insert(
            "reason".into(),
            Value::String(format!(
                "Could not reserve a send slot with Aden cloud ({error}). This sender has a daily limit, so the send was refused rather than risk exceeding it."
            )),
        );
        return Value::Object(map);
    }
    let mut map = Map::new();
    map.insert("allowed".into(), Value::Bool(true));
    map.insert("send_id".into(), Value::Null);
    map.insert("daily_limit".into(), Value::Null);
    map.insert("unlogged".into(), Value::Bool(true));
    Value::Object(map)
}

/// `reserve`: claim a slot against the sender's daily budget.
///
/// Always returns the cloud's verdict dictionary; cloud exceptions are folded
/// into it exactly like upstream (`allowed=false` for a capped sender,
/// `unlogged=true` otherwise).
pub fn reserve_send(registry: &SenderRegistry, args: &ReserveArgs<'_>) -> Value {
    let sender = registry.get(args.sender_id);
    let has_limit = sender
        .as_ref()
        .is_some_and(|sender| sender.daily_limit.is_some());
    let Some(client) = registry.cloud() else {
        return no_cloud_verdict(has_limit);
    };

    let mut payload = Map::new();
    payload.insert(
        "sender_id".into(),
        Value::String(args.sender_id.to_string()),
    );
    payload.insert("to_email".into(), Value::String(args.to_email.to_string()));
    if !args.subject.is_empty() {
        payload.insert(
            "subject".into(),
            Value::String(truncate_chars(args.subject, SUBJECT_LIMIT)),
        );
    }
    if !args.colony_id.is_empty() {
        payload.insert(
            "colony_id".into(),
            Value::String(args.colony_id.to_string()),
        );
    }
    if let Some(token) = args.conversation_token.filter(|token| !token.is_empty()) {
        payload.insert(
            "conversation_token".into(),
            Value::String(token.to_string()),
        );
    }
    if let Some(message_id) = args.message_id.filter(|message_id| !message_id.is_empty()) {
        payload.insert("message_id".into(), Value::String(message_id.to_string()));
    }
    if !args.campaign_id.is_empty() {
        payload.insert(
            "campaign_id".into(),
            Value::String(args.campaign_id.to_string()),
        );
    }
    if args.step != 1 {
        payload.insert("step".into(), Value::from(args.step));
    }
    // Always send a key: retry safety must not be opt-in.
    payload.insert(
        "idempotency_key".into(),
        Value::String(if args.idempotency_key.is_empty() {
            default_idempotency_key(
                args.colony_id,
                args.to_email,
                args.subject,
                args.campaign_id,
                args.step,
            )
        } else {
            args.idempotency_key.to_string()
        }),
    );

    match client.reserve_send(&payload) {
        Ok(verdict) => verdict,
        Err(error) => {
            eprintln!(
                "Send log: reservation failed for {}: {error}",
                args.sender_id
            );
            cloud_error_verdict(has_limit, &error)
        }
    }
}

/// `complete`: report the provider's verdict on a reserved send.
///
/// Best-effort: a lost completion leaves the reservation consuming budget,
/// which is the intended failure mode (an unconfirmed send is assumed sent).
pub fn complete_send(
    registry: &SenderRegistry,
    send_id: &str,
    status: &str,
    provider_message_id: &str,
    error: &str,
) {
    if send_id.is_empty() {
        return;
    }
    let Some(client) = registry.cloud() else {
        return;
    };
    let mut outcome = Map::new();
    outcome.insert("status".into(), Value::String(status.to_string()));
    if !provider_message_id.is_empty() {
        outcome.insert(
            "provider_message_id".into(),
            Value::String(truncate_chars(provider_message_id, PROVIDER_ID_LIMIT)),
        );
    }
    if !error.is_empty() {
        outcome.insert(
            "error".into(),
            Value::String(truncate_chars(error, ERROR_LIMIT)),
        );
    }
    if let Err(error) = client.complete_send(send_id, &outcome) {
        eprintln!("Send log: could not complete {send_id}: {error}");
    }
}

/// `usage_today`: team-wide sends today, per sender id, from the cloud log.
pub fn sender_usage_today(registry: &SenderRegistry) -> BTreeMap<String, i64> {
    let Some(client) = registry.cloud() else {
        return BTreeMap::new();
    };
    let raw = match client.sender_usage_today() {
        Ok(raw) => raw,
        Err(error) => {
            eprintln!("Send log: could not read usage: {error}");
            return BTreeMap::new();
        }
    };
    let mut usage = BTreeMap::new();
    for (sender_id, row) in raw {
        let sent_today = if pyjson::truthy(&row) {
            let Value::Object(row) = row else {
                // `(row or {}).get(...)` would raise; upstream catches and
                // returns an empty dict for the whole call.
                return BTreeMap::new();
            };
            match row.get("sent_today") {
                None => 0,
                Some(value) => match pyjson::int_of(value) {
                    Some(value) => value,
                    None => return BTreeMap::new(),
                },
            }
        } else {
            0
        };
        usage.insert(sender_id, sent_today);
    }
    usage
}

/// `suppress`: add an address to the team's do-not-contact list.
pub fn suppress_recipient(
    registry: &SenderRegistry,
    email: &str,
    reason: &str,
    note: &str,
) -> Value {
    let Some(client) = registry.cloud() else {
        return error_dict("Not signed in to Aden cloud.");
    };
    match client.suppress_recipient(email, reason, note) {
        Ok(value) => value,
        Err(error) => error_dict(error.to_string()),
    }
}

/// `suppressions`: the do-not-contact list.
pub fn suppressions(registry: &SenderRegistry) -> Vec<Value> {
    let Some(client) = registry.cloud() else {
        return Vec::new();
    };
    match client.list_suppressions() {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("Send log: could not read suppressions: {error}");
            Vec::new()
        }
    }
}

/// `history`: the audit trail (newest first), with arbitrary cloud filters.
pub fn send_history(registry: &SenderRegistry, filters: &Map<String, Value>) -> Vec<Value> {
    let Some(client) = registry.cloud() else {
        return Vec::new();
    };
    match client.list_sends(filters) {
        Ok(rows) => rows,
        Err(error) => {
            eprintln!("Send log: could not read history: {error}");
            Vec::new()
        }
    }
}

/// `reserve`: upstream-compatible name for [`reserve_send`].
pub fn reserve(registry: &SenderRegistry, args: &ReserveArgs<'_>) -> Value {
    reserve_send(registry, args)
}

/// `complete`: upstream-compatible name for [`complete_send`].
pub fn complete(
    registry: &SenderRegistry,
    send_id: &str,
    status: &str,
    provider_message_id: &str,
    error: &str,
) {
    complete_send(registry, send_id, status, provider_message_id, error);
}

/// `usage_today`: upstream-compatible name for [`sender_usage_today`].
pub fn usage_today(registry: &SenderRegistry) -> BTreeMap<String, i64> {
    sender_usage_today(registry)
}

/// `suppress`: upstream-compatible name for [`suppress_recipient`].
pub fn suppress(registry: &SenderRegistry, email: &str, reason: &str, note: &str) -> Value {
    suppress_recipient(registry, email, reason, note)
}

/// `history`: upstream-compatible name for [`send_history`].
pub fn history(registry: &SenderRegistry, filters: &Map<String, Value>) -> Vec<Value> {
    send_history(registry, filters)
}

/// One local append-only sender log row (`sends.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRecord {
    /// Reservation id.
    pub id: String,
    /// Sender row id.
    pub sender_id: String,
    /// Sender display name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_name: Option<String>,
    /// Recipient.
    pub to_email: String,
    /// Subject.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// `reserved | sent | failed`.
    pub status: String,
    /// Provider-assigned id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_message_id: Option<String>,
    /// Provider error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Owning colony.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub colony_id: Option<String>,
    /// Campaign.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub campaign_id: Option<String>,
    /// Sequence step (omitted when 0).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub step: i64,
    /// Conversation token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_token: Option<String>,
    /// RFC 5322 Message-ID.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Stable idempotency key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Reservation timestamp.
    pub reserved_at: String,
    /// Completion timestamp.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SendLogFile {
    #[serde(default = "one")]
    version: u32,
    #[serde(default)]
    sends: Vec<SendRecord>,
}

fn one() -> u32 {
    1
}

/// A request to claim a local send slot.
#[derive(Clone, Debug, Default)]
pub struct ReserveRequest {
    /// Sender row id.
    pub sender_id: String,
    /// Sender display name.
    pub sender_name: String,
    /// Recipient.
    pub to_email: String,
    /// Subject.
    pub subject: String,
    /// Owning colony.
    pub colony_id: String,
    /// Campaign.
    pub campaign_id: String,
    /// Sequence step.
    pub step: i64,
    /// Conversation token.
    pub conversation_token: String,
    /// RFC 5322 Message-ID.
    pub message_id: String,
    /// Caller-supplied idempotency key.
    pub idempotency_key: String,
    /// Sender cap; `None` means unlimited.
    pub daily_limit: Option<i64>,
    /// Result of the do-not-contact lookup.
    pub suppressed: bool,
}

/// The send-time verdict. `allowed == false` means do not send.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reservation {
    /// Whether the send may proceed.
    pub allowed: bool,
    /// Reservation id, set when `allowed`.
    pub send_id: Option<String>,
    /// Count before this reservation.
    pub sent_today: i64,
    /// The sender's cap.
    pub daily_limit: Option<i64>,
    /// Remaining sends after this reservation.
    pub remaining: Option<i64>,
    /// Human-readable refusal/guidance.
    pub reason: Option<String>,
    /// `suppressed | duplicate | daily_limit` when refused.
    pub denied_because: Option<String>,
    /// Duplicate reservation (a retry of an unfailed send).
    pub duplicate: bool,
    /// Recipient is on the do-not-contact list.
    pub suppressed: bool,
}

/// Filters for [`SendLog::history`].
#[derive(Clone, Debug, Default)]
pub struct HistoryFilter {
    /// Exact sender id.
    pub sender_id: String,
    /// Case-insensitive recipient.
    pub to_email: String,
    /// Exact colony id.
    pub colony_id: String,
    /// Maximum rows (`0` means no cap).
    pub limit: usize,
}

/// Clock returning the current instant; tests inject a fixed one.
pub type DateTimeClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

fn system_now() -> DateTime<Utc> {
    Utc::now()
}

fn rfc3339(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[derive(Default)]
struct LocalState {
    pending: BTreeMap<String, i64>,
}

/// Local append-only send log (`$HIVE_HOME/senders/sends.json`).
pub struct SendLog {
    dir: PathBuf,
    now: DateTimeClock,
    state: Mutex<LocalState>,
}

impl SendLog {
    /// Bind the log to the senders directory (the parent of `sends.json`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_clock(dir, Arc::new(system_now))
    }

    /// Bind with an injected clock.
    pub fn with_clock(dir: impl Into<PathBuf>, now: DateTimeClock) -> Self {
        Self {
            dir: dir.into(),
            now,
            state: Mutex::new(LocalState::default()),
        }
    }

    /// The default `$HIVE_HOME/senders` log.
    pub fn default_store() -> Result<Self, SenderError> {
        Ok(Self::new(crate::senders_dir()?))
    }

    /// `sends.json` path.
    pub fn path(&self) -> PathBuf {
        self.dir.join(SENDS_FILE)
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn lock(&self) -> MutexGuard<'_, LocalState> {
        // INFALLIBLE: the mutex only guards in-flight counters; poisoned data is
        // still structurally sound.
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn load(&self) -> Result<Vec<SendRecord>, SenderError> {
        match std::fs::read_to_string(self.path()) {
            Ok(text) => {
                let file: SendLogFile = serde_json::from_str(&text)?;
                Ok(file.sends)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(SenderError::Io(error)),
        }
    }

    fn persist(&self, rows: &[SendRecord]) -> Result<(), SenderError> {
        let file = SendLogFile {
            version: 1,
            sends: rows.to_vec(),
        };
        let value = serde_json::to_value(file)?;
        let mut text = pyjson::dumps(&value, Some(2));
        text.push('\n');
        write_atomic(&self.path(), text.as_bytes(), 0o600)?;
        Ok(())
    }

    fn today(&self) -> String {
        (self.now)().format("%Y-%m-%d").to_string()
    }

    fn usage_from(rows: &[SendRecord], today: &str) -> BTreeMap<String, i64> {
        let mut usage = BTreeMap::new();
        for row in rows {
            if row.status != STATUS_SENT && row.status != STATUS_RESERVED {
                continue;
            }
            if row.reserved_at.len() < 10 || &row.reserved_at[..10] != today {
                continue;
            }
            *usage.entry(row.sender_id.clone()).or_insert(0) += 1;
        }
        usage
    }

    /// Today's per-sender counts from the log.
    pub fn usage_today(&self) -> Result<BTreeMap<String, i64>, SenderError> {
        let _guard = self.lock();
        let rows = self.load()?;
        Ok(Self::usage_from(&rows, &self.today()))
    }

    /// In-flight reservations for a sender (tests/diagnostics).
    pub fn pending(&self, sender_id: &str) -> i64 {
        self.lock().pending.get(sender_id).copied().unwrap_or(0)
    }

    /// Claim a slot: suppression first (safety), then duplicate, then the cap.
    pub fn reserve(&self, request: &ReserveRequest) -> Result<Reservation, SenderError> {
        let mut state = self.lock();
        let rows = self.load()?;
        let usage = Self::usage_from(&rows, &self.today());
        let sent_today = usage.get(&request.sender_id).copied().unwrap_or(0);

        if request.suppressed {
            return Ok(Reservation {
                allowed: false,
                denied_because: Some("suppressed".into()),
                suppressed: true,
                sent_today,
                daily_limit: request.daily_limit,
                reason: Some(format!(
                    "{} is on the team's do-not-contact list.",
                    request.to_email
                )),
                ..Reservation::default()
            });
        }

        let key = if request.idempotency_key.is_empty() {
            let step = if request.step == 0 { 1 } else { request.step };
            default_idempotency_key(
                &request.colony_id,
                &request.to_email,
                &request.subject,
                &request.campaign_id,
                step,
            )
        } else {
            request.idempotency_key.clone()
        };
        if rows.iter().any(|row| {
            row.idempotency_key.as_deref() == Some(key.as_str())
                && (row.status == STATUS_SENT || row.status == STATUS_RESERVED)
        }) {
            return Ok(Reservation {
                allowed: false,
                denied_because: Some("duplicate".into()),
                duplicate: true,
                sent_today,
                daily_limit: request.daily_limit,
                reason: Some(format!(
                    "This message was already sent to {}.",
                    request.to_email
                )),
                ..Reservation::default()
            });
        }

        if let Some(limit) = request.daily_limit {
            // Reserved rows already count as sent (an unconfirmed send is
            // assumed to have gone out), so `pending` is diagnostic only and
            // must not be subtracted a second time.
            if limit - sent_today <= 0 {
                return Ok(Reservation {
                    allowed: false,
                    denied_because: Some("daily_limit".into()),
                    sent_today,
                    daily_limit: Some(limit),
                    remaining: Some(0),
                    reason: Some(format!(
                        "Sender \"{}\" has reached its daily limit of {limit}.",
                        request.sender_id
                    )),
                    ..Reservation::default()
                });
            }
        }

        let mut rows = rows;
        let id = new_send_id();
        rows.push(SendRecord {
            id: id.clone(),
            sender_id: request.sender_id.clone(),
            sender_name: optional_text(&request.sender_name),
            to_email: request.to_email.clone(),
            subject: optional_text(&request.subject),
            status: STATUS_RESERVED.to_string(),
            colony_id: optional_text(&request.colony_id),
            campaign_id: optional_text(&request.campaign_id),
            step: request.step,
            conversation_token: optional_text(&request.conversation_token),
            message_id: optional_text(&request.message_id),
            idempotency_key: Some(key),
            reserved_at: rfc3339((self.now)()),
            ..SendRecord::default()
        });
        self.persist(&rows)?;
        *state.pending.entry(request.sender_id.clone()).or_insert(0) += 1;

        let remaining = request
            .daily_limit
            .map(|limit| (limit - sent_today - 1).max(0));
        Ok(Reservation {
            allowed: true,
            send_id: Some(id),
            sent_today,
            daily_limit: request.daily_limit,
            remaining,
            ..Reservation::default()
        })
    }

    /// Record the provider verdict; a failure releases the slot.
    pub fn complete(
        &self,
        send_id: &str,
        status: &str,
        provider_message_id: &str,
        error: &str,
    ) -> Result<(), SenderError> {
        if send_id.is_empty() {
            return Ok(());
        }
        if status != STATUS_SENT && status != STATUS_FAILED {
            return Err(SenderError::Message(format!(
                "invalid send status \"{status}\""
            )));
        }
        let mut state = self.lock();
        let mut rows = self.load()?;
        let Some(index) = rows.iter().position(|row| row.id == send_id) else {
            return Err(SenderError::Message(
                "send log: reservation not found".into(),
            ));
        };
        rows[index].status = status.to_string();
        rows[index].provider_message_id = optional_text(provider_message_id);
        rows[index].error = optional_text(error);
        rows[index].completed_at = Some(rfc3339((self.now)()));
        let sender_id = rows[index].sender_id.clone();
        self.persist(&rows)?;
        if let Some(pending) = state.pending.get_mut(&sender_id) {
            *pending = (*pending - 1).max(0);
        }
        Ok(())
    }

    /// Matching rows, newest first.
    pub fn history(&self, filter: &HistoryFilter) -> Result<Vec<SendRecord>, SenderError> {
        let _guard = self.lock();
        let rows = self.load()?;
        let wanted_email = filter.to_email.trim().to_lowercase();
        let mut matched: Vec<SendRecord> = rows
            .iter()
            .rev()
            .filter(|row| filter.sender_id.is_empty() || row.sender_id == filter.sender_id)
            .filter(|row| {
                wanted_email.is_empty() || row.to_email.trim().to_lowercase() == wanted_email
            })
            .filter(|row| {
                filter.colony_id.is_empty()
                    || row.colony_id.as_deref() == Some(filter.colony_id.as_str())
            })
            .cloned()
            .collect();
        matched.sort_by(|left, right| right.reserved_at.cmp(&left.reserved_at));
        if filter.limit > 0 && matched.len() > filter.limit {
            matched.truncate(filter.limit);
        }
        Ok(matched)
    }
}

fn optional_text(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn new_send_id() -> String {
    let mut buffer = [0u8; 10];
    if getrandom::getrandom(&mut buffer).is_err() {
        // INFALLIBLE: a failed OS RNG must not panic the reservation path; the
        // zero id is still unique enough for a single failed call.
        return format!("send_{}", "0".repeat(20));
    }
    let mut id = String::from("send_");
    for byte in buffer {
        id.push_str(&format!("{byte:02x}"));
    }
    id
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Utc};
    use serde_json::{Map, Value, json};

    use super::{
        HistoryFilter, ReserveArgs, ReserveRequest, STATUS_FAILED, STATUS_RESERVED, STATUS_SENT,
        SendLog, SendRecord, cloud_error_verdict, default_idempotency_key, no_cloud_verdict,
        reserve_send,
    };
    use crate::registry::{CloudError, SenderRegistry};
    use crate::test_support::FakeCloud;

    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .expect("timestamp")
    }

    fn log() -> (tempfile::TempDir, SendLog) {
        let dir = tempfile::tempdir().expect("temp dir");
        let senders = dir.path().join("senders");
        let log = SendLog::with_clock(&senders, Arc::new(fixed_now));
        (dir, log)
    }

    fn request(to: &str) -> ReserveRequest {
        ReserveRequest {
            sender_id: "a".into(),
            sender_name: "Sender A".into(),
            to_email: to.into(),
            subject: "Hi".into(),
            colony_id: "colony".into(),
            step: 1,
            ..ReserveRequest::default()
        }
    }

    fn registry_with(cloud: std::sync::Arc<FakeCloud>, limit: Option<i64>) -> SenderRegistry {
        cloud.set_team_senders(Ok(vec![json!({
            "id": "a",
            "name": "Sender A",
            "provider": "sendgrid",
            "auth_type": "api_key",
            "from_email": "a@example.com",
            "daily_limit": limit,
        })]));
        SenderRegistry::with_cloud(cloud)
    }

    #[test]
    fn default_key_is_stable_and_step_sensitive() {
        let first = default_idempotency_key("c", " Sarah@Example.com ", " Hi ", "camp", 1);
        let second = default_idempotency_key("c", "sarah@example.com", "Hi", "camp", 1);
        assert_eq!(first, second);
        assert_eq!(first.len(), 40);
        assert!(first.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_ne!(
            first,
            default_idempotency_key("c", "sarah@example.com", "Hi", "camp", 2)
        );
    }

    #[test]
    fn no_cloud_and_cloud_error_keep_the_asymmetry() {
        assert_eq!(
            no_cloud_verdict(false),
            json!({"allowed": true, "send_id": null, "daily_limit": null})
        );
        let capped = no_cloud_verdict(true);
        assert_eq!(capped["allowed"], json!(false));
        assert!(
            capped["reason"]
                .as_str()
                .expect("reason")
                .contains("Cannot reach Aden cloud")
        );
        assert_eq!(capped["send_id"], Value::Null);

        assert_eq!(
            cloud_error_verdict(false, &CloudError::new("offline")),
            json!({"allowed": true, "send_id": null, "daily_limit": null, "unlogged": true})
        );
        let capped = cloud_error_verdict(true, &CloudError::new("offline"));
        assert_eq!(capped["allowed"], json!(false));
        assert!(
            capped["reason"]
                .as_str()
                .expect("reason")
                .contains("Could not reserve a send slot with Aden cloud (offline).")
        );
    }

    #[test]
    fn cloud_reserve_builds_payload_with_truncation_and_default_key() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_reserve(Ok(json!({"allowed": true, "send_id": "s-1", "sent_today": 0, "daily_limit": 5, "remaining_today": 5})));
        let registry = registry_with(cloud.clone(), Some(5));
        let subject = "x".repeat(1_100);
        let args = ReserveArgs {
            sender_id: "a",
            to_email: "b@example.com",
            subject: &subject,
            colony_id: "colony",
            conversation_token: Some("tok"),
            message_id: Some("<id>"),
            campaign_id: "camp",
            step: 2,
            idempotency_key: "",
        };
        let verdict = reserve_send(&registry, &args);
        assert_eq!(verdict["send_id"], json!("s-1"));
        let payload = &cloud.reserve_payloads()[0];
        assert_eq!(payload["sender_id"], json!("a"));
        assert_eq!(payload["to_email"], json!("b@example.com"));
        assert_eq!(
            payload["subject"]
                .as_str()
                .expect("subject")
                .chars()
                .count(),
            998
        );
        assert_eq!(payload["colony_id"], json!("colony"));
        assert_eq!(payload["conversation_token"], json!("tok"));
        assert_eq!(payload["message_id"], json!("<id>"));
        assert_eq!(payload["campaign_id"], json!("camp"));
        assert_eq!(payload["step"], json!(2));
        assert_eq!(
            payload["idempotency_key"],
            json!(default_idempotency_key(
                "colony",
                "b@example.com",
                &subject,
                "camp",
                2
            ))
        );
    }

    #[test]
    fn cloud_reserve_fails_closed_for_capped_sender() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_reserve(Err(CloudError::new("offline")));
        let registry = registry_with(cloud, Some(10));
        let verdict = reserve_send(
            &registry,
            &ReserveArgs {
                sender_id: "a",
                to_email: "b@example.com",
                ..ReserveArgs::default()
            },
        );
        assert_eq!(verdict["allowed"], json!(false));
        assert_eq!(verdict["send_id"], Value::Null);
        assert!(
            verdict["reason"]
                .as_str()
                .expect("reason")
                .contains("offline")
        );
    }

    #[test]
    fn cloud_usage_suppression_and_history_degrade_on_errors() {
        let cloud = Arc::new(FakeCloud::default());
        let registry = SenderRegistry::with_cloud(cloud.clone());

        // No cloud: empty/specific error.
        let offline = SenderRegistry::new();
        assert!(super::sender_usage_today(&offline).is_empty());
        assert!(super::suppressions(&offline).is_empty());
        assert_eq!(
            super::suppress_recipient(&offline, "x@example.com", "manual", ""),
            json!({"error": "Not signed in to Aden cloud."})
        );

        let mut usage = Map::new();
        usage.insert("a".into(), json!({"sent_today": 3}));
        usage.insert("b".into(), json!({}));
        cloud.set_usage(Ok(usage));
        let parsed = super::sender_usage_today(&registry);
        assert_eq!(parsed.get("a"), Some(&3));
        assert_eq!(parsed.get("b"), Some(&0));

        let mut bad_usage = Map::new();
        bad_usage.insert("a".into(), json!({"sent_today": "many"}));
        cloud.set_usage(Ok(bad_usage));
        assert!(super::sender_usage_today(&registry).is_empty());

        cloud.set_suppress(Ok(json!({"suppressed": "x@example.com"})));
        assert_eq!(
            super::suppress_recipient(&registry, "x@example.com", "manual", ""),
            json!({"suppressed": "x@example.com"})
        );

        cloud.set_sends(Ok(vec![json!({"id": "s1"})]));
        let mut filters = Map::new();
        filters.insert("sender_id".into(), json!("a"));
        assert_eq!(
            super::send_history(&registry, &filters),
            vec![json!({"id": "s1"})]
        );
        assert_eq!(cloud.send_filters()[0]["sender_id"], json!("a"));

        cloud.set_suppressions(Ok(vec![json!({"email": "x@example.com"})]));
        assert_eq!(
            super::suppressions(&registry),
            vec![json!({"email": "x@example.com"})]
        );
    }

    #[test]
    fn cloud_complete_truncates_fields_and_ignores_empty_ids() {
        let cloud = Arc::new(FakeCloud::default());
        let registry = SenderRegistry::with_cloud(cloud.clone());
        let provider_id = "p".repeat(1_100);
        let error = "e".repeat(2_100);
        super::complete_send(&registry, "s-1", STATUS_SENT, &provider_id, &error);
        let completed = cloud.completed();
        assert_eq!(completed.len(), 1);
        assert_eq!(completed[0].0, "s-1");
        assert_eq!(
            completed[0].1["provider_message_id"]
                .as_str()
                .expect("provider id")
                .chars()
                .count(),
            998
        );
        assert_eq!(
            completed[0].1["error"]
                .as_str()
                .expect("error")
                .chars()
                .count(),
            2000
        );

        super::complete_send(&registry, "", STATUS_SENT, "", "");
        super::complete_send(&SenderRegistry::new(), "s-2", STATUS_SENT, "", "");
        assert_eq!(cloud.completed().len(), 1);
    }

    #[test]
    fn local_reserve_refuses_suppressed_duplicate_and_cap_then_releases_failure() {
        let (_dir, log) = log();
        let suppressed = ReserveRequest {
            suppressed: true,
            ..request("x@example.com")
        };
        let verdict = log.reserve(&suppressed).expect("reserve");
        assert!(!verdict.allowed);
        assert!(verdict.suppressed);
        assert_eq!(verdict.denied_because.as_deref(), Some("suppressed"));
        assert_eq!(
            verdict.reason.as_deref(),
            Some("x@example.com is on the team's do-not-contact list.")
        );

        let mut capped = request("one@example.com");
        capped.daily_limit = Some(1);
        let first = log.reserve(&capped).expect("reserve");
        assert!(first.allowed);
        assert_eq!(first.remaining, Some(0));
        assert!(first.send_id.is_some());
        let mut uncapped = request("two@example.com");
        uncapped.sender_id = "b".into();
        let uncapped = log.reserve(&uncapped).expect("reserve");
        assert!(uncapped.allowed, "a different sender has no cap");

        let mut duplicate = request("one@example.com");
        duplicate.daily_limit = Some(1);
        // Same logical message as `first`: the derived key collides.
        let verdict = log.reserve(&duplicate).expect("reserve");
        assert!(!verdict.allowed);
        assert!(verdict.duplicate);
        assert_eq!(verdict.denied_because.as_deref(), Some("duplicate"));

        // A failed provider call releases the slot.
        log.complete(
            first.send_id.as_deref().expect("id"),
            STATUS_FAILED,
            "",
            "no",
        )
        .expect("complete");
        let retry = log.reserve(&duplicate).expect("reserve");
        assert!(retry.allowed);
    }

    #[test]
    fn local_cap_counts_pending_and_usage_excludes_failures() {
        let (_dir, log) = log();
        let mut first = request("one@example.com");
        first.daily_limit = Some(2);
        let first_reservation = log.reserve(&first).expect("reserve");
        assert!(first_reservation.allowed);
        let mut second_request = first.clone();
        second_request.to_email = "two@example.com".into();
        let second = log.reserve(&second_request).expect("reserve");
        assert!(second.allowed);
        let mut third_request = first.clone();
        third_request.to_email = "three@example.com".into();
        let blocked = log.reserve(&third_request).expect("reserve");
        assert!(!blocked.allowed);
        assert_eq!(blocked.denied_because.as_deref(), Some("daily_limit"));

        log.complete(
            first_reservation.send_id.as_deref().expect("id"),
            STATUS_SENT,
            "p-1",
            "",
        )
        .expect("complete");
        log.complete(
            second.send_id.as_deref().expect("id"),
            STATUS_FAILED,
            "",
            "no",
        )
        .expect("complete");
        assert_eq!(log.usage_today().expect("usage").get("a"), Some(&1));
        assert_eq!(log.pending("a"), 0);
    }

    #[test]
    fn local_file_matches_go_layout_and_permissions() {
        let (_dir, log) = log();
        let rows = vec![SendRecord {
            id: "send_1".into(),
            sender_id: "a".into(),
            to_email: "b@example.com".into(),
            status: STATUS_RESERVED.into(),
            reserved_at: "2026-11-30T12:00:00Z".into(),
            ..SendRecord::default()
        }];
        log.persist(&rows).expect("persist");
        let text = std::fs::read_to_string(log.path()).expect("read");
        let expected = concat!(
            "{\n",
            "  \"version\": 1,\n",
            "  \"sends\": [\n",
            "    {\n",
            "      \"id\": \"send_1\",\n",
            "      \"sender_id\": \"a\",\n",
            "      \"to_email\": \"b@example.com\",\n",
            "      \"status\": \"reserved\",\n",
            "      \"reserved_at\": \"2026-11-30T12:00:00Z\"\n",
            "    }\n",
            "  ]\n",
            "}\n"
        );
        assert_eq!(text, expected);
        // A Go-written row omits empty optional fields, including `step`.
        std::fs::write(
            log.path(),
            r#"{"version": 1, "sends": [{"id": "x", "sender_id": "a", "to_email": "b@example.com", "status": "reserved", "reserved_at": "2026-11-30T00:00:00Z"}]}"#,
        )
        .expect("write minimal file");
        let loaded = log.load().expect("load minimal file");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].step, 0);
        assert!(loaded[0].sender_name.is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(log.path())
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn local_history_filters_and_orders_newest_first() {
        let (_dir, log) = log();
        for to in ["one@example.com", "two@example.com", "three@example.com"] {
            log.reserve(&request(to)).expect("reserve");
        }
        let history = log
            .history(&HistoryFilter {
                limit: 2,
                ..HistoryFilter::default()
            })
            .expect("history");
        assert_eq!(history.len(), 2);
        assert_eq!(history[0].to_email, "three@example.com");
        let filtered = log
            .history(&HistoryFilter {
                to_email: "TWO@example.com".into(),
                ..HistoryFilter::default()
            })
            .expect("history");
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].to_email, "two@example.com");
        assert!(log.complete("missing", STATUS_SENT, "", "").is_err());
        assert!(log.complete("x", "bogus", "", "").is_err());
    }
}
