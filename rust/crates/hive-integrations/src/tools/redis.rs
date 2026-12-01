//! Redis key/value, hash, list, pub/sub and TTL operations (11 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/redis_tool/redis_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/redis.py` (`redis` -> `REDIS_URL`).
//! Contract: `contracts/integration-tools.json` module `redis_tool`. Go
//! reference: none (`go_hive` has no Redis integration); Python is the parity
//! source.
//!
//! Parity: upstream uses `redis.from_url(url, decode_responses=True,
//! socket_timeout=10)`. This port implements the RESP2 wire protocol directly
//! over `tokio::net::TcpStream` (no new dependency): URL parsing
//! (`redis://[user[:password]@]host[:port][/db]`), `AUTH`/`SELECT` on
//! connect, the exact commands (`GET`/`SET`/`SETEX`/`DEL`/`SCAN`/`HSET`/
//! `HGETALL`/`LPUSH`/`LRANGE`/`PUBLISH`/`INFO`/`TTL`), the 10 s socket
//! timeout, `decode_responses=True` UTF-8 decoding, redis-py's `INFO` value
//! parsing, and the upstream `{"error": "Redis <CMD> failed: ..."}` wrappers
//! with the upstream argument guards.
//!
//! Known differences: `rediss://` (TLS) and `unix://` URLs are rejected with
//! an error because the port has no async TLS/Unix transport; upstream
//! supports them. Transport error texts are the Rust I/O messages rather than
//! redis-py's `Error <n> connecting to ...` texts (R-036). The URL query
//! string is ignored (upstream forwards it as client kwargs).

use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "redis_tool";
/// Upstream `socket_timeout=10`.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// Credential-store key registered by `credentials/redis.py`.
pub const CREDENTIAL_NAME: &str = "redis";
/// Environment variable backing the connection URL.
pub const ENV_VAR: &str = "REDIS_URL";

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn url(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "REDIS_URL not set",
        "help": "Set REDIS_URL (e.g. redis://localhost:6379 or redis://:password@host:6379/0)",
    })
}

fn redis_error(command: &str, message: impl std::fmt::Display) -> Value {
    error_object(format!("Redis {command} failed: {message}"))
}

// ---------------------------------------------------------------------------
// URL parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct RedisConfig {
    host: String,
    port: u16,
    username: Option<String>,
    password: Option<String>,
    db: i64,
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) =
                (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
        {
            decoded.push(high * 16 + low);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn parse_host_port(input: &str) -> Result<(String, u16), String> {
    if input.is_empty() {
        return Ok(("localhost".to_string(), 6379));
    }
    if let Some(rest) = input.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("Invalid Redis URL host: {input}"))?;
        let port = match tail.strip_prefix(':') {
            Some(port) => port
                .parse()
                .map_err(|_| format!("Invalid Redis URL port: {port}"))?,
            None => 6379,
        };
        return Ok((host.to_string(), port));
    }
    match input.rsplit_once(':') {
        Some((host, "")) => {
            let host = if host.is_empty() { "localhost" } else { host };
            Ok((host.to_string(), 6379))
        }
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
            let port = port
                .parse()
                .map_err(|_| format!("Invalid Redis URL port: {port}"))?;
            let host = if host.is_empty() { "localhost" } else { host };
            Ok((host.to_string(), port))
        }
        _ => Ok((input.to_string(), 6379)),
    }
}

/// Upstream `redis.from_url` for the URL forms the tool documents.
fn parse_url(url: &str) -> Result<RedisConfig, String> {
    let Some(scheme_end) = url.find("://") else {
        return Err(
            "Redis URL must specify one of the following schemes (redis://, rediss://, unix://)"
                .to_string(),
        );
    };
    let scheme = &url[..scheme_end];
    match scheme {
        "redis" => {}
        "rediss" => return Err("rediss:// (TLS) is not supported".to_string()),
        "unix" => return Err("unix:// sockets are not supported".to_string()),
        _ => {
            return Err(
                "Redis URL must specify one of the following schemes (redis://, rediss://, unix://)"
                    .to_string(),
            );
        }
    }
    let rest = &url[scheme_end + 3..];
    let (authority, path) = match rest.find(['/', '?']) {
        Some(index) => (&rest[..index], &rest[index + 1..]),
        None => (rest, ""),
    };
    let (userinfo, host_port) = match authority.rsplit_once('@') {
        Some((userinfo, host_port)) => (Some(userinfo), host_port),
        None => (None, authority),
    };
    let (username, password) = match userinfo {
        Some(userinfo) => {
            let (user, secret) = userinfo.split_once(':').unwrap_or((userinfo, ""));
            let user = percent_decode(user);
            let secret = percent_decode(secret);
            (
                (!user.is_empty()).then_some(user),
                (!secret.is_empty()).then_some(secret),
            )
        }
        None => (None, None),
    };
    let (host, port) = parse_host_port(host_port)?;
    let db_part = path.split('?').next().unwrap_or("");
    let db = if db_part.is_empty() {
        0
    } else {
        db_part
            .parse::<i64>()
            .map_err(|_| format!("Invalid database in Redis URL: {db_part}"))?
    };
    Ok(RedisConfig {
        host,
        port,
        username,
        password,
        db,
    })
}

