//! `hive chat`: POST a message to a live session through the HTTP API.
//!
//! Parity: `framework/loader/cli.py::cmd_chat`.

use clap::ArgMatches;

use crate::{CliError, flag};

/// Send one chat message; prints the upstream outcome text.
pub fn run(matches: &ArgMatches) -> Result<i32, CliError> {
    let server = flag(matches, "server").unwrap_or("http://127.0.0.1:8787");
    let session_id = flag(matches, "session_id").unwrap_or_default();
    let message = flag(matches, "message").unwrap_or_default();
    let url = format!("{server}/api/sessions/{session_id}/chat");

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| CliError::Message(format!("tokio: {error}")))?;
    let value = runtime.block_on(async {
        let client = reqwest::Client::new();
        let response = client
            .post(&url)
            .json(&serde_json::json!({ "message": message }))
            .send()
            .await?;
        response.json::<serde_json::Value>().await
    });
    let value = match value {
        Ok(value) => value,
        Err(error) => {
            println!("Could not reach server at {server}: {error}");
            return Ok(1);
        }
    };
    if let Some(error) = value.get("error").and_then(|value| value.as_str()) {
        println!("Error: {error}");
        return Ok(1);
    }
    println!("Sent. Tail the SSE stream at {server}/api/sessions/{session_id}/events");
    Ok(0)
}
