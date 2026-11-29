//! Channel plugins, queen mail and Claude Code queens.
//!
//! Trace: RT-17 (channels / QueenMail / senders), CLI-09 (`queen_mail_mcp`
//! entry point), SRV-09 (channels / queen-mail routes).
//!
//! Upstream semantic source (Python):
//! `reference/framework/server/channels.py`,
//! `reference/framework/server/queen_mail.py`,
//! `reference/framework/server/queen_mail_mcp.py`,
//! `reference/framework/server/claude_code_queens.py`, and the
//! `queen_mail` / `channels` readers in `reference/framework/config.py`.
//!
//! Reference implementation (structure and parity oracle, ADR-008):
//! `go_hive/go-hive/internal/channels`, `internal/queenmail`,
//! `internal/claudecode`.
//!
//! Contracts:
//! * `contracts/asyncapi.json` — the `hive-channel/1` JSON-lines protocol,
//!   `ChannelOutput`, methods and error kinds.
//! * `go_hive/contracts/channel-plugin-protocol.json` — the frozen wire
//!   contract (framing, limits, ordering, backpressure).
//! * `contracts/openapi.json` — `/api/channels`, `/api/queen-mail/queens`,
//!   `/api/queen-mail/letters` response shapes.
//!
//! # Scope
//!
//! Ported here:
//!
//! * [`protocol`] — the `hive-channel/1` JSON-lines frames, parameter shapes,
//!   base64 image decoding, limits and error envelopes.
//! * [`host`] — the plugin-facing [`ChannelHost`]: state machine, method
//!   dispatch to a [`SessionBackend`], subscriptions with the bounded
//!   drop-oldest queue and per-subscription `seq`, and `GET /api/channels`
//!   state rows.
//! * [`events`] — [`QueenOutput`] derivation from `hive-eventbus` events,
//!   including the `attach_file` result parser and visible-error detection.
//! * [`queen_mail`] — recipients, chain depth, the daily limit, letter/reply
//!   phrasing, the `queens/mail.jsonl` audit log, the durable letter store and
//!   the delivery seam.
//! * [`claude_code`] — conversation refs, `conversations.json` session
//!   mapping, command-line construction, environment allowlist, result and
//!   transcript parsing, and the turn-runner seam (no process is spawned).
//!
//! Deliberately delegated to callers (traits/callbacks, never network):
//! * starting plugin processes — [`host::PluginTransport`] (tests use a fake);
//! * queen sessions — [`host::SessionBackend`] over the server's session
//!   manager;
//! * queen lookup — [`directory::QueenDirectory`] over `hive-queen`;
//! * mail delivery — [`queen_mail::MailDelivery`];
//! * Claude Code turns — [`claude_code::TurnRunner`].
//!
//! ADR-020/R-020: tests never open a socket or spawn `claude`.

#![forbid(unsafe_code)]

pub mod claude_code;
pub mod config;
pub mod crypto;
pub mod directory;
pub mod error;
pub mod events;
pub mod host;
pub mod output;
pub mod protocol;
pub mod queen_mail;

pub use claude_code::{
    ClaudeConversations, ClaudeTurn, Conversation, Input, MCP_TOOLS, PathProgramResolver,
    ProgramResolver, REF_PREFIX, StoredConversation, TranscriptEntry, TurnBatch, TurnResult,
    TurnRunner, batch_prompt, claude_args, claude_env, conversation_ref, is_conversation_ref,
    parse_claude_result, queen_id_of_ref, read_transcript, system_note,
};
pub use config::{
    ClaudeCodeQueenConfig, Contact, QueenMailConfig, load_queen_mail_config, queen_mail_config,
};
pub use directory::{HiveQueenDirectory, QueenDirectory};
pub use error::{
    CODE_CHANNEL_ERROR, CODE_INTERNAL, CODE_INVALID_PARAMS, CODE_INVALID_REQUEST,
    CODE_METHOD_NOT_FOUND, ChannelError, ErrorKind, QueenMailError, py_repr_string,
};
pub use events::{OutputTranslator, attached_files, is_visible_error};
pub use host::{
    BackendFactory, ChannelHost, ChannelPluginConfig, ChannelState, ChannelStatus, HostOptions,
    OutputSink, OutputSubscription, PluginTransport, SessionBackend, SubscriptionGuard,
    parse_channel_plugins,
};
pub use output::{OUTPUT_KIND_ORDER, OutputKind, QueenOutput, Question, python_str, reply_text};
pub use protocol::{
    DEFAULT_MAX_FRAME_BYTES, DEFAULT_QUEUE_SIZE, Frame, FrameError, HelloParams, JudgeParams,
    JudgeResult, MAX_IMAGE_BYTES, MAX_IMAGES_PER_SEND, MAX_IMAGES_TOTAL_BYTES, OpenSessionParams,
    OutputParams, PROTOCOL_VERSION, RpcError, RpcId, SendParams, SessionResult, SetTitleParams,
    SubscribeParams, SubscriptionResult, UnsubscribeParams, WelcomeResult, decode_frame_line,
    decode_send_images, encode_frame_line,
};
pub use queen_mail::mcp::{
    LETTERS_PATH, MCP_SERVER_NAME, MCP_TIMEOUT_SECS, MailRouteResponse, QUEENS_PATH,
    TOOL_DEFINITIONS, TOOL_LIST_QUEENS, TOOL_MESSAGE_QUEEN, ToolDefinition, http_error_body,
    letter_body, letter_route_response, parse_letter_request, percent_encode, queens_path,
    queens_route, unreachable_error,
};
pub use queen_mail::{
    AuditRecord, Clause, ConversationPeers, FileMailStore, InMemoryMailStore, MailClock,
    MailDelivery, MailStore, QueenMail, ReplyOutcome, SentLetter, StoredLetter, SystemMailClock,
    daily_counts,
};