// ---------------------------------------------------------------------------
// Minimal RESP2 client
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Reply {
    Simple(String),
    Integer(i64),
    Bulk(String),
    Nil,
    Array(Vec<Reply>),
}

struct Client {
    stream: TcpStream,
}

impl Client {
    async fn connect(config: &RedisConfig) -> Result<Self, String> {
        let stream = tokio::time::timeout(
            TIMEOUT,
            TcpStream::connect((config.host.as_str(), config.port)),
        )
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|error| error.to_string())?;
        let mut client = Self { stream };
        if let Some(password) = config.password.as_deref().filter(|value| !value.is_empty()) {
            match config.username.as_deref().filter(|value| !value.is_empty()) {
                Some(username) => {
                    client.command(&["AUTH", username, password]).await?;
                }
                None => {
                    client.command(&["AUTH", password]).await?;
                }
            }
        }
        if config.db != 0 {
            let db = config.db.to_string();
            client.command(&["SELECT", &db]).await?;
        }
        Ok(client)
    }

    async fn command(&mut self, args: &[&str]) -> Result<Reply, String> {
        match tokio::time::timeout(TIMEOUT, self.exchange(args)).await {
            Ok(result) => result,
            Err(_) => Err("timed out".to_string()),
        }
    }

    async fn exchange(&mut self, args: &[&str]) -> Result<Reply, String> {
        let mut payload = format!("*{}\r\n", args.len());
        for argument in args {
            payload.push_str(&format!("${}\r\n{argument}\r\n", argument.len()));
        }
        self.stream
            .write_all(payload.as_bytes())
            .await
            .map_err(|error| error.to_string())?;
        self.stream
            .flush()
            .await
            .map_err(|error| error.to_string())?;
        self.read_reply().await
    }

    async fn read_line(&mut self) -> Result<String, String> {
        let mut line = Vec::new();
        loop {
            let mut byte = [0u8; 1];
            self.stream
                .read_exact(&mut byte)
                .await
                .map_err(|error| error.to_string())?;
            match byte[0] {
                b'\n' => break,
                b'\r' => {}
                value => line.push(value),
            }
        }
        String::from_utf8(line).map_err(|_| "invalid UTF-8 in Redis response".to_string())
    }

    async fn read_exact(&mut self, length: usize) -> Result<Vec<u8>, String> {
        let mut buffer = vec![0u8; length];
        self.stream
            .read_exact(&mut buffer)
            .await
            .map_err(|error| error.to_string())?;
        Ok(buffer)
    }

    async fn read_reply(&mut self) -> Result<Reply, String> {
        let line = self.read_line().await?;
        let Some((kind, rest)) = line.split_at_checked(1) else {
            return Err(format!("unexpected Redis reply: {line}"));
        };
        match kind {
            "+" => Ok(Reply::Simple(rest.to_string())),
            "-" => Err(rest.to_string()),
            ":" => rest
                .parse()
                .map(Reply::Integer)
                .map_err(|_| format!("invalid Redis integer reply: {line}")),
            "$" => {
                let length: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid Redis bulk length: {line}"))?;
                if length < 0 {
                    return Ok(Reply::Nil);
                }
                let data = self.read_exact(length as usize).await?;
                let terminator = self.read_exact(2).await?;
                if terminator != b"\r\n" {
                    return Err("malformed Redis bulk reply".to_string());
                }
                String::from_utf8(data)
                    .map(Reply::Bulk)
                    .map_err(|_| "invalid UTF-8 in Redis response".to_string())
            }
            "*" => {
                let count: i64 = rest
                    .parse()
                    .map_err(|_| format!("invalid Redis array length: {line}"))?;
                if count < 0 {
                    return Ok(Reply::Nil);
                }
                let mut items = Vec::new();
                for _ in 0..count {
                    items.push(Box::pin(self.read_reply()).await?);
                }
                Ok(Reply::Array(items))
            }
            _ => Err(format!("unexpected Redis reply: {line}")),
        }
    }
}

