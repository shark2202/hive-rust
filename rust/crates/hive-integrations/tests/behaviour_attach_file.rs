//! Behaviour parity for `attach_file` (TOOL-06): path resolution, content
//! classification, inline previews, size/path limits and the upstream result
//! shape. No test touches the public network (R-020); files live in a
//! temporary directory under `~/.hive`.

use std::sync::Arc;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::MockHttpClient;
use hive_integrations::security::home_dir;
use hive_integrations::tools::attach_file;

fn workspace() -> tempfile::TempDir {
    let hive = home_dir().join(".hive");
    std::fs::create_dir_all(&hive).expect("create ~/.hive");
    tempfile::tempdir_in(&hive).expect("temp dir under ~/.hive")
}

fn tool() -> RegisteredTool {
    attach_file::tools()
        .into_iter()
        .find(|registered| registered.definition.name == "attach_file")
        .expect("attach_file registered")
}

fn context() -> ToolContext {
    ToolContext::new(Arc::new(MockHttpClient::new()), Arc::new(NoCredentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn text_blocks(value: &Value) -> Vec<&Value> {
    value
        .as_array()
        .expect("result is a content list")
        .iter()
        .filter(|block| block["type"] == "text")
        .collect()
}

fn summary(value: &Value) -> Value {
    let blocks = text_blocks(value);
    serde_json::from_str(blocks[0]["text"].as_str().expect("summary text"))
        .expect("summary is JSON")
}

#[tokio::test]
async fn text_file_relative_to_session_cwd_is_inlined() {
    let dir = workspace();
    let file = dir.path().join("notes.md");
    std::fs::write(&file, "# hello\n").expect("write notes");
    let resolved = file.canonicalize().expect("canonical notes");

    let result = tool()
        .call(
            args(&[
                ("paths", json!("notes.md")),
                ("session_cwd", json!(dir.path().to_string_lossy())),
            ]),
            &context(),
        )
        .await;

    assert_eq!(
        result,
        json!([
            {
                "type": "text",
                "text": format!(
                    "{{\"attached\": [{{\"path\": \"notes.md\", \"resolved\": \"{}\", \"kind\": \"text\", \"mime\": \"text/markdown\", \"bytes\": 8, \"filename\": \"notes.md\"}}], \"errors\": []}}",
                    resolved.to_string_lossy()
                ),
            },
            {"type": "text", "text": "[attached notes.md (text/markdown)]\n\n# hello\n"},
        ])
    );
}

#[tokio::test]
async fn images_blobs_and_unknown_text_are_classified() {
    let dir = workspace();
    let image = dir.path().join("pixel.png");
    let png = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    std::fs::write(&image, png).expect("write png");
    let archive = dir.path().join("bundle.zip");
    std::fs::write(&archive, [0x50, 0x4b, 0x00, 0x01]).expect("write zip");
    let makefile = dir.path().join("Makefile");
    std::fs::write(&makefile, "all:\n\techo hi\n").expect("write makefile");

    let result = tool()
        .call(
            args(&[(
                "paths",
                json!([
                    image.to_string_lossy(),
                    archive.to_string_lossy(),
                    makefile.to_string_lossy()
                ]),
            )]),
            &context(),
        )
        .await;

    let blocks = result.as_array().expect("content list");
    assert_eq!(blocks.len(), 3, "summary + image preview + text preview");

    let summary = summary(&result);
    let attached = summary["attached"].as_array().expect("attached");
    assert_eq!(attached.len(), 3);
    assert_eq!(attached[0]["kind"], "image");
    assert_eq!(attached[0]["mime"], "image/png");
    assert_eq!(attached[0]["filename"], "pixel.png");
    assert_eq!(attached[1]["kind"], "blob");
    assert_eq!(attached[1]["mime"], "application/octet-stream");
    assert_eq!(attached[2]["kind"], "text");
    assert_eq!(attached[2]["mime"], "text/plain");
    assert_eq!(summary["errors"], json!([]));

    assert_eq!(
        blocks[1],
        json!({
            "type": "image",
            "data": base64::engine::general_purpose::STANDARD.encode(png),
            "mimeType": "image/png",
        })
    );
    assert_eq!(
        blocks[2],
        json!({"type": "text", "text": "[attached Makefile (text/plain)]\n\nall:\n\techo hi\n"})
    );
}

#[tokio::test]
async fn oversized_files_are_reported_per_path() {
    let dir = workspace();
    let big = dir.path().join("big.txt");
    std::fs::write(&big, vec![b'a'; 64]).expect("write big");

    let result = tool()
        .call(
            args(&[
                ("paths", json!(big.to_string_lossy())),
                ("max_bytes_mb", json!(0.000001)),
            ]),
            &context(),
        )
        .await;

    assert_eq!(
        result,
        json!([{
            "type": "text",
            "text": format!(
                "{{\"attached\": [], \"errors\": [{{\"path\": \"{}\", \"error\": \"file exceeds max_bytes (64 > 1); raise max_bytes_mb or shrink the file.\"}}]}}",
                big.to_string_lossy()
            ),
        }])
    );
}

#[tokio::test]
async fn text_preview_is_capped_at_eight_kib() {
    let dir = workspace();
    let file = dir.path().join("big.log");
    std::fs::write(&file, vec![b'a'; 9000]).expect("write log");

    let result = tool()
        .call(
            args(&[("paths", json!(file.to_string_lossy()))]),
            &context(),
        )
        .await;
    let summary = summary(&result);
    assert_eq!(summary["attached"][0]["bytes"], 9000);
    assert_eq!(summary["attached"][0]["kind"], "text");

    let blocks = text_blocks(&result);
    let preview = blocks[1]["text"].as_str().expect("preview");
    let prefix = "[attached big.log (text/plain)]\n\n";
    let expected = format!(
        "{prefix}{}{}",
        "a".repeat(8192),
        "\n\n…[preview truncated at 8192 bytes — download the full file via the chip, or read it with a terminal tool]"
    );
    assert_eq!(preview, expected);
}

#[tokio::test]
async fn validation_errors_match_upstream_shapes() {
    let ctx = context();
    let not_found = tool()
        .call(
            args(&[("paths", json!("definitely-missing-file.txt"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        not_found,
        json!([{
            "type": "text",
            "text": "{\"attached\": [], \"errors\": [{\"path\": \"definitely-missing-file.txt\", \"error\": \"file not found\"}]}",
        }])
    );

    let too_many = tool()
        .call(
            args(&[(
                "paths",
                json!((0..11).map(|index| format!("f{index}")).collect::<Vec<_>>()),
            )]),
            &ctx,
        )
        .await;
    assert_eq!(
        too_many,
        json!([{
            "type": "text",
            "text": "{\"attached\": [], \"errors\": [{\"error\": \"Too many paths: 11 provided, max 10 per call.\"}]}",
        }])
    );

    let wrong_type = tool().call(args(&[("paths", json!(5))]), &ctx).await;
    assert_eq!(
        wrong_type,
        json!([{
            "type": "text",
            "text": "{\"attached\": [], \"errors\": [{\"error\": \"paths must be a string or list, got int\"}]}",
        }])
    );
}

#[tokio::test]
async fn relative_paths_cannot_escape_their_base_directory() {
    let dir = workspace();
    let secret = dir.path().join("secret-unique-817.txt");
    std::fs::write(&secret, "private").expect("write secret");
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).expect("create sub");

    // `..` would reach the parent file, but the canonical target is outside
    // the session CWD, so the candidate is rejected (R-016).
    let escaped = tool()
        .call(
            args(&[
                ("paths", json!("../secret-unique-817.txt")),
                ("session_cwd", json!(sub.to_string_lossy())),
            ]),
            &context(),
        )
        .await;
    let escaped_summary = summary(&escaped);
    assert_eq!(escaped_summary["attached"], json!([]));
    assert_eq!(escaped_summary["errors"][0]["error"], "file not found");

    // A path staying inside the base resolves normally.
    std::fs::write(sub.join("ok.txt"), "ok").expect("write ok");
    let inside = tool()
        .call(
            args(&[
                ("paths", json!("ok.txt")),
                ("session_cwd", json!(sub.to_string_lossy())),
            ]),
            &context(),
        )
        .await;
    let inside_summary = summary(&inside);
    assert_eq!(inside_summary["attached"][0]["filename"], "ok.txt");
}
