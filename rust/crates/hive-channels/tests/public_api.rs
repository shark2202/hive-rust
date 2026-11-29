//! Public-surface smoke tests: the library's re-exports resolve and the
//! boundary shapes round-trip without touching module internals.
//!
//! Trace: RT-17. These complement the unit tests (which may use private
//! helpers) by exercising the crate exactly as a server adapter would.

use hive_channels::{
    ClaudeCodeQueenConfig, Frame, ProgramResolver, RpcId, decode_frame_line, encode_frame_line,
    letter_body, parse_letter_request, queen_mail_config, queens_path, reply_text,
};
use serde_json::json;

struct NoProgram;

impl ProgramResolver for NoProgram {
    fn resolve(&self, _program: &str) -> Option<String> {
        None
    }
}

#[test]
fn protocol_frames_round_trip_through_the_public_api() {
    let frame = Frame::request(
        RpcId::String("p-1".into()),
        "open_session",
        json!({"queen_id": "queen_growth", "title": "群聊"}),
    );
    let line = encode_frame_line(&frame).unwrap();
    let decoded = decode_frame_line(&line, 1024).unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(frame.method(), Some("open_session"));
}

#[test]
fn queen_mail_config_and_claude_arguments_are_public() {
    let config = queen_mail_config(&json!({
        "queen_mail": {
            "enabled": true,
            "claude_code": {
                "claude_helper": {
                    "name": "Claude",
                    "permission_mode": "acceptEdits",
                    "allowed_tools": ["Read"],
                    "system_prompt": "用中文回答"
                }
            }
        }
    }));
    assert!(config.enabled);
    let queen: &ClaudeCodeQueenConfig = config.claude("claude_helper").unwrap();
    assert_eq!(queen.name, "Claude");
    let args = hive_channels::claude_args(queen, "s-1", false, None, &NoProgram);
    assert_eq!(args[0], "claude");
    assert!(args.windows(2).any(|pair| pair == ["--session-id", "s-1"]));
    assert!(args.last().unwrap().ends_with("\n\n用中文回答"));
}

#[test]
fn phrasing_mcp_paths_and_letter_parsing_are_public() {
    assert_eq!(
        hive_channels::queen_mail::said("Growth", "queen_growth", "你好"),
        "[Growth(queen_growth)]: 你好"
    );
    assert_eq!(
        queens_path("claude_code:claude_helper:s-1"),
        "/api/queen-mail/queens?from=claude_code%3Aclaude_helper%3As-1"
    );
    assert_eq!(
        letter_body("ref", "queen_sales", "hi"),
        json!({"from": "ref", "to": "queen_sales", "message": "hi"})
    );
    let (from, to, message) =
        parse_letter_request(r#"{"from":"ref","to":"queen_sales","message":"你好"}"#).unwrap();
    assert_eq!(
        (from.as_str(), to.as_str(), message.as_str()),
        ("ref", "queen_sales", "你好")
    );

    let output = hive_channels::QueenOutput::message("s-1", " 回答 ");
    assert_eq!(reply_text(&output), "回答");
    assert!(hive_channels::is_visible_error(
        " [Error: LLM call failed: boom. Please try again.]"
    ));
}