fn bulk(reply: Reply) -> Result<Option<String>, String> {
    match reply {
        Reply::Bulk(text) | Reply::Simple(text) => Ok(Some(text)),
        Reply::Nil => Ok(None),
        other => Err(format!("unexpected Redis reply: {other:?}")),
    }
}

fn integer(reply: Reply) -> Result<i64, String> {
    match reply {
        Reply::Integer(value) => Ok(value),
        Reply::Bulk(text) | Reply::Simple(text) => text
            .parse()
            .map_err(|_| format!("invalid Redis integer reply: {text}")),
        other => Err(format!("unexpected Redis reply: {other:?}")),
    }
}

fn array(reply: Reply) -> Result<Vec<Reply>, String> {
    match reply {
        Reply::Array(items) => Ok(items),
        other => Err(format!("unexpected Redis reply: {other:?}")),
    }
}

async fn client(url: &str, command: &str) -> Result<Client, Value> {
    let config = parse_url(url).map_err(|error| redis_error(command, error))?;
    Client::connect(&config)
        .await
        .map_err(|error| redis_error(command, error))
}

async fn run(client: &mut Client, command: &str, args: &[&str]) -> Result<Reply, Value> {
    client
        .command(args)
        .await
        .map_err(|error| redis_error(command, error))
}

fn parse_bulk_list(items: Vec<Reply>) -> Result<Vec<String>, String> {
    items
        .into_iter()
        .map(bulk)
        .collect::<Result<Vec<_>, _>>()
        .map(|items| {
            items
                .into_iter()
                .map(|item| item.unwrap_or_default())
                .collect()
        })
}

// ---------------------------------------------------------------------------
// INFO parsing (redis-py `parse_info` / `get_value`)
// ---------------------------------------------------------------------------

fn info_scalar(raw: &str) -> Value {
    if raw.contains('.') {
        raw.parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| json!(raw), Value::Number)
    } else {
        raw.parse::<i64>()
            .map_or_else(|_| json!(raw), |value| json!(value))
    }
}

fn info_value(raw: &str) -> Value {
    if raw.contains(',') && raw.contains('=') {
        let mut map = Map::new();
        for item in raw.split(',') {
            if let Some((key, value)) = item.split_once('=') {
                map.insert(key.to_string(), info_scalar(value));
            }
        }
        Value::Object(map)
    } else {
        info_scalar(raw)
    }
}

fn parse_info(text: &str) -> Map<String, Value> {
    let mut info = Map::new();
    for line in text.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            info.insert(key.to_string(), info_value(value));
        }
    }
    info
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

async fn get_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    if key.is_empty() {
        return Err(error_object("key is required"));
    }
    let mut client = client(&url, "GET").await?;
    let reply = run(&mut client, "GET", &["GET", &key]).await?;
    let value = bulk(reply).map_err(|error| redis_error("GET", error))?;
    Ok(json!({
        "key": key,
        "value": value.map_or(Value::Null, Value::String),
    }))
}

async fn set_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    if key.is_empty() {
        return Err(error_object("key is required"));
    }
    let value = optional_str(args, "value", "");
    let ttl = optional_i64(args, "ttl", 0);
    let mut client = client(&url, "SET").await?;
    if ttl > 0 {
        let ttl = ttl.to_string();
        run(&mut client, "SET", &["SETEX", &key, &ttl, &value]).await?;
    } else {
        run(&mut client, "SET", &["SET", &key, &value]).await?;
    }
    Ok(json!({"status": "ok", "key": key}))
}

async fn delete_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let keys = optional_str(args, "keys", "");
    if keys.is_empty() {
        return Err(error_object("keys is required"));
    }
    let key_list: Vec<String> = keys
        .split(',')
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .collect();
    let mut command_argv: Vec<&str> = vec!["DEL"];
    command_argv.extend(key_list.iter().map(String::as_str));
    let mut client = client(&url, "DELETE").await?;
    let reply = run(&mut client, "DELETE", &command_argv).await?;
    let deleted = integer(reply).map_err(|error| redis_error("DELETE", error))?;
    Ok(json!({"deleted": deleted}))
}

