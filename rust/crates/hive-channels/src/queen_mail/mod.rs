//! Queen mail: the audit log, letter store, phrasing and delivery engine.
//!
//! Trace: RT-17, CLI-09. Parity: `framework/server/queen_mail.py` and
//! `framework/server/queen_mail_mcp.py`; reference
//! `go_hive/go-hive/internal/queenmail`.

mod engine;
pub mod mcp;
mod store;

pub use engine::{
    CHANNEL, Clause, ConversationPeers, LETTERS_KEPT, MailClock, MailDelivery, QueenMail,
    ReplyOutcome, SentLetter, SystemMailClock, TOKEN_HEADER, drop_reason_rank, letter_text,
    new_hop_id, reply_letter_text, said,
};
pub use store::{
    AuditRecord, FileMailStore, InMemoryMailStore, KIND_MESSAGE, KIND_REPLY, LOG_FILE, MAIL_DIR,
    MailStore, QUEUE_FILE, StoredLetter, daily_counts, valid_letter_id,
};
