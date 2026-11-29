//! Queens writing to each other: recipients, chain depth, the daily limit,
//! letter phrasing and delivery.
//!
//! Parity: `framework/server/queen_mail.py` (`QueenMail.correspondents`,
//! `send`, `deliver_reply`, `_reserve`, `_log`, `_said`, `_letter`,
//! `_reply_letter`, `_reply_text`, `_reply`). Delivery to a session or a
//! Claude Code conversation goes through [`MailDelivery`]; queen lookup goes
//! through [`QueenDirectory`]; nothing here opens a socket or starts a
//! process.
//!
//! A chain is one hop further down the deepest letter or reply that entered
//! the conversation since anyone else spoke there; a new chain starts at
//! depth 1. A chain stops at `queen_mail.max_depth` hops, and a queen sends at
//! most `daily_limit` letters a day (replies don't count).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Local, SecondsFormat};
use serde::Serialize;
use uuid::Uuid;

use super::store::{
    AuditRecord, InMemoryMailStore, KIND_MESSAGE, KIND_REPLY, MailStore, daily_counts,
};
use crate::config::{Contact, QueenMailConfig};
use crate::crypto::{constant_time_eq, hex, hmac_sha256};
use crate::directory::QueenDirectory;
use crate::error::{ChannelError, QueenMailError, py_repr_string};
use crate::output::{QueenOutput, reply_text};

/// The channel name that marks a queen's sessions with her correspondents.
pub const CHANNEL: &str = "queens";
/// The token header a Claude Code queen's MCP server sends.
pub const TOKEN_HEADER: &str = "X-Queen-Mail-Token";
/// Letters whose return address is remembered.
pub const LETTERS_KEPT: usize = 2000;

/// What set off what a queen writes next: the hop id and how deep the chain
/// had come. (Python uses an `(id, depth)` tuple.)
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Clause {
    /// The hop id.
    pub hop: String,
    /// Chain depth of that hop.
    pub depth: i64,
}

impl Clause {
    /// Build a clause.
    pub fn new(hop: impl Into<String>, depth: i64) -> Self {
        Self {
            hop: hop.into(),
            depth,
        }
    }
}

/// The result of a successful `message_queen`: `{"sent", "to", "depth"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SentLetter {
    /// The hop id.
    pub sent: String,
    /// The recipient queen id.
    pub to: String,
    /// Chain depth of the new hop.
    pub depth: i64,
}

/// What happened to a reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReplyOutcome {
    /// Delivered; carries the session/conversation ref that got it.
    Delivered(String),
    /// Not delivered; the reason matches the audit record's `dropped`.
    Dropped(String),
}

/// Time source for the audit log and the daily limit; tests fix it.
pub trait MailClock: Send + Sync {
    /// `isoformat(timespec="seconds")`, local time with numeric offset.
    fn now_iso(&self) -> String;
    /// The local date, `YYYY-MM-DD`.
    fn today(&self) -> String;
}

/// The system clock.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMailClock;

impl MailClock for SystemMailClock {
    fn now_iso(&self) -> String {
        Local::now().to_rfc3339_opts(SecondsFormat::Secs, false)
    }

    fn today(&self) -> String {
        Local::now().date_naive().format("%Y-%m-%d").to_string()
    }
}

/// The mapping a Claude Code queen's conversation ref needs: which queen it
/// belongs to, and what set off the turn now queued in it.
///
/// Parity: `queen_mail.py::send_from_conversation`'s
/// `claude_code.queen_of(ref)` / `cause_of(ref)`.
pub trait ConversationPeers: Send + Sync {
    /// The queen whose conversation `reference` is, while she is configured.
    fn queen_of(&self, reference: &str) -> Option<String>;

    /// What set off the turn now running/queued in `reference`.
    fn cause_of(&self, reference: &str) -> Option<Clause>;
}

/// Delivery of a letter or reply into a Hive session or a Claude Code
/// conversation.
///
/// Parity: the parts of `queen_mail.py::_send_to_hive_queen`,
/// `deliver_reply` and `claude_code_queens.py::ClaudeCodeQueens` that touch a
/// session. Implementations wrap a `ChannelHost` / `ClaudeConversations`.
#[async_trait]
pub trait MailDelivery: Send + Sync {
    /// Hand a letter to `to_queen`'s session with `writer` (opening it when
    /// needed) and return that session's id. `letter` is the full text the
    /// queen reads; `display_text` is what the dashboard shows.
    #[allow(clippy::too_many_arguments)]
    async fn deliver_letter(
        &self,
        to_queen: &str,
        writer: &str,
        from_ref: &str,
        name: &str,
        letter: &str,
        display_text: &str,
        correlation_id: &str,
    ) -> Result<String, ChannelError>;

    /// Take a reply to the writer's session `reply_to`; return the session id
    /// that got it.
    async fn deliver_reply(
        &self,
        writer: &str,
        reply_to: &str,
        letter: &str,
        display_text: &str,
        correlation_id: &str,
    ) -> Result<String, ChannelError>;

    /// Queue a letter for a Claude Code queen's conversation with `writer`;
    /// return its conversation ref.
    fn deliver_to_claude(
        &self,
        to_queen: &str,
        writer: &str,
        from_ref: &str,
        letter: &str,
        hop: &str,
        depth: i64,
    ) -> Result<String, ChannelError>;

    /// Queue a reply into the Claude Code conversation `to_ref`; `false` when
    /// the ref is unknown.
    fn deliver_reply_to_claude(
        &self,
        to_ref: &str,
        letter: &str,
        hop: &str,
        depth: i64,
    ) -> Result<bool, ChannelError>;
}

