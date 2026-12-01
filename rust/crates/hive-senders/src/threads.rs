//! Outbound conversation store: how a reply finds its way home.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/threads.py`. Reference:
//! `go_hive/go-hive/internal/senders/threads.go`.
//!
//! Every outbound message is stamped with an RFC 5322 `Message-ID` we mint:
//! `<hive.TOKEN@from-domain>`. A well-behaved client echoes it in `In-Reply-To`
//! and appends it to `References`, so an inbound reply carries the opaque
//! token back without plus-addressing or a visible footer.
//!
//! State file: `$HIVE_HOME/senders/threads.json` — a bare object keyed by
//! token, serialized with `json.dump(..., indent=2)`: ASCII-only output, two
//! spaces of indentation, `last_reply_at: null` always present, and no trailing
//! newline. Writes use a temp file in the same directory plus `os.replace`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, SecondsFormat, Utc};
use regex::Regex;
use serde_json::{Map, Value};

use crate::SenderError;
use crate::atomic::write_atomic;
use crate::pyjson;

/// State file name.
pub const THREADS_FILE: &str = "threads.json";
/// `_TOKEN_BYTES`: 8 random bytes -> 16 lowercase hex characters.
pub const TOKEN_BYTES: usize = 8;
/// The token embedded in a Message-ID we minted (`_TOKEN_RE`).
pub const TOKEN_PATTERN: &str = r"(?i)hive\.([a-z0-9]{8,32})@";

/// Clock returning the current instant; tests inject a fixed one.
pub type DateTimeClock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

fn system_now() -> DateTime<Utc> {
    Utc::now()
}

fn now_iso(now: DateTime<Utc>) -> String {
    // Python `datetime.now(UTC).isoformat()`: microseconds only when non-zero
    // and an explicit `+00:00` offset.
    let format = if now.timestamp_subsec_micros() == 0 {
        SecondsFormat::Secs
    } else {
        SecondsFormat::Micros
    };
    now.to_rfc3339_opts(format, false)
}

fn token_regex() -> Option<&'static Regex> {
    static TOKEN_RE: OnceLock<Option<Regex>> = OnceLock::new();
    TOKEN_RE
        .get_or_init(|| Regex::new(TOKEN_PATTERN).ok())
        .as_ref()
}