async fn keys_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let pattern = optional_str(args, "pattern", "*");
    let count = optional_i64(args, "count", 100).clamp(1, 1000);
    let scan_count = count.min(100);
    let mut client = client(&url, "KEYS").await?;
    let mut keys: Vec<String> = Vec::new();
    let mut cursor: u64 = 0;
    loop {
        if keys.len() >= count as usize {
            break;
        }
        let cursor_arg = cursor.to_string();
        let count_arg = scan_count.to_string();
        let reply = run(
            &mut client,
            "KEYS",
            &["SCAN", &cursor_arg, "MATCH", &pattern, "COUNT", &count_arg],
        )
        .await?;
        let parts = array(reply).map_err(|error| redis_error("KEYS", error))?;
        if parts.len() != 2 {
            return Err(redis_error("KEYS", "unexpected SCAN reply"));
        }
        let mut parts = parts.into_iter();
        let cursor_reply = parts
            .next()
            .ok_or_else(|| redis_error("KEYS", "unexpected SCAN reply"))?;
        let batch_reply = parts
            .next()
            .ok_or_else(|| redis_error("KEYS", "unexpected SCAN reply"))?;
        let next_cursor = bulk(cursor_reply)
            .map_err(|error| redis_error("KEYS", error))?
            .unwrap_or_default();
        cursor = next_cursor
            .parse()
            .map_err(|_| redis_error("KEYS", format!("invalid SCAN cursor: {next_cursor}")))?;
        let batch = array(batch_reply).map_err(|error| redis_error("KEYS", error))?;
        keys.extend(parse_bulk_list(batch).map_err(|error| redis_error("KEYS", error))?);
        if cursor == 0 {
            break;
        }
    }
    keys.truncate(count as usize);
    Ok(json!({"pattern": pattern, "keys": keys}))
}

async fn hset_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    let field = optional_str(args, "field", "");
    if key.is_empty() || field.is_empty() {
        return Err(error_object("key and field are required"));
    }
    let value = optional_str(args, "value", "");
    let mut client = client(&url, "HSET").await?;
    let reply = run(&mut client, "HSET", &["HSET", &key, &field, &value]).await?;
    let created = integer(reply).map_err(|error| redis_error("HSET", error))?;
    Ok(json!({
        "status": "ok",
        "key": key,
        "field": field,
        "created": created != 0,
    }))
}

async fn hgetall_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    if key.is_empty() {
        return Err(error_object("key is required"));
    }
    let mut client = client(&url, "HGETALL").await?;
    let reply = run(&mut client, "HGETALL", &["HGETALL", &key]).await?;
    let items = array(reply).map_err(|error| redis_error("HGETALL", error))?;
    if items.len() % 2 != 0 {
        return Err(redis_error("HGETALL", "unexpected HGETALL reply"));
    }
    let mut data = Map::new();
    let mut items = items.into_iter();
    while let (Some(field), Some(value)) = (items.next(), items.next()) {
        let field = bulk(field)
            .map_err(|error| redis_error("HGETALL", error))?
            .unwrap_or_default();
        let value = bulk(value)
            .map_err(|error| redis_error("HGETALL", error))?
            .unwrap_or_default();
        data.insert(field, json!(value));
    }
    Ok(json!({"key": key, "data": data}))
}

async fn lpush_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    let values = optional_str(args, "values", "");
    if key.is_empty() || values.is_empty() {
        return Err(error_object("key and values are required"));
    }
    let value_list: Vec<String> = values
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    let mut command_argv: Vec<&str> = vec!["LPUSH", &key];
    command_argv.extend(value_list.iter().map(String::as_str));
    let mut client = client(&url, "LPUSH").await?;
    let reply = run(&mut client, "LPUSH", &command_argv).await?;
    let length = integer(reply).map_err(|error| redis_error("LPUSH", error))?;
    Ok(json!({"key": key, "length": length}))
}

async fn lrange_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    if key.is_empty() {
        return Err(error_object("key is required"));
    }
    let start = optional_i64(args, "start", 0).to_string();
    let stop = optional_i64(args, "stop", -1).to_string();
    let mut client = client(&url, "LRANGE").await?;
    let reply = run(&mut client, "LRANGE", &["LRANGE", &key, &start, &stop]).await?;
    let items = array(reply).map_err(|error| redis_error("LRANGE", error))?;
    let items = parse_bulk_list(items).map_err(|error| redis_error("LRANGE", error))?;
    Ok(json!({"key": key, "items": items}))
}

async fn publish_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let channel = optional_str(args, "channel", "");
    let message = optional_str(args, "message", "");
    if channel.is_empty() || message.is_empty() {
        return Err(error_object("channel and message are required"));
    }
    let mut client = client(&url, "PUBLISH").await?;
    let reply = run(&mut client, "PUBLISH", &["PUBLISH", &channel, &message]).await?;
    let receivers = integer(reply).map_err(|error| redis_error("PUBLISH", error))?;
    Ok(json!({"channel": channel, "receivers": receivers}))
}