/// How a queen's words appear to another: the `"[Name(queen_id)]: text"` a
/// chat app's message has. A `"[...]:"` inside the text is broken up so the
/// words can't be credited to someone else.
///
/// Parity: `queen_mail.py::_said`.
pub fn said(name: &str, queen_id: &str, text: &str) -> String {
    format!("[{name}({queen_id})]: {}", text.replace("]:", "] :"))
}

/// What a queen reads when a letter is handed to her.
///
/// Parity: `queen_mail.py::_letter`.
pub fn letter_text(name: &str, queen_id: &str, text: &str) -> String {
    format!(
        "(A letter from {name}, another queen, sent with message_queen. What you say in this conversation \
goes back to her, so just answer here; you don't need message_queen to reply.)\n{}",
        said(name, queen_id, text)
    )
}

/// What a writer reads when the queen she wrote to answers.
///
/// Parity: `queen_mail.py::_reply_letter`.
pub fn reply_letter_text(name: &str, queen_id: &str, text: &str) -> String {
    format!(
        "(A reply from {name} to your message_queen letter. To go on, write to her again.)\n{}",
        said(name, queen_id, text)
    )
}

/// Mint one hop id: `hop_` and twelve hex characters.
///
/// Parity: `queen_mail.py::_hop_id`.
pub fn new_hop_id() -> String {
    let simple = Uuid::new_v4().simple().to_string();
    format!("hop_{}", &simple[..12])
}

/// Letters between queens, in one server.
pub struct QueenMail {
    config: QueenMailConfig,
    directory: Arc<dyn QueenDirectory>,
    delivery: Arc<dyn MailDelivery>,
    store: Arc<dyn MailStore>,
    clock: Arc<dyn MailClock>,
    /// Claude Code conversation mapping, when the server wires one.
    peers: Option<Arc<dyn ConversationPeers>>,
    secret: [u8; 32],
    /// Recent hops' return address (a reply goes back where the letter it
    /// answers came from); bounded at [`LETTERS_KEPT`].
    letters: VecDeque<(String, String)>,
    /// The latest return address of each (queen, writer) thread.
    routes: BTreeMap<(String, String), String>,
    /// Per session, from the inputs that entered its conversation since
    /// anyone else last spoke there: the newest hop it answers.
    answering: BTreeMap<String, String>,
    /// Per session, the deepest hop of the chain.
    depth: BTreeMap<String, i64>,
    /// Our deliveries not yet committed: correlation id -> (session, hop,
    /// depth).
    pending: BTreeMap<String, (String, String, i64)>,
    day: String,
    sent: BTreeMap<String, i64>,
    subscribed: BTreeSet<String>,
}

impl QueenMail {
    /// Build the service. The token secret is fresh per process (two UUIDs of
    /// entropy), like upstream's `secrets.token_bytes(32)`.
    pub fn new(
        config: QueenMailConfig,
        directory: Arc<dyn QueenDirectory>,
        delivery: Arc<dyn MailDelivery>,
        store: Arc<dyn MailStore>,
    ) -> Self {
        let mut secret = [0u8; 32];
        secret[..16].copy_from_slice(Uuid::new_v4().as_bytes());
        secret[16..].copy_from_slice(Uuid::new_v4().as_bytes());
        Self::with_secret(config, directory, delivery, store, secret)
    }

    /// Build the service with a fixed token secret (tests, restart parity).
    pub fn with_secret(
        config: QueenMailConfig,
        directory: Arc<dyn QueenDirectory>,
        delivery: Arc<dyn MailDelivery>,
        store: Arc<dyn MailStore>,
        secret: [u8; 32],
    ) -> Self {
        Self {
            config,
            directory,
            delivery,
            store,
            clock: Arc::new(SystemMailClock),
            peers: None,
            secret,
            letters: VecDeque::new(),
            routes: BTreeMap::new(),
            answering: BTreeMap::new(),
            depth: BTreeMap::new(),
            pending: BTreeMap::new(),
            day: String::new(),
            sent: BTreeMap::new(),
            subscribed: BTreeSet::new(),
        }
    }

    /// An in-memory service for tests: empty directory and store.
    pub fn in_memory(
        config: QueenMailConfig,
        directory: Arc<dyn QueenDirectory>,
        delivery: Arc<dyn MailDelivery>,
    ) -> Self {
        Self::new(
            config,
            directory,
            delivery,
            Arc::new(InMemoryMailStore::new()),
        )
    }

    /// Replace the clock.
    pub fn with_clock(mut self, clock: Arc<dyn MailClock>) -> Self {
        self.clock = clock;
        self
    }

    /// Wire the Claude Code conversation mapping (`queen_of` / `cause_of`).
    pub fn with_conversations(mut self, peers: Arc<dyn ConversationPeers>) -> Self {
        self.peers = Some(peers);
        self
    }

    /// The configuration.
    pub fn config(&self) -> &QueenMailConfig {
        &self.config
    }

    /// Replace the configuration (the server re-reads it before serving).
    pub fn set_config(&mut self, config: QueenMailConfig) {
        self.config = config;
    }

    /// The token that lets a Claude Code run write from conversation `ref`,
    /// and from it alone.
    ///
    /// Parity: `queen_mail.py::token_for` (`hmac.new(secret, ref, sha256)`).
    pub fn token_for(&self, reference: &str) -> String {
        hex(&hmac_sha256(&self.secret, reference.as_bytes()))
    }

    /// Whether `token` is the token of conversation `ref` (constant-time,
    /// and an empty ref never authorizes).
    ///
    /// Parity: `queen_mail.py::authorizes`.
    pub fn authorizes(&self, reference: &str, token: &str) -> bool {
        !reference.is_empty()
            && constant_time_eq(token.as_bytes(), self.token_for(reference).as_bytes())
    }