fn token_hex() -> Result<String, SenderError> {
    let mut buffer = [0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut buffer)
        .map_err(|error| SenderError::Message(format!("os.urandom unavailable: {error}")))?;
    let mut out = String::with_capacity(TOKEN_BYTES * 2);
    for byte in buffer {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

/// `_domain_of`: everything after the first `@`, else `hive.local`.
pub fn domain_of(email: &str) -> String {
    match email.split_once('@') {
        Some((_, domain)) => domain.to_string(),
        None => "hive.local".to_string(),
    }
}

/// `mint_message_id`: return `(message_id, token)`.
pub fn mint_message_id(from_email: &str) -> Result<(String, String), SenderError> {
    let token = token_hex()?;
    Ok((format!("<hive.{token}@{}>", domain_of(from_email)), token))
}

/// `extract_token`: pull our token out of `In-Reply-To` / `References`.
///
/// Header order is the caller's preference order; empty headers are skipped and
/// the captured token is lowercased.
pub fn extract_token(header_values: &[&str]) -> Option<String> {
    let regex = token_regex()?;
    for value in header_values {
        if value.is_empty() {
            continue;
        }
        if let Some(captures) = regex.captures(value) {
            return captures.get(1).map(|token| token.as_str().to_lowercase());
        }
    }
    None
}

/// The outbound identity of one message (`record_send` keyword arguments).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadSend {
    /// Opaque conversation token.
    pub token: String,
    /// RFC 5322 Message-ID.
    pub message_id: String,
    /// Colony that owns the conversation.
    pub colony_id: String,
    /// Sender row id.
    pub sender_id: String,
    /// From address.
    pub from_email: String,
    /// Recipient.
    pub to_email: String,
    /// Subject.
    pub subject: String,
}

/// JSON-backed conversation store.
pub struct ThreadStore {
    dir: PathBuf,
    now: DateTimeClock,
}

impl ThreadStore {
    /// Bind the store to the senders directory (the parent of `threads.json`).
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self::with_clock(dir, Arc::new(system_now))
    }

    /// Bind with an injected clock.
    pub fn with_clock(dir: impl Into<PathBuf>, now: DateTimeClock) -> Self {
        Self {
            dir: dir.into(),
            now,
        }
    }

    /// The default `$HIVE_HOME/senders` store.
    pub fn default_store() -> Result<Self, SenderError> {
        Ok(Self::new(crate::senders_dir()?))
    }

    /// `threads.json` path.
    pub fn path(&self) -> PathBuf {
        self.dir.join(THREADS_FILE)
    }

    /// The state directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// `_load`: missing file -> `{}`; unreadable/non-object -> `{}`.
    pub fn load(&self) -> Map<String, Value> {
        match std::fs::read_to_string(self.path()) {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(map)) => map,
                Ok(_) => Map::new(),
                Err(_) => Map::new(),
            },
            Err(_) => Map::new(),
        }
    }

    /// `_save`: `json.dump(state, f, indent=2)` with no trailing newline.
    pub fn save(&self, state: &Map<String, Value>) -> Result<(), SenderError> {
        let text = pyjson::dumps(&Value::Object(state.clone()), Some(2));
        write_atomic(&self.path(), text.as_bytes(), 0o600)?;
        Ok(())
    }

    /// `record_send`: remember an outbound message.
    pub fn record_send(&self, send: &ThreadSend) -> Result<Map<String, Value>, SenderError> {
        let mut record = Map::new();
        record.insert("token".into(), Value::String(send.token.clone()));
        record.insert("message_id".into(), Value::String(send.message_id.clone()));
        record.insert("colony_id".into(), Value::String(send.colony_id.clone()));
        record.insert("sender_id".into(), Value::String(send.sender_id.clone()));
        record.insert("from_email".into(), Value::String(send.from_email.clone()));
        record.insert("to_email".into(), Value::String(send.to_email.clone()));
        record.insert("subject".into(), Value::String(send.subject.clone()));
        record.insert("sent_at".into(), Value::String(now_iso((self.now)())));
        record.insert("replies".into(), Value::from(0));
        record.insert("last_reply_at".into(), Value::Null);
        record.insert(
            "references".into(),
            Value::Array(vec![Value::String(send.message_id.clone())]),
        );
        let mut state = self.load();
        state.insert(send.token.clone(), Value::Object(record.clone()));
        self.save(&state)?;
        Ok(record)
    }

    /// `get`: resolve a token, or `None` for a token we never minted.
    pub fn get(&self, token: &str) -> Option<Map<String, Value>> {
        self.load().get(token).and_then(Value::as_object).cloned()
    }

    /// `record_reply`: increment the reply counter and stamp `last_reply_at`.
    pub fn record_reply(&self, token: &str) -> Result<Option<Map<String, Value>>, SenderError> {
        let mut state = self.load();
        let Some(Value::Object(mut record)) = state.get(token).cloned() else {
            return Ok(None);
        };
        let replies = record
            .get("replies")
            .and_then(pyjson::int_of)
            .unwrap_or(0)
            .saturating_add(1);
        record.insert("replies".into(), Value::from(replies));
        record.insert("last_reply_at".into(), Value::String(now_iso((self.now)())));
        state.insert(token.to_string(), Value::Object(record.clone()));
        self.save(&state)?;
        Ok(Some(record))
    }

    /// `all_conversations`: values in file insertion order.
    pub fn all_conversations(&self) -> Vec<Map<String, Value>> {
        self.load()
            .values()
            .filter_map(Value::as_object)
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::{TimeZone, Timelike, Utc};
    use serde_json::Value;

    use super::{ThreadSend, ThreadStore, domain_of, extract_token, mint_message_id};

    fn fixed_now() -> chrono::DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .expect("timestamp")
            .with_nanosecond(123_456_000)
            .expect("nanosecond")
    }

    fn store() -> (tempfile::TempDir, ThreadStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let senders = dir.path().join("senders");
        let store = ThreadStore::with_clock(&senders, Arc::new(fixed_now));
        (dir, store)
    }

    fn outbound(token: &str) -> ThreadSend {
        ThreadSend {
            token: token.into(),
            message_id: format!("<{token}@example.com>"),
            colony_id: "colony-1".into(),
            sender_id: "sender-1".into(),
            from_email: "a@example.com".into(),
            to_email: "b@example.com".into(),
            subject: "Hello".into(),
        }
    }

    #[test]
    fn mint_and_extract_round_trip_with_header_order() {
        assert_eq!(domain_of("a@example.com"), "example.com");
        assert_eq!(domain_of("no-at"), "hive.local");
        assert_eq!(domain_of("a@"), "");

        let (message_id, token) = mint_message_id("a@example.com").expect("mint");
        assert!(message_id.starts_with("<hive."));
        assert!(message_id.ends_with("@example.com>"));
        assert_eq!(token.len(), 16);
        assert!(token.chars().all(|ch| ch.is_ascii_hexdigit()));

        assert_eq!(
            extract_token(&["", "garbage", &format!("<{message_id}>")]),
            Some(token)
        );
        assert_eq!(
            extract_token(&[&format!("<HIVE.{}@EXAMPLE.COM>", "ABCDEF12")]),
            Some("abcdef12".into()),
            "regex is case-insensitive and the token is lowercased"
        );
        assert_eq!(extract_token(&["hive.short@"]), None);
        assert_eq!(extract_token(&["hive.abcdefg@"]), None);
        assert_eq!(extract_token(&["hive.abcdefgh@"]), Some("abcdefgh".into()));
    }

    #[test]
    fn record_get_and_reply_round_trip() {
        let (_dir, store) = store();
        let record = store.record_send(&outbound("tok")).expect("record");
        assert_eq!(record["token"], Value::String("tok".into()));
        assert_eq!(record["replies"], Value::from(0));
        assert_eq!(record["last_reply_at"], Value::Null);
        assert_eq!(
            record["sent_at"],
            Value::String("2026-11-30T12:00:00.123456+00:00".into())
        );
        assert_eq!(
            record["references"],
            serde_json::json!(["<tok@example.com>"])
        );

        let fetched = store.get("tok").expect("get");
        assert_eq!(fetched["subject"], Value::String("Hello".into()));
        assert!(store.get("missing").is_none());

        let updated = store
            .record_reply("tok")
            .expect("reply")
            .expect("known token");
        assert_eq!(updated["replies"], Value::from(1));
        assert_eq!(
            updated["last_reply_at"],
            Value::String("2026-11-30T12:00:00.123456+00:00".into())
        );
        assert!(store.record_reply("missing").expect("reply").is_none());
        assert_eq!(store.all_conversations().len(), 1);
    }

    #[test]
    fn isoformat_omits_zero_microseconds_like_python() {
        let dir = tempfile::tempdir().expect("temp dir");
        let exact = Utc
            .with_ymd_and_hms(2026, 11, 30, 12, 0, 0)
            .single()
            .expect("timestamp");
        let store = ThreadStore::with_clock(dir.path().join("senders"), Arc::new(move || exact));
        let record = store.record_send(&outbound("zero")).expect("record");
        assert_eq!(
            record["sent_at"],
            Value::String("2026-11-30T12:00:00+00:00".into())
        );
    }

    #[test]
    fn file_matches_python_indent_two_and_private_mode() {
        let (_dir, store) = store();
        store.record_send(&outbound("tok")).expect("record");
        let text = std::fs::read_to_string(store.path()).expect("read");
        let expected = concat!(
            "{\n",
            "  \"tok\": {\n",
            "    \"token\": \"tok\",\n",
            "    \"message_id\": \"<tok@example.com>\",\n",
            "    \"colony_id\": \"colony-1\",\n",
            "    \"sender_id\": \"sender-1\",\n",
            "    \"from_email\": \"a@example.com\",\n",
            "    \"to_email\": \"b@example.com\",\n",
            "    \"subject\": \"Hello\",\n",
            "    \"sent_at\": \"2026-11-30T12:00:00.123456+00:00\",\n",
            "    \"replies\": 0,\n",
            "    \"last_reply_at\": null,\n",
            "    \"references\": [\n",
            "      \"<tok@example.com>\"\n",
            "    ]\n",
            "  }\n",
            "}"
        );
        assert_eq!(text, expected);
        assert!(!text.ends_with('\n'));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path())
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn non_ascii_fields_are_escaped_like_python() {
        let (_dir, store) = store();
        let mut send = outbound("tok");
        send.subject = "你好 😀".into();
        store.record_send(&send).expect("record");
        let text = std::fs::read_to_string(store.path()).expect("read");
        let escaped = format!(
            r#""subject": "{b}u4f60{b}u597d {b}ud83d{b}ude00""#,
            b = '\\'
        );
        assert!(text.contains(&escaped));
        assert_eq!(
            store.get("tok").expect("get")["subject"],
            serde_json::Value::String("你好 😀".into())
        );
    }

    #[test]
    fn malformed_store_is_treated_as_empty() {
        let (_dir, store) = store();
        std::fs::create_dir_all(store.path().parent().expect("parent")).expect("dir");
        std::fs::write(store.path(), "not json").expect("seed");
        assert!(store.all_conversations().is_empty());
        assert!(store.record_reply("tok").expect("reply").is_none());
        store.record_send(&outbound("tok")).expect("record");
        assert_eq!(store.all_conversations().len(), 1);
    }
}