async fn info_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let _ = args;
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let mut client = client(&url, "INFO").await?;
    let reply = run(&mut client, "INFO", &["INFO"]).await?;
    let text = bulk(reply)
        .map_err(|error| redis_error("INFO", error))?
        .unwrap_or_default();
    let info = parse_info(&text);
    let get = |key: &str, default: Value| info.get(key).cloned().unwrap_or(default);
    Ok(json!({
        "redis_version": get("redis_version", json!("")),
        "connected_clients": get("connected_clients", json!(0)),
        "used_memory_human": get("used_memory_human", json!("")),
        "total_connections_received": get("total_connections_received", json!(0)),
        "uptime_in_seconds": get("uptime_in_seconds", json!(0)),
        "db0": get("db0", json!({})),
    }))
}

async fn ttl_impl(args: &Map<String, Value>, ctx: &ToolContext) -> Result<Value, Value> {
    let Some(url) = url(ctx) else {
        return Err(auth_error());
    };
    let key = optional_str(args, "key", "");
    if key.is_empty() {
        return Err(error_object("key is required"));
    }
    let mut client = client(&url, "TTL").await?;
    let reply = run(&mut client, "TTL", &["TTL", &key]).await?;
    let ttl = integer(reply).map_err(|error| redis_error("TTL", error))?;
    Ok(json!({"key": key, "ttl": ttl}))
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn handler_get(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_set(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { set_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_delete(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { delete_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_keys(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { keys_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_hset(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { hset_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_hgetall(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { hgetall_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_lpush(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { lpush_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_lrange(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { lrange_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_publish(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { publish_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_info(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { info_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn handler_ttl(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { ttl_impl(&args, &ctx).await.unwrap_or_else(|e| e) })
}

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "redis_get",
                "Get the value of a Redis key.",
                vec![ParamDef::required("key", "string")],
            ),
            handler_get,
        ),
        RegisteredTool::new(
            definition(
                "redis_set",
                "Set a Redis key-value pair with optional TTL.",
                vec![
                    ParamDef::required("key", "string"),
                    ParamDef::required("value", "string"),
                    ParamDef::optional("ttl", "integer", json!(0)),
                ],
            ),
            handler_set,
        ),
        RegisteredTool::new(
            definition(
                "redis_delete",
                "Delete one or more Redis keys.",
                vec![ParamDef::required("keys", "string")],
            ),
            handler_delete,
        ),
        RegisteredTool::new(
            definition(
                "redis_keys",
                "List Redis keys matching a pattern using SCAN (non-blocking).",
                vec![
                    ParamDef::optional("pattern", "string", json!("*")),
                    ParamDef::optional("count", "integer", json!(100)),
                ],
            ),
            handler_keys,
        ),
        RegisteredTool::new(
            definition(
                "redis_hset",
                "Set a field in a Redis hash.",
                vec![
                    ParamDef::required("key", "string"),
                    ParamDef::required("field", "string"),
                    ParamDef::required("value", "string"),
                ],
            ),
            handler_hset,
        ),
        RegisteredTool::new(
            definition(
                "redis_hgetall",
                "Get all fields and values from a Redis hash.",
                vec![ParamDef::required("key", "string")],
            ),
            handler_hgetall,
        ),
        RegisteredTool::new(
            definition(
                "redis_lpush",
                "Push one or more values to the head of a Redis list.",
                vec![
                    ParamDef::required("key", "string"),
                    ParamDef::required("values", "string"),
                ],
            ),
            handler_lpush,
        ),
        RegisteredTool::new(
            definition(
                "redis_lrange",
                "Get a range of elements from a Redis list.",
                vec![
                    ParamDef::required("key", "string"),
                    ParamDef::optional("start", "integer", json!(0)),
                    ParamDef::optional("stop", "integer", json!(-1)),
                ],
            ),
            handler_lrange,
        ),
        RegisteredTool::new(
            definition(
                "redis_publish",
                "Publish a message to a Redis channel.",
                vec![
                    ParamDef::required("channel", "string"),
                    ParamDef::required("message", "string"),
                ],
            ),
            handler_publish,
        ),
        RegisteredTool::new(
            definition(
                "redis_info",
                "Get Redis server information and statistics.",
                vec![],
            ),
            handler_info,
        ),
        RegisteredTool::new(
            definition(
                "redis_ttl",
                "Get the time-to-live of a Redis key in seconds.",
                vec![ParamDef::required("key", "string")],
            ),
            handler_ttl,
        ),
    ]
}