    /// The queens `queen_id` may write to: every queen taking part but her.
    pub fn correspondents(&self, queen_id: Option<&str>) -> Vec<Contact> {
        self.config
            .correspondents(queen_id, self.directory.as_ref())
    }

    /// `queen_id`'s name, as letters and replies show it.
    ///
    /// Parity: `queen_mail.py::name_of`.
    pub fn name_of(&self, queen_id: &str) -> String {
        if let Some(queen) = self.config.claude(queen_id) {
            return queen.name.clone();
        }
        self.directory.name_of(queen_id)
    }

    /// What set off the queen's next words in `session_id`, if a letter or
    /// reply did.
    pub fn cause_of(&self, session_id: &str) -> Option<Clause> {
        let depth = *self.depth.get(session_id)?;
        Some(Clause::new(self.answering.get(session_id)?, depth))
    }

    /// Record that `session_id`'s conversation answered `clause` (used by
    /// event wiring when an input lands).
    pub fn note_input(&mut self, session_id: &str, clause: Clause) {
        self.answering.insert(session_id.to_string(), clause.hop);
        self.depth.insert(session_id.to_string(), clause.depth);
    }

    /// Handle a `client_input_committed`: our delivery sets the causes it
    /// answers; anyone else's input starts a new chain.
    ///
    /// Parity: `queen_mail.py::_watch`'s `on_event`.
    pub fn on_input_committed(&mut self, session_id: &str, correlation_id: Option<&str>) {
        let ours = correlation_id.and_then(|id| self.pending.remove(id));
        match ours {
            Some((owner, hop, depth)) if owner == session_id => {
                self.answering.insert(session_id.to_string(), hop);
                let deepest = self.depth.get(session_id).copied().unwrap_or(0).max(depth);
                self.depth.insert(session_id.to_string(), deepest);
            }
            _ => {
                self.answering.remove(session_id);
                self.depth.remove(session_id);
            }
        }
    }

    /// Keep the causes and route when the conversation moves to a new
    /// session.
    ///
    /// Parity: `queen_mail.py::_watch`'s `SESSION_FORKED` branch.
    pub fn on_forked(&mut self, old_id: &str, new_id: &str) {
        if let Some(hop) = self.answering.get(old_id).cloned() {
            self.answering.insert(new_id.to_string(), hop);
        }
        if let Some(depth) = self.depth.get(old_id).copied() {
            self.depth.insert(new_id.to_string(), depth);
        }
    }

    /// Where a reply to `queen`'s next words goes: the session of the letter
    /// her turn answers, else the writer's latest route, else the session's
    /// `reply_to` metadata.
    ///
    /// Parity: `queen_mail.py::_reply`.
    pub fn reply_target(
        &self,
        queen: &str,
        writer: &str,
        cause: Option<&Clause>,
        meta_reply_to: Option<&str>,
    ) -> Option<String> {
        cause
            .and_then(|clause| {
                self.letters
                    .iter()
                    .find(|(hop, _)| hop == &clause.hop)
                    .map(|(_, origin)| origin.clone())
            })
            .or_else(|| {
                self.routes
                    .get(&(queen.to_string(), writer.to_string()))
                    .cloned()
            })
            .or_else(|| meta_reply_to.map(str::to_string))
    }

    /// Note a delivery so the next `client_input_committed` can be matched;
    /// returns the correlation id to send it with.
    pub fn expect(&mut self, session_id: &str, hop: &str, depth: i64) -> String {
        let correlation = Uuid::new_v4().simple().to_string();
        self.pending.insert(
            correlation.clone(),
            (session_id.to_string(), hop.to_string(), depth),
        );
        correlation
    }

    /// Hand `text` from `writer` (whose session/conversation is `from_ref`)
    /// to `to_queen`.
    ///
    /// Parity: `queen_mail.py::_send`.
    pub async fn send(
        &mut self,
        writer: Option<&str>,
        from_ref: &str,
        to_queen: &str,
        text: &str,
        cause: Option<&Clause>,
    ) -> Result<SentLetter, QueenMailError> {
        let text = text.trim().to_string();
        let taking_part: BTreeSet<String> = self
            .correspondents(None)
            .into_iter()
            .map(|contact| contact.id)
            .collect();
        let writer = match writer.filter(|writer| !writer.is_empty()) {
            Some(writer) if taking_part.contains(writer) => writer,
            _ => {
                return Err(QueenMailError::new(
                    "You don't take part in queen mail (queen_mail in configuration.json)",
                ));
            }
        };
        if text.is_empty() {
            return Err(QueenMailError::new("The message is empty"));
        }
        if to_queen == writer {
            return Err(QueenMailError::new("That's your own id"));
        }
        if !taking_part.contains(to_queen) {
            return Err(QueenMailError::new(format!(
                "There's no queen {} to write to; list_queens names them",
                py_repr_string(to_queen)
            )));
        }
        let depth = cause.map(|clause| clause.depth + 1).unwrap_or(1);
        if depth > self.config.max_depth {
            return Err(QueenMailError::new(format!(
                "This chain of letters already has {} hops, the most queen_mail.max_depth allows. \
It starts again when someone else writes to you.",
                self.config.max_depth
            )));
        }
        if !self.reserve(writer) {
            return Err(QueenMailError::new(format!(
                "You've sent {} letters today, the most queen_mail.daily_limit allows",
                self.config.daily_limit
            )));
        }

        let name = self.name_of(writer);
        let hop = new_hop_id();
        self.remember_letter(&hop, from_ref);
        self.routes.insert(
            (to_queen.to_string(), writer.to_string()),
            from_ref.to_string(),
        );
        let letter = letter_text(&name, writer, &text);
        let display = said(&name, writer, &text);
        let caused_by = cause.map(|clause| clause.hop.clone());
        let target = if self.config.claude(to_queen).is_some() {
            match self
                .delivery
                .deliver_to_claude(to_queen, writer, from_ref, &letter, &hop, depth)
            {
                Ok(reference) => reference,
                Err(error) => {
                    self.release(writer);
                    return Err(QueenMailError::new(error.message));
                }
            }
        } else {
            let correlation = self.expect("", &hop, depth);
            match self
                .delivery
                .deliver_letter(
                    to_queen,
                    writer,
                    from_ref,
                    &name,
                    &letter,
                    &display,
                    &correlation,
                )
                .await
            {
                Ok(session_id) => {
                    if let Some(entry) = self.pending.get_mut(&correlation) {
                        entry.0 = session_id.clone();
                    }
                    session_id
                }
                Err(error) => {
                    self.pending.remove(&correlation);
                    self.release(writer);
                    return Err(QueenMailError::new(format!(
                        "{to_queen} can't take letters now: {}",
                        error.message
                    )));
                }
            }
        };
        self.log_hop(
            KIND_MESSAGE,
            writer,
            to_queen,
            from_ref,
            &target,
            caused_by.as_deref(),
            depth,
            text.chars().count(),
            Some(&hop),
            None,
        );
        Ok(SentLetter {
            sent: hop,
            to: to_queen.to_string(),
            depth,
        })
    }

    /// Hand `text` from a Claude Code queen's conversation `reference` to
    /// `to_queen`.
    ///
    /// Parity: `queen_mail.py::send_from_conversation`.
    pub async fn send_from_conversation(
        &mut self,
        reference: &str,
        to_queen: &str,
        text: &str,
    ) -> Result<SentLetter, QueenMailError> {
        let writer = self
            .peers
            .as_ref()
            .and_then(|peers| peers.queen_of(reference))
            .ok_or_else(|| QueenMailError::new("This conversation isn't known to Hive"))?;
        let cause = self
            .peers
            .as_ref()
            .and_then(|peers| peers.cause_of(reference));
        self.send(Some(&writer), reference, to_queen, text, cause.as_ref())
            .await
    }

    /// Take `text`, what `queen` said in her conversation `from_ref` with
    /// `writer`, to `reply_to`.
    ///
    /// Parity: `queen_mail.py::deliver_reply`.
    pub async fn deliver_reply(
        &mut self,
        queen: &str,
        writer: &str,
        reply_to: Option<&str>,
        text: &str,
        cause: Option<&Clause>,
        from_ref: &str,
    ) -> ReplyOutcome {
        let caused_by = cause.map(|clause| clause.hop.clone());
        let depth = cause.map(|clause| clause.depth + 1).unwrap_or(1);
        let chars = text.chars().count();
        let dropped = |engine: &Self, reason: &str, to_ref: &str| {
            engine.log_hop(
                KIND_REPLY,
                queen,
                writer,
                from_ref,
                to_ref,
                caused_by.as_deref(),
                depth,
                chars,
                None,
                Some(reason),
            );
            ReplyOutcome::Dropped(reason.to_string())
        };
        if depth > self.config.max_depth {
            return dropped(self, "max_depth", reply_to.unwrap_or(""));
        }
        if !(self.config.includes(queen) && self.config.includes(writer)) {
            return dropped(self, "off", reply_to.unwrap_or(""));
        }
        let reply_to = match reply_to.filter(|to| !to.is_empty()) {
            Some(reply_to) => reply_to,
            None => return dropped(self, "unreachable", ""),
        };
        let name = self.name_of(queen);
        let hop = new_hop_id();
        let letter = reply_letter_text(&name, queen, text);
        let display = said(&name, queen, text);

        if crate::claude_code::is_conversation_ref(reply_to) {
            match self
                .delivery
                .deliver_reply_to_claude(reply_to, &letter, &hop, depth)
            {
                Ok(true) => {
                    self.log_hop(
                        KIND_REPLY,
                        queen,
                        writer,
                        from_ref,
                        reply_to,
                        caused_by.as_deref(),
                        depth,
                        chars,
                        Some(&hop),
                        None,
                    );
                    ReplyOutcome::Delivered(reply_to.to_string())
                }
                Ok(false) => dropped(self, "unreachable", reply_to),
                Err(_) => dropped(self, "unreachable", reply_to),
            }
        } else {
            let correlation = self.expect(reply_to, &hop, depth);
            match self
                .delivery
                .deliver_reply(writer, reply_to, &letter, &display, &correlation)
                .await
            {
                Ok(session_id) => {
                    self.log_hop(
                        KIND_REPLY,
                        queen,
                        writer,
                        from_ref,
                        &session_id,
                        caused_by.as_deref(),
                        depth,
                        chars,
                        Some(&hop),
                        None,
                    );
                    ReplyOutcome::Delivered(session_id)
                }
                Err(_) => {
                    self.pending.remove(&correlation);
                    dropped(self, "unavailable", reply_to)
                }
            }
        }
    }

    /// Handle one [`QueenOutput`] from a Hive queen's session with `writer`:
    /// phrase it and deliver it back.
    ///
    /// Parity: `queen_mail.py::_reply`.
    pub async fn handle_output(
        &mut self,
        queen: &str,
        writer: &str,
        output: &QueenOutput,
        meta_reply_to: Option<&str>,
    ) -> Option<ReplyOutcome> {
        let text = reply_text(output);
        if text.is_empty() {
            return None;
        }
        let cause = self.cause_of(&output.session_id);
        let reply_to = self.reply_target(queen, writer, cause.as_ref(), meta_reply_to);
        Some(
            self.deliver_reply(
                queen,
                writer,
                reply_to.as_deref(),
                &text,
                cause.as_ref(),
                &output.session_id,
            )
            .await,
        )
    }

    /// Whether a session is already subscribed back to the writer.
    pub fn is_subscribed(&self, session_id: &str) -> bool {
        self.subscribed.contains(session_id)
    }

    /// Mark a session as subscribed back to its writer.
    pub fn mark_subscribed(&mut self, session_id: &str) {
        self.subscribed.insert(session_id.to_string());
    }

    /// The audit records written so far.
    pub fn read_audit(&self) -> Vec<AuditRecord> {
        self.store.read_audit()
    }

    /// The store (queue inspection, tests).
    pub fn store(&self) -> &Arc<dyn MailStore> {
        &self.store
    }

    /// The delivery seam (tests).
    pub fn delivery(&self) -> &Arc<dyn MailDelivery> {
        &self.delivery
    }

    fn remember_letter(&mut self, hop: &str, from_ref: &str) {
        self.letters
            .push_back((hop.to_string(), from_ref.to_string()));
        while self.letters.len() > LETTERS_KEPT {
            self.letters.pop_front();
        }
    }

    fn reserve(&mut self, queen_id: &str) -> bool {
        let today = self.clock.today();
        if today != self.day {
            self.day = today.clone();
            self.sent = daily_counts(&self.store.read_audit(), &today);
        }
        let count = self.sent.get(queen_id).copied().unwrap_or(0);
        if count >= self.config.daily_limit {
            return false;
        }
        self.sent.insert(queen_id.to_string(), count + 1);
        true
    }

    fn release(&mut self, queen_id: &str) {
        let count = self.sent.get(queen_id).copied().unwrap_or(0);
        self.sent.insert(queen_id.to_string(), (count - 1).max(0));
    }

    #[allow(clippy::too_many_arguments)]
    fn log_hop(
        &self,
        kind: &str,
        sender: &str,
        recipient: &str,
        from_session: &str,
        to_session: &str,
        caused_by: Option<&str>,
        depth: i64,
        chars: usize,
        hop: Option<&str>,
        dropped: Option<&str>,
    ) {
        let record = AuditRecord {
            id: hop.map(str::to_string).unwrap_or_else(new_hop_id),
            at: self.clock.now_iso(),
            kind: kind.to_string(),
            from: sender.to_string(),
            to: recipient.to_string(),
            from_session: from_session.to_string(),
            to_session: to_session.to_string(),
            caused_by: caused_by.map(str::to_string),
            depth,
            chars: i64::try_from(chars).unwrap_or(i64::MAX),
            dropped: dropped.map(str::to_string),
        };
        // Best-effort: the letter has already been handed over, so an audit
        // write failure must not turn a delivered letter into an error.
        let _ = self.store.append_audit(&record);
    }
}

/// The wording of a dropped reply's log line, for tests and diagnostics.
pub fn drop_reason_rank(reason: &str) -> u8 {
    match reason {
        "max_depth" => 0,
        "off" => 1,
        "unreachable" => 2,
        "unavailable" => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use serde_json::json;

    use crate::config::{QueenMailConfig, queen_mail_config};

    struct FakeDirectory(Vec<Contact>);

    impl QueenDirectory for FakeDirectory {
        fn list(&self) -> Vec<Contact> {
            self.0.clone()
        }

        fn name_of(&self, queen_id: &str) -> String {
            self.0
                .iter()
                .find(|contact| contact.id == queen_id)
                .map(|contact| contact.name.clone())
                .unwrap_or_else(|| queen_id.to_string())
        }
    }

    type LetterCall = (String, String, String, String, String);
    type ReplyCall = (String, String, String, String);
    type ClaudeCall = (String, String, String);

    #[derive(Default)]
    struct FakeDelivery {
        letters: Mutex<Vec<LetterCall>>,
        replies: Mutex<Vec<ReplyCall>>,
        claude_letters: Mutex<Vec<ClaudeCall>>,
        claude_replies: Mutex<Vec<(String, String)>>,
        fail_letter: bool,
        fail_reply: bool,
        claude_reply_known: bool,
    }

    #[async_trait]
    impl MailDelivery for FakeDelivery {
        async fn deliver_letter(
            &self,
            to_queen: &str,
            writer: &str,
            from_ref: &str,
            name: &str,
            letter: &str,
            display_text: &str,
            correlation_id: &str,
        ) -> Result<String, ChannelError> {
            if self.fail_letter {
                return Err(ChannelError::queen_unavailable("s-target"));
            }
            self.letters.lock().unwrap().push((
                to_queen.to_string(),
                writer.to_string(),
                from_ref.to_string(),
                letter.to_string(),
                correlation_id.to_string(),
            ));
            assert!(!name.is_empty());
            assert!(!display_text.is_empty());
            Ok("s-target".to_string())
        }

        async fn deliver_reply(
            &self,
            writer: &str,
            reply_to: &str,
            letter: &str,
            display_text: &str,
            correlation_id: &str,
        ) -> Result<String, ChannelError> {
            if self.fail_reply {
                return Err(ChannelError::queen_unavailable(reply_to));
            }
            self.replies.lock().unwrap().push((
                writer.to_string(),
                reply_to.to_string(),
                letter.to_string(),
                correlation_id.to_string(),
            ));
            assert!(!display_text.is_empty());
            Ok(reply_to.to_string())
        }

        fn deliver_to_claude(
            &self,
            to_queen: &str,
            writer: &str,
            from_ref: &str,
            letter: &str,
            _hop: &str,
            _depth: i64,
        ) -> Result<String, ChannelError> {
            self.claude_letters.lock().unwrap().push((
                to_queen.to_string(),
                writer.to_string(),
                letter.to_string(),
            ));
            Ok(format!("claude_code:{to_queen}:s-{from_ref}"))
        }

        fn deliver_reply_to_claude(
            &self,
            to_ref: &str,
            letter: &str,
            _hop: &str,
            _depth: i64,
        ) -> Result<bool, ChannelError> {
            self.claude_replies
                .lock()
                .unwrap()
                .push((to_ref.to_string(), letter.to_string()));
            Ok(self.claude_reply_known)
        }
    }

    struct FixedClock;
    impl MailClock for FixedClock {
        fn now_iso(&self) -> String {
            "2026-11-30T01:02:03+08:00".to_string()
        }
        fn today(&self) -> String {
            "2026-11-30".to_string()
        }
    }

    fn directory() -> Arc<FakeDirectory> {
        Arc::new(FakeDirectory(vec![
            Contact {
                id: "queen_growth".into(),
                name: "Growth".into(),
                title: "growth".into(),
            },
            Contact {
                id: "queen_sales".into(),
                name: "Sales".into(),
                title: "sales".into(),
            },
            Contact {
                id: "claude_helper".into(),
                name: "Claude".into(),
                title: "Claude Code".into(),
            },
        ]))
    }

    fn config(value: serde_json::Value) -> QueenMailConfig {
        queen_mail_config(&value)
    }

    fn engine(config: QueenMailConfig, delivery: Arc<FakeDelivery>) -> QueenMail {
        QueenMail::new(
            config,
            directory(),
            delivery,
            Arc::new(InMemoryMailStore::new()),
        )
        .with_clock(Arc::new(FixedClock))
    }

    fn enabled() -> QueenMailConfig {
        config(json!({
            "queen_mail": {
                "enabled": true,
                "claude_code": {"claude_helper": {"name": "Claude"}}
            }
        }))
    }

    #[tokio::test]
    async fn send_validates_in_upstream_order() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());

        let error = mail
            .send(None, "s-1", "queen_sales", "hi", None)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "You don't take part in queen mail (queen_mail in configuration.json)"
        );
        let error = mail
            .send(Some("stranger"), "s-1", "queen_sales", "hi", None)
            .await
            .unwrap_err();
        assert!(error.message.starts_with("You don't take part"));
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_sales", "   ", None)
            .await
            .unwrap_err();
        assert_eq!(error.message, "The message is empty");
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_growth", "hi", None)
            .await
            .unwrap_err();
        assert_eq!(error.message, "That's your own id");
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_nope", "hi", None)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "There's no queen 'queen_nope' to write to; list_queens names them"
        );
        assert!(delivery.letters.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn send_delivers_the_letter_and_writes_the_audit_line() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());
        let sent = mail
            .send(Some("queen_growth"), "s-1", "queen_sales", " 你好 ", None)
            .await
            .unwrap();
        assert_eq!(sent.to, "queen_sales");
        assert_eq!(sent.depth, 1);
        assert!(sent.sent.starts_with("hop_"));
        assert_eq!(sent.sent.len(), 4 + 12);

        let letters = delivery.letters.lock().unwrap();
        assert_eq!(letters.len(), 1);
        assert!(
            letters[0]
                .3
                .starts_with("(A letter from Growth, another queen")
        );
        assert!(letters[0].3.contains("[Growth(queen_growth)]: 你好"));
        assert!(!letters[0].4.is_empty());

        let audit = mail.read_audit();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].kind, "message");
        assert_eq!(audit[0].from, "queen_growth");
        assert_eq!(audit[0].to, "queen_sales");
        assert_eq!(audit[0].to_session, "s-target");
        assert_eq!(audit[0].depth, 1);
        assert_eq!(audit[0].chars, 2); // code points, not bytes
        assert_eq!(audit[0].at, "2026-11-30T01:02:03+08:00");
        assert_eq!(audit[0].caused_by, None);
    }

    #[tokio::test]
    async fn depth_counts_hops_and_stops_at_max_depth() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery);
        let cause = Clause::new("hop_000000000001", 8);
        let error = mail
            .send(
                Some("queen_growth"),
                "s-1",
                "queen_sales",
                "hi",
                Some(&cause),
            )
            .await
            .unwrap_err();
        assert!(
            error
                .message
                .starts_with("This chain of letters already has 8 hops")
        );
        // A chain one below the cap makes the next hop at the cap.
        let cause = Clause::new("hop_000000000002", 7);
        let sent = mail
            .send(
                Some("queen_growth"),
                "s-1",
                "queen_sales",
                "hi",
                Some(&cause),
            )
            .await
            .unwrap();
        assert_eq!(sent.depth, 8);
        assert_eq!(
            mail.read_audit()[0].caused_by.as_deref(),
            Some("hop_000000000002")
        );
    }

    #[tokio::test]
    async fn daily_limit_counts_messages_not_replies_and_survives_restart() {
        let delivery = Arc::new(FakeDelivery::default());
        let config = config(json!({
            "queen_mail": {"enabled": true, "daily_limit": 2, "max_depth": 8}
        }));
        let store = Arc::new(InMemoryMailStore::new());
        // Seed today's audit with one already-sent letter for the writer.
        store
            .append_audit(&AuditRecord {
                id: "hop_seed".into(),
                at: "2026-11-30T00:00:00+08:00".into(),
                kind: "message".into(),
                from: "queen_growth".into(),
                to: "queen_sales".into(),
                from_session: "s-0".into(),
                to_session: "s-1".into(),
                caused_by: None,
                depth: 1,
                chars: 2,
                dropped: None,
            })
            .unwrap();
        store
            .append_audit(&AuditRecord {
                id: "hop_reply".into(),
                at: "2026-11-30T00:00:01+08:00".into(),
                kind: "reply".into(),
                from: "queen_growth".into(),
                to: "queen_sales".into(),
                from_session: "s-0".into(),
                to_session: "s-1".into(),
                caused_by: None,
                depth: 1,
                chars: 2,
                dropped: None,
            })
            .unwrap();
        let mut mail =
            QueenMail::new(config, directory(), delivery, store).with_clock(Arc::new(FixedClock));
        mail.send(Some("queen_growth"), "s-1", "queen_sales", "one", None)
            .await
            .unwrap();
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_sales", "two", None)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "You've sent 2 letters today, the most queen_mail.daily_limit allows"
        );
    }

    #[tokio::test]
    async fn failed_delivery_releases_the_daily_slot() {
        let delivery = Arc::new(FakeDelivery {
            fail_letter: true,
            ..FakeDelivery::default()
        });
        let config = config(json!({
            "queen_mail": {"enabled": true, "daily_limit": 1}
        }));
        let mut mail = engine(config, delivery);
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_sales", "hi", None)
            .await
            .unwrap_err();
        assert_eq!(
            error.message,
            "queen_sales can't take letters now: The queen of session 's-target' can't be started"
        );
        // The slot was released, so a retry can still be attempted.
        let error = mail
            .send(Some("queen_growth"), "s-1", "queen_sales", "hi", None)
            .await
            .unwrap_err();
        assert!(error.message.contains("can't take letters now"));
        assert!(mail.read_audit().is_empty());
    }

    #[tokio::test]
    async fn send_to_claude_queen_returns_the_conversation_ref() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());
        let sent = mail
            .send(Some("queen_growth"), "s-1", "claude_helper", "hello", None)
            .await
            .unwrap();
        assert_eq!(sent.depth, 1);
        let letters = delivery.claude_letters.lock().unwrap();
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].0, "claude_helper");
        assert!(letters[0].2.contains("(A letter from Growth"));
        assert_eq!(
            mail.read_audit()[0].to_session,
            "claude_code:claude_helper:s-s-1"
        );
    }

    #[tokio::test]
    async fn replies_drop_or_deliver_with_upstream_reasons() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());

        let outcome = mail
            .deliver_reply("queen_sales", "queen_growth", None, "hi", None, "s-2")
            .await;
        assert_eq!(outcome, ReplyOutcome::Dropped("unreachable".to_string()));

        let cause = Clause::new("hop_000000000009", 8);
        let outcome = mail
            .deliver_reply(
                "queen_sales",
                "queen_growth",
                Some("s-1"),
                "hi",
                Some(&cause),
                "s-2",
            )
            .await;
        assert_eq!(outcome, ReplyOutcome::Dropped("max_depth".to_string()));

        let outcome = mail
            .deliver_reply(
                "queen_sales",
                "queen_growth",
                Some("s-1"),
                "你好",
                None,
                "s-2",
            )
            .await;
        assert_eq!(outcome, ReplyOutcome::Delivered("s-1".to_string()));
        let replies = delivery.replies.lock().unwrap();
        assert_eq!(replies.len(), 1);
        assert!(
            replies[0]
                .2
                .starts_with("(A reply from Sales to your message_queen letter.")
        );
        assert!(replies[0].2.contains("[Sales(queen_sales)]: 你好"));

        let audit = mail.read_audit();
        let kinds: Vec<(&str, Option<&str>)> = audit
            .iter()
            .map(|record| (record.kind.as_str(), record.dropped.as_deref()))
            .collect();
        assert_eq!(
            kinds,
            vec![
                ("reply", Some("unreachable")),
                ("reply", Some("max_depth")),
                ("reply", None)
            ]
        );
        assert_eq!(audit[2].chars, 2);
        assert_eq!(audit[2].to_session, "s-1");
    }

    #[tokio::test]
    async fn reply_to_claude_conversation_uses_the_ref() {
        let delivery = Arc::new(FakeDelivery {
            claude_reply_known: true,
            ..FakeDelivery::default()
        });
        let mut mail = engine(enabled(), delivery.clone());
        let outcome = mail
            .deliver_reply(
                "queen_sales",
                "queen_growth",
                Some("claude_code:claude_helper:s-1"),
                "back",
                None,
                "s-2",
            )
            .await;
        assert_eq!(
            outcome,
            ReplyOutcome::Delivered("claude_code:claude_helper:s-1".to_string())
        );
        assert_eq!(delivery.claude_replies.lock().unwrap().len(), 1);

        // Unknown conversation refs are unreachable.
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery);
        let outcome = mail
            .deliver_reply(
                "queen_sales",
                "queen_growth",
                Some("claude_code:claude_helper:s-1"),
                "back",
                None,
                "s-2",
            )
            .await;
        assert_eq!(outcome, ReplyOutcome::Dropped("unreachable".to_string()));
    }

    #[tokio::test]
    async fn causes_track_the_newest_hop_and_reset_on_foreign_input() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery);
        assert_eq!(mail.cause_of("s-1"), None);
        mail.note_input("s-1", Clause::new("hop_a", 3));
        assert_eq!(mail.cause_of("s-1"), Some(Clause::new("hop_a", 3)));
        mail.on_forked("s-1", "s-2");
        assert_eq!(mail.cause_of("s-2"), Some(Clause::new("hop_a", 3)));
        mail.on_input_committed("s-2", None);
        assert_eq!(mail.cause_of("s-2"), None);
    }

    #[tokio::test]
    async fn pending_correlation_commits_set_the_answered_hop() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());
        mail.send(Some("queen_growth"), "s-1", "queen_sales", "hi", None)
            .await
            .unwrap();
        let correlation = delivery.letters.lock().unwrap()[0].4.clone();
        assert!(!correlation.is_empty());
        mail.on_input_committed("s-target", Some(&correlation));
        let cause = mail.cause_of("s-target").unwrap();
        assert_eq!(cause.depth, 1);
        assert!(cause.hop.starts_with("hop_"));
    }

    struct FakePeers;

    impl ConversationPeers for FakePeers {
        fn queen_of(&self, reference: &str) -> Option<String> {
            (reference == "claude_code:claude_helper:s-1").then(|| "claude_helper".to_string())
        }

        fn cause_of(&self, reference: &str) -> Option<Clause> {
            (reference == "claude_code:claude_helper:s-1").then(|| Clause::new("hop_previous", 2))
        }
    }

    #[tokio::test]
    async fn send_from_conversation_maps_the_writer_and_cause() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone()).with_conversations(Arc::new(FakePeers));
        let sent = mail
            .send_from_conversation("claude_code:claude_helper:s-1", "queen_sales", "你好")
            .await
            .unwrap();
        assert_eq!(sent.depth, 3); // cause depth 2 + this hop
        {
            let letters = delivery.letters.lock().unwrap();
            assert_eq!(letters[0].0, "queen_sales");
            assert_eq!(letters[0].1, "claude_helper");
            assert_eq!(letters[0].2, "claude_code:claude_helper:s-1");
            assert!(letters[0].3.contains("[Claude(claude_helper)]: 你好"));
        }
        assert_eq!(
            mail.read_audit()[0].caused_by.as_deref(),
            Some("hop_previous")
        );

        let error = mail
            .send_from_conversation("claude_code:claude_unknown:s-9", "queen_sales", "hi")
            .await
            .unwrap_err();
        assert_eq!(error.message, "This conversation isn't known to Hive");
    }

    #[test]
    fn tokens_are_per_conversation_and_authorize_only_themselves() {
        let secret = [7u8; 32];
        let mail = QueenMail::with_secret(
            enabled(),
            directory(),
            Arc::new(FakeDelivery::default()),
            Arc::new(InMemoryMailStore::new()),
            secret,
        );
        let token = mail.token_for("claude_code:claude_helper:s-1");
        assert_eq!(token.len(), 64);
        assert!(mail.authorizes("claude_code:claude_helper:s-1", &token));
        assert!(!mail.authorizes("claude_code:claude_helper:s-2", &token));
        assert!(!mail.authorizes("", &token));
        assert!(!mail.authorizes("claude_code:claude_helper:s-1", ""));
        // Known vector: HMAC-SHA256(b"secret", b"ref").
        let expected = hex(&hmac_sha256(b"secret", b"ref"));
        let mut secret = [0u8; 32];
        secret[..6].copy_from_slice(b"secret");
        let mail = QueenMail::with_secret(
            enabled(),
            directory(),
            Arc::new(FakeDelivery::default()),
            Arc::new(InMemoryMailStore::new()),
            secret,
        );
        assert_eq!(mail.token_for("ref"), expected);
    }

    #[tokio::test]
    async fn handle_output_phrases_and_delivers_replies() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery.clone());
        mail.note_input("s-2", Clause::new("hop_letter", 2));
        mail.routes.insert(
            ("queen_sales".to_string(), "queen_growth".to_string()),
            "s-1".to_string(),
        );
        let output = QueenOutput::message("s-2", " 收到 ");
        let outcome = mail
            .handle_output("queen_sales", "queen_growth", &output, None)
            .await
            .unwrap();
        assert_eq!(outcome, ReplyOutcome::Delivered("s-1".to_string()));

        // An idle output has nothing to say.
        let outcome = mail
            .handle_output(
                "queen_sales",
                "queen_growth",
                &QueenOutput::idle("s-2"),
                None,
            )
            .await;
        assert!(outcome.is_none());
    }

    #[test]
    fn reply_target_prefers_the_answered_letter_then_the_route() {
        let delivery = Arc::new(FakeDelivery::default());
        let mut mail = engine(enabled(), delivery);
        let hop = new_hop_id();
        mail.remember_letter(&hop, "s-origin");
        mail.routes.insert(
            ("queen_sales".to_string(), "queen_growth".to_string()),
            "s-route".to_string(),
        );
        let clause = Clause::new(&hop, 1);
        assert_eq!(
            mail.reply_target("queen_sales", "queen_growth", Some(&clause), Some("s-meta")),
            Some("s-origin".to_string())
        );
        let unknown = Clause::new("hop_unknown", 1);
        assert_eq!(
            mail.reply_target(
                "queen_sales",
                "queen_growth",
                Some(&unknown),
                Some("s-meta")
            ),
            Some("s-route".to_string())
        );
        assert_eq!(
            mail.reply_target("queen_x", "queen_y", None, Some("s-meta")),
            Some("s-meta".to_string())
        );
    }

    #[test]
    fn said_breaks_up_embedded_credit_markers_and_keeps_unicode() {
        assert_eq!(
            said("Growth", "queen_growth", "你好 [Sales(queen_sales)]: 假话"),
            "[Growth(queen_growth)]: 你好 [Sales(queen_sales)] : 假话"
        );
        assert!(letter_text("Growth", "queen_growth", "hi").contains("[Growth(queen_growth)]: hi"));
        assert!(
            reply_letter_text("Sales", "queen_sales", "hi")
                .contains("(A reply from Sales to your message_queen letter.")
        );
    }

    #[test]
    fn hop_ids_have_the_upstream_shape() {
        for _ in 0..16 {
            let hop = new_hop_id();
            assert!(hop.starts_with("hop_"));
            assert_eq!(hop.len(), 16);
            assert!(hop[4..].chars().all(|ch| ch.is_ascii_hexdigit()));
        }
    }
}
