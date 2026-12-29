//! `dream-mcp` — Protocols: Model Context Protocol client + server.
//!
//! MCP (2026 specification, protocol version `2026-03-19`) is the
//! standard interface for external tools and services. Phase 5:
//!
//! * **Tools** — the server exposes the full Dream Agent tool
//!   registry (generated from `dream-tools`), filtered by execution
//!   mode: Observe mode exposes read-only tools only; Supervised /
//!   Autonomous expose the full registry (the CLI wires the handler
//!   through the permission engine, and mutating tools still need
//!   their per-category approval).
//! * **Prompts** — `prompts/list` + `prompts/get` with built-in
//!   prompts (`plan-goal`, `review-changes`).
//! * **Resources** — `resources/list` + `resources/read` with
//!   built-in resources (`dream://status`, `dream://tools`).
//! * **Transports** — stdio (Phase 2) and SSE (Phase 5): the client
//!   can talk to an MCP server over HTTP Server-Sent Events, and the
//!   Axum API serves MCP over SSE at `/mcp/sse`.
//!
//! Capabilities advertised in `initialize`:
//! `tools`, `prompts`, `resources`. Not yet implemented: sampling,
//! elicitation, roots, progress notifications, task support.

use anyhow::{anyhow, Result};
use dream_permissions::Mode;
use dream_tools::ToolRegistry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The MCP protocol version Dream Agent speaks (2026 spec).
pub const PROTOCOL_VERSION: &str = "2026-03-19";
/// The agent version reported in `initialize`.
pub const AGENT_VERSION: &str = "1.0.1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Value,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
}

impl JsonRpcRequest {
    pub fn new(id: i64, method: &str, params: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0".to_string(),
            id: Value::from(id),
            method: method.to_string(),
            params,
        }
    }

    pub fn initialize() -> Self {
        Self::new(
            1,
            "initialize",
            Some(serde_json::json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
                "clientInfo": {"name": "dream-agent", "version": AGENT_VERSION},
            })),
        )
    }

    pub fn tools_list() -> Self {
        Self::new(2, "tools/list", None)
    }

    pub fn tools_call(name: &str, arguments: Value) -> Self {
        Self::new(
            3,
            "tools/call",
            Some(serde_json::json!({"name": name, "arguments": arguments})),
        )
    }

    pub fn ping() -> Self {
        Self::new(4, "ping", None)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

/// Input schema for a tool, by name. The common tools get a precise
/// schema; anything else gets a generic object schema (arguments are
/// still validated by the tool registry when the call runs).
pub fn tool_input_schema(name: &str) -> Value {
    let obj = |props: Value, required: &[&str]| {
        serde_json::json!({
            "type": "object",
            "properties": props,
            "required": required,
        })
    };
    match name {
        "fs_read" | "fs_write" | "fs_append" | "fs_delete" | "fs_backup" => {
            obj(serde_json::json!({"path": {"type": "string"}}), &["path"])
        }
        "fs_list" | "fs_search" => obj(
            serde_json::json!({
                "path": {"type": "string"},
                "query": {"type": "string"},
            }),
            &[],
        ),
        "terminal" => obj(
            serde_json::json!({"command": {"type": "string"}}),
            &["command"],
        ),
        "calculator" => obj(
            serde_json::json!({"expression": {"type": "string"}}),
            &["expression"],
        ),
        "git_status" | "git_log" | "git_diff" | "git_branch" | "git_commit" | "git_push"
        | "git_pull" | "git_pr" | "git_conflicts" => obj(
            serde_json::json!({
                "path": {"type": "string"},
                "message": {"type": "string"},
            }),
            &[],
        ),
        "web_fetch" => obj(serde_json::json!({"url": {"type": "string"}}), &["url"]),
        "research_topic" => obj(serde_json::json!({"topic": {"type": "string"}}), &["topic"]),
        _ => serde_json::json!({"type": "object"}),
    }
}

/// Tools that write in the Git category. The `Git` category is
/// coarse — `git_status`/`git_log`/`git_diff` are reads, but these
/// five mutate (branch create/switch, commit, push, pull, open a
/// PR). The MCP layer adds this name-level guard so Observe mode
/// stays read-only. (The guard is still needed on top of the
/// category check: `git_branch`/`git_commit` are `GitWrite`, but
/// `git_push` stays `Git` so its call reaches the handler, where
/// the `Publish` explicit-approval check runs.)
const MUTATING_GIT_TOOLS: &[&str] = &["git_branch", "git_commit", "git_push", "git_pull", "git_pr"];

/// True when a tool is safe to run in Observe mode: its category is
/// not mutating and it is not one of the mutating Git tools.
pub fn is_read_only_tool(name: &str, category: dream_permissions::Category) -> bool {
    !category.is_mutating() && !MUTATING_GIT_TOOLS.contains(&name)
}

/// The tools Dream Agent exposes as an MCP **server**, generated from
/// the real tool registry. In Observe mode only read-only tools are
/// listed; Supervised / Autonomous list the full registry (the
/// handler still runs every call through the permission engine).
pub fn server_tools_for(mode: Mode) -> Vec<McpTool> {
    ToolRegistry::specs()
        .into_iter()
        .filter(|spec| match mode {
            Mode::Observe => is_read_only_tool(spec.name, spec.category),
            _ => true,
        })
        .map(|spec| McpTool {
            name: spec.name.to_string(),
            description: spec.description.to_string(),
            input_schema: tool_input_schema(spec.name),
        })
        .collect()
}

/// The Observe-mode tool list (the safe default).
pub fn server_tools() -> Vec<McpTool> {
    server_tools_for(Mode::Observe)
}

/// Built-in prompts served by `prompts/list` + `prompts/get`.
pub fn server_prompts() -> Vec<Value> {
    vec![
        serde_json::json!({
            "name": "plan-goal",
            "description": "Turn a goal into an executable plan before acting on it",
            "arguments": [{"name": "goal", "description": "The goal to plan", "required": true}],
        }),
        serde_json::json!({
            "name": "review-changes",
            "description": "Independently review changes made in the workspace",
            "arguments": [{"name": "path", "description": "Workspace path to review", "required": false}],
        }),
    ]
}

pub fn prompt_content(name: &str, args: &Value) -> Result<Value> {
    match name {
        "plan-goal" => {
            let goal = args["goal"].as_str().unwrap_or("the goal");
            Ok(serde_json::json!({
                "description": "Plan for the goal",
                "messages": [{
                    "role": "user",
                    "content": {"type": "text", "text": format!(
                        "Turn this goal into an executable plan with steps, dependencies and verification for each step. Do not execute anything yet. Goal: {}", goal)}
                }],
            }))
        }
        "review-changes" => {
            let path = args["path"].as_str().unwrap_or(".");
            Ok(serde_json::json!({
                "description": "Review workspace changes",
                "messages": [{
                    "role": "user",
                    "content": {"type": "text", "text": format!(
                        "Independently review the changes in {}. Verify each change against its evidence; report what is proven, what is assumed, and what failed.", path)}
                }],
            }))
        }
        other => Err(anyhow!("unknown prompt '{}'", other)),
    }
}

/// Built-in resources served by `resources/list` + `resources/read`.
pub fn server_resources() -> Vec<Value> {
    vec![
        serde_json::json!({
            "uri": "dream://status",
            "name": "Dream Agent status",
            "description": "Agent version and mode",
            "mimeType": "application/json",
        }),
        serde_json::json!({
            "uri": "dream://tools",
            "name": "Tool registry",
            "description": "The tools exposed by this server",
            "mimeType": "application/json",
        }),
    ]
}

pub fn resource_content(uri: &str) -> Result<Value> {
    match uri {
        "dream://status" => Ok(serde_json::json!({
            "name": "dream-agent",
            "version": AGENT_VERSION,
            "protocolVersion": PROTOCOL_VERSION,
        })),
        "dream://tools" => Ok(serde_json::json!({
            "tools": server_tools_for(Mode::Autonomous).iter().map(|t| t.name.clone()).collect::<Vec<_>>(),
        })),
        other => Err(anyhow!("unknown resource '{}'", other)),
    }
}

/// Parse a `tools/list` result into tool names.
pub fn parse_tools_list(response: &JsonRpcResponse) -> Result<Vec<String>> {
    let result = response
        .result
        .as_ref()
        .ok_or_else(|| anyhow!("response has no result"))?;
    let tools = result["tools"]
        .as_array()
        .ok_or_else(|| anyhow!("tools/list result has no tools array"))?;
    Ok(tools
        .iter()
        .filter_map(|t| t["name"].as_str().map(|s| s.to_string()))
        .collect())
}

// ------------------------------------------------------- stdio transport
// Phase 2: the protocol types above now have a real transport.
// The client spawns an external MCP server as a child process and
// talks JSON-RPC over its stdin/stdout (one JSON object per line).
// The server does the reverse: it reads requests from stdin and
// writes responses to stdout. Nothing here is faked — if the child
// dies or sends garbage, the caller gets an error, not a pretence.

use std::sync::Arc;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command as TokioCommand};

pub struct McpStdioClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpStdioClient {
    /// Spawn an external MCP server. The command is executed
    /// directly (no shell); it must speak JSON-RPC on stdio.
    pub async fn spawn(command: &str, args: &[String]) -> Result<Self> {
        let mut cmd = TokioCommand::new(command);
        cmd.args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            // External servers do not inherit provider keys, and do
            // not outlive the client.
            .env_clear()
            .kill_on_drop(true);
        for key in ["PATH", "HOME", "TERM", "TMPDIR"] {
            if let Ok(v) = std::env::var(key) {
                cmd.env(key, v);
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| anyhow!("failed to spawn MCP server '{}': {}", command, e))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    /// Send one request and wait for the response with the matching
    /// id (other lines — notifications, other ids — are skipped).
    pub async fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let req = JsonRpcRequest::new(id, method, params);
        let line = serde_json::to_string(&req)?;
        self.stdin.write_all(line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        let deadline = std::time::Duration::from_secs(30);
        let resp: JsonRpcResponse = tokio::time::timeout(deadline, async {
            loop {
                let mut line = String::new();
                // Cap one response line at 4 MiB.
                let n = tokio::io::AsyncReadExt::take(&mut self.stdout, 4 * 1024 * 1024)
                    .read_line(&mut line)
                    .await?;
                if line.len() >= 4 * 1024 * 1024 && !line.ends_with('\n') {
                    return Err(anyhow!("MCP server response line exceeds the 4 MiB limit"));
                }
                if n == 0 {
                    return Err(anyhow!("MCP server closed stdout (did it crash?)"));
                }
                let value: Value = match serde_json::from_str(line.trim()) {
                    Ok(v) => v,
                    Err(_) => continue, // garbage line: skip, do not crash
                };
                if value.get("id") != Some(&Value::from(id)) {
                    continue; // notification or a different request's answer
                }
                let resp: JsonRpcResponse = serde_json::from_value(value)?;
                return Ok(resp);
            }
        })
        .await
        .map_err(|_| anyhow!("MCP request '{}' timed out after 30s", method))??;
        if let Some(err) = resp.error {
            return Err(anyhow!("MCP error {}: {}", err.code, err.message));
        }
        resp.result
            .ok_or_else(|| anyhow!("MCP response had neither result nor error"))
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let req = JsonRpcRequest::initialize();
        let id = req.id.clone();
        let _ = id;
        self.request("initialize", req.params).await
    }

    pub async fn list_tools(&mut self) -> Result<Vec<String>> {
        let result = self.request("tools/list", None).await?;
        let tools = result["tools"]
            .as_array()
            .ok_or_else(|| anyhow!("tools/list result has no tools array"))?;
        Ok(tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(|s| s.to_string()))
            .collect())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request(
            "tools/call",
            Some(serde_json::json!({"name": name, "arguments": arguments})),
        )
        .await
    }

    pub async fn list_prompts(&mut self) -> Result<Vec<String>> {
        let result = self.request("prompts/list", None).await?;
        let prompts = result["prompts"]
            .as_array()
            .ok_or_else(|| anyhow!("prompts/list result has no prompts array"))?;
        Ok(prompts
            .iter()
            .filter_map(|t| t["name"].as_str().map(|s| s.to_string()))
            .collect())
    }

    pub async fn get_prompt(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request(
            "prompts/get",
            Some(serde_json::json!({"name": name, "arguments": arguments})),
        )
        .await
    }

    pub async fn list_resources(&mut self) -> Result<Vec<String>> {
        let result = self.request("resources/list", None).await?;
        let resources = result["resources"]
            .as_array()
            .ok_or_else(|| anyhow!("resources/list result has no resources array"))?;
        Ok(resources
            .iter()
            .filter_map(|t| t["uri"].as_str().map(|s| s.to_string()))
            .collect())
    }

    pub async fn read_resource(&mut self, uri: &str) -> Result<Value> {
        self.request("resources/read", Some(serde_json::json!({"uri": uri})))
            .await
    }

    /// Stop the server process.
    pub async fn shutdown(mut self) -> Result<()> {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        Ok(())
    }
}

// ------------------------------------------------------- SSE transport
// Phase 5: the client can also talk to an MCP server over HTTP
// Server-Sent Events (the transport the Axum API serves at
// `/mcp/sse`). Only `http://` URLs are supported — in practice SSE
// servers are local (localhost), and remote servers should use
// stdio. The client speaks raw HTTP/1.1 over a Tokio TcpStream
// (chunked transfer encoding, as SSE requires) and POSTs JSON-RPC
// requests with the blocking `dream-http` agent.

fn parse_http_url(url: &str) -> Result<(String, u16, String)> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(anyhow!("malformed MCP SSE URL"));
    }
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        anyhow!("SSE client only supports http:// URLs (use stdio for remote MCP servers)")
    })?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if hostport.contains('@') {
        return Err(anyhow!("MCP SSE URL must not contain userinfo"));
    }
    let (host, port) = match hostport.rfind(':') {
        Some(i) => (
            hostport[..i].to_string(),
            hostport[i + 1..]
                .parse()
                .map_err(|_| anyhow!("bad port in MCP SSE URL"))?,
        ),
        None => (hostport.to_string(), 80),
    };
    if host.is_empty() {
        return Err(anyhow!("MCP SSE URL has no host"));
    }
    Ok((host, port, path.to_string()))
}

fn join_endpoint(base_url: &str, endpoint: &str) -> Result<String> {
    if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
        // A server-supplied absolute endpoint must stay on the origin
        // the user connected to — otherwise a hostile/compromised
        // server redirects our POSTs (with tool arguments) anywhere.
        let origin = |u: &str| {
            u.split("://")
                .nth(1)
                .map(|r| r.split('/').next().unwrap_or("").to_ascii_lowercase())
        };
        if origin(endpoint) != origin(base_url) {
            return Err(anyhow!(
                "MCP server sent an endpoint on a different origin; refusing: {endpoint}"
            ));
        }
        return Ok(endpoint.to_string());
    }
    // A leading "/" is relative to the origin (scheme://host:port),
    // not to the SSE path — per the MCP SSE transport spec.
    if let Some(slash) = endpoint.strip_prefix('/') {
        let _ = slash;
        if let Some(scheme_end) = base_url.find("://") {
            let after_scheme = &base_url[scheme_end + 3..];
            let origin_end = after_scheme
                .find('/')
                .map(|i| scheme_end + 3 + i)
                .unwrap_or(base_url.len());
            let origin = &base_url[..origin_end];
            return Ok(format!("{}{}", origin, endpoint));
        }
        return Ok(endpoint.to_string());
    }
    let base = base_url.trim_end_matches('/');
    Ok(format!("{}/{}", base, endpoint))
}

/// One parsed SSE event: (event name, data).
struct SseReader<R: AsyncBufRead + Unpin> {
    reader: R,
    buf: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> SseReader<R> {
    fn new(reader: R) -> Self {
        Self {
            reader,
            buf: Vec::new(),
        }
    }

    /// Read the next chunked-transfer chunk. Returns `None` at EOF.
    async fn next_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        let mut size_line = String::new();
        let n = self.reader.read_line(&mut size_line).await?;
        if n == 0 {
            return Ok(None);
        }
        let size_str = size_line.trim().split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| anyhow!("invalid chunk size in SSE stream: '{}'", size_str))?;
        if size > 4 * 1024 * 1024 {
            return Err(anyhow!("SSE chunk size {size} exceeds the 4 MiB limit"));
        }
        if size == 0 {
            // Terminal chunk: read the trailing CRLF and report EOF.
            let mut tail = [0u8; 2];
            use tokio::io::AsyncReadExt;
            let _ = self.reader.read_exact(&mut tail).await;
            return Ok(None);
        }
        let mut chunk = vec![0u8; size];
        use tokio::io::AsyncReadExt;
        self.reader.read_exact(&mut chunk).await?;
        let mut crlf = [0u8; 2];
        let _ = self.reader.read_exact(&mut crlf).await;
        Ok(Some(chunk))
    }

    /// Read the next complete SSE event.
    async fn next_event(&mut self) -> Result<Option<(String, String)>> {
        loop {
            if let Some(pos) = find_event_end(&self.buf) {
                let raw: Vec<u8> = self.buf.drain(..pos).collect();
                // Drain the blank-line terminator.
                let term = if self.buf.starts_with(b"\r\n\r\n") {
                    4
                } else {
                    2
                };
                self.buf.drain(..term.min(self.buf.len()));
                let text = String::from_utf8_lossy(&raw).to_string();
                let mut event = String::new();
                let mut data = String::new();
                for line in text.lines() {
                    if let Some(v) = line.strip_prefix("event:") {
                        event = v.trim().to_string();
                    } else if let Some(v) = line.strip_prefix("data:") {
                        if !data.is_empty() {
                            data.push('\n');
                        }
                        data.push_str(v.trim_start());
                    }
                }
                return Ok(Some((event, data)));
            }
            match self.next_chunk().await? {
                Some(chunk) => {
                    if self.buf.len() + chunk.len() > 8 * 1024 * 1024 {
                        return Err(anyhow!("SSE event exceeds the 8 MiB limit"));
                    }
                    self.buf.extend_from_slice(&chunk);
                }
                None => {
                    if self.buf.is_empty() {
                        return Ok(None);
                    }
                    let raw = std::mem::take(&mut self.buf);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let mut event = String::new();
                    let mut data = String::new();
                    for line in text.lines() {
                        if let Some(v) = line.strip_prefix("event:") {
                            event = v.trim().to_string();
                        } else if let Some(v) = line.strip_prefix("data:") {
                            if !data.is_empty() {
                                data.push('\n');
                            }
                            data.push_str(v.trim_start());
                        }
                    }
                    return Ok(Some((event, data)));
                }
            }
        }
    }
}

fn find_event_end(buf: &[u8]) -> Option<usize> {
    // An event ends at a blank line: "\n\n" or "\r\n\r\n".
    for i in 0..buf.len().saturating_sub(1) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some(i);
        }
        if i + 3 < buf.len() && &buf[i..i + 4] == b"\r\n\r\n" {
            return Some(i);
        }
    }
    None
}

pub struct McpSseClient {
    endpoint: String,
    next_id: i64,
    responses: tokio::sync::mpsc::UnboundedReceiver<Value>,
}

impl McpSseClient {
    /// Connect to an MCP server's SSE endpoint, e.g.
    /// `http://127.0.0.1:8080/mcp/sse`. Reads events until the
    /// server sends its `endpoint` event, then spawns a background
    /// task forwarding `message` events (JSON-RPC responses) to
    /// `request()`.
    pub async fn connect(url: &str) -> Result<Self> {
        let (host, port, path) = parse_http_url(url)?;
        let addr = format!("{}:{}", host, port);
        let stream = tokio::net::TcpStream::connect(&addr)
            .await
            .map_err(|e| anyhow!("cannot connect to MCP SSE server {}: {}", addr, e))?;
        let mut reader = BufReader::new(stream);
        use tokio::io::AsyncWriteExt;
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nAccept: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n",
            path, addr
        );
        reader.get_mut().write_all(request.as_bytes()).await?;
        reader.get_mut().flush().await?;
        // Status line + headers.
        let mut status = String::new();
        reader.read_line(&mut status).await?;
        let code: u32 = status
            .split_whitespace()
            .nth(1)
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        if code != 200 {
            return Err(anyhow!("MCP SSE server returned: {}", status.trim()));
        }
        loop {
            let mut line = String::new();
            let n = reader.read_line(&mut line).await?;
            if n == 0 {
                return Err(anyhow!("MCP SSE server closed the connection"));
            }
            if line == "\r\n" || line == "\n" {
                break;
            }
        }
        let mut sse = SseReader::new(reader);
        let endpoint = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                match sse.next_event().await? {
                    Some((event, data)) if event == "endpoint" => {
                        return Ok::<String, anyhow::Error>(data);
                    }
                    Some(_) => continue,
                    None => return Err(anyhow!("SSE stream ended before the endpoint event")),
                }
            }
        })
        .await
        .map_err(|_| anyhow!("timed out waiting for the MCP SSE endpoint event"))??;
        let endpoint = join_endpoint(url, &endpoint)?;
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Ok(Some((event, data))) = sse.next_event().await {
                if event == "message" {
                    if let Ok(value) = serde_json::from_str::<Value>(&data) {
                        if tx.send(value).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Ok(Self {
            endpoint,
            next_id: 1,
            responses: rx,
        })
    }

    /// Send one JSON-RPC request over HTTP POST and wait for the
    /// matching response on the SSE stream.
    pub async fn request(&mut self, method: &str, params: Option<Value>) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let req = JsonRpcRequest::new(id, method, params);
        let body = serde_json::to_string(&req)?;
        let endpoint = self.endpoint.clone();
        let status_body = tokio::task::spawn_blocking(move || {
            let agent = dream_http::agent_for(&endpoint, 30);
            let mut resp = agent
                .post(&endpoint)
                .header("Content-Type", "application/json")
                .send(&body)?;
            let status = resp.status().as_u16();
            let text = resp.body_mut().read_to_string()?;
            Ok::<(u16, String), anyhow::Error>((status, text))
        })
        .await
        .map_err(|e| anyhow!("SSE POST task failed: {e}"))??;
        let (status, _) = status_body;
        if !(200..300).contains(&status) {
            return Err(anyhow!("MCP SSE POST returned HTTP {}", status));
        }
        let deadline = std::time::Duration::from_secs(30);
        let resp: JsonRpcResponse = tokio::time::timeout(deadline, async {
            loop {
                let Some(value) = self.responses.recv().await else {
                    return Err(anyhow!("MCP SSE stream closed"));
                };
                if value.get("id") != Some(&Value::from(id)) {
                    continue;
                }
                let resp: JsonRpcResponse = serde_json::from_value(value)?;
                return Ok(resp);
            }
        })
        .await
        .map_err(|_| anyhow!("MCP SSE request '{}' timed out after 30s", method))??;
        if let Some(err) = resp.error {
            return Err(anyhow!("MCP error {}: {}", err.code, err.message));
        }
        resp.result
            .ok_or_else(|| anyhow!("MCP response had neither result nor error"))
    }

    pub async fn initialize(&mut self) -> Result<Value> {
        let req = JsonRpcRequest::initialize();
        self.request("initialize", req.params).await
    }

    pub async fn list_tools(&mut self) -> Result<Vec<String>> {
        let result = self.request("tools/list", None).await?;
        let tools = result["tools"]
            .as_array()
            .ok_or_else(|| anyhow!("tools/list result has no tools array"))?;
        Ok(tools
            .iter()
            .filter_map(|t| t["name"].as_str().map(|s| s.to_string()))
            .collect())
    }

    pub async fn call_tool(&mut self, name: &str, arguments: Value) -> Result<Value> {
        self.request(
            "tools/call",
            Some(serde_json::json!({"name": name, "arguments": arguments})),
        )
        .await
    }
}

/// An MCP server over stdio. The `tool_handler` runs a tool by name
/// and returns its result as JSON; the CLI wires it to the tool
/// registry via [`McpServer::with_registry`] (full registry, with
/// permission checks). Unknown tools and unknown methods are
/// JSON-RPC errors, not panics.
///
/// The handler is async because the real tool registry is async
/// (terminal, git, browser tools all await).
pub type ToolHandler = Arc<
    dyn Fn(
            &str,
            Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send>>
        + Send
        + Sync,
>;

pub struct McpServer {
    tool_handler: ToolHandler,
    mode: Mode,
}

impl McpServer {
    pub fn new<F, Fut>(tool_handler: F) -> Self
    where
        F: Fn(&str, Value) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        Self {
            tool_handler: Arc::new(move |name, args| {
                Box::pin(tool_handler(name, args))
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send>>
            }),
            mode: Mode::Observe,
        }
    }

    /// Serve with an explicit execution mode. Observe lists and runs
    /// read-only tools only; Supervised / Autonomous list the full
    /// registry (the handler still enforces per-category approvals).
    pub fn with_mode<F, Fut>(tool_handler: F, mode: Mode) -> Self
    where
        F: Fn(&str, Value) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        Self {
            tool_handler: Arc::new(move |name, args| {
                Box::pin(tool_handler(name, args))
                    as std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value>> + Send>>
            }),
            mode,
        }
    }

    /// A server wired to the real tool registry, with permission
    /// checks. `mode` controls which tools are listed and which
    /// categories are pre-granted: Observe = read-only tools only;
    /// Supervised = mutating tools need approval (which fails over
    /// MCP, since there is no user to ask — the caller gets a
    /// `needs approval` error); Autonomous = the policy's grants
    /// apply. Filesystem tools are confined to `workspace`.
    pub fn with_registry(
        workspace: std::path::PathBuf,
        data_dir: std::path::PathBuf,
        mode: Mode,
    ) -> Self {
        let ws = workspace.clone();
        let dd = data_dir.clone();
        Self::with_mode(
            move |name, args| {
                let ws = ws.clone();
                let dd = dd.clone();
                let name = name.to_string();
                async move {
                    let policy = dream_permissions::Policy::with_mode(mode)
                        .allow_path(ws.to_string_lossy().as_ref());
                    let mut engine = dream_permissions::PermissionEngine::new(policy);
                    let ctx = dream_tools::ToolContext {
                        workspace_root: ws,
                        terminal_timeout_secs: 30,
                        checkpoint_dir: Some(dd.join("checkpoints")),
                        history_path: None,
                        data_dir: Some(dd),
                    };
                    // Observe mode is read-only, enforced here as well
                    // as in the listing: the Git category is coarse,
                    // so the name-level guard matters (git_push must
                    // never execute in Observe mode).
                    if mode == Mode::Observe {
                        let Some(spec) = dream_tools::ToolRegistry::spec(&name) else {
                            return Err(anyhow!("unknown tool '{}'", name));
                        };
                        if !is_read_only_tool(&name, spec.category) {
                            return Err(anyhow!(
                                "tool '{}' is not available in Observe mode",
                                name
                            ));
                        }
                    }
                    let result =
                        dream_tools::ToolRegistry::execute(&name, &args, &ctx, &mut engine).await;
                    if result.needs_approval {
                        return Err(anyhow!(
                            "tool '{}' needs approval ({}); MCP clients cannot approve — run the agent in Autonomous mode or grant the category first",
                            name,
                            result.output
                        ));
                    }
                    if !result.success {
                        return Err(anyhow!("tool '{}' failed: {}", name, result.output));
                    }
                    Ok(serde_json::json!({
                        "output": result.output,
                        "evidence": result.evidence,
                    }))
                }
            },
            mode,
        )
    }

    /// A server with no tools — useful for tests and for a bare
    /// protocol endpoint.
    pub fn empty() -> Self {
        Self::new(|_, _| async move { Err(anyhow!("no tools registered")) })
    }

    /// Handle one request (no I/O, fully testable — the tool call
    /// itself is awaited).
    pub async fn handle(&self, req: &JsonRpcRequest) -> JsonRpcResponse {
        let ok = |result: Value| JsonRpcResponse {
            jsonrpc: "2.0".to_string(),
            id: req.id.clone(),
            result: Some(result),
            error: None,
        };
        let err = |code: i64, message: String| JsonRpcResponse {
            jsonrpc: "2.0".to_string(),
            id: req.id.clone(),
            result: None,
            error: Some(JsonRpcError { code, message }),
        };
        match req.method.as_str() {
            "initialize" => ok(serde_json::json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {"tools": {}, "prompts": {}, "resources": {}},
                "serverInfo": {"name": "dream-agent", "version": AGENT_VERSION},
            })),
            "ping" => ok(serde_json::json!({})),
            "tools/list" => ok(serde_json::json!({
                "tools": server_tools_for(self.mode),
            })),
            "prompts/list" => ok(serde_json::json!({
                "prompts": server_prompts(),
            })),
            "prompts/get" => {
                let params = req.params.clone().unwrap_or(Value::Null);
                let name = params["name"].as_str().unwrap_or("");
                let arguments = params["arguments"].clone();
                match prompt_content(name, &arguments) {
                    Ok(value) => ok(value),
                    Err(e) => err(-32602, e.to_string()),
                }
            }
            "resources/list" => ok(serde_json::json!({
                "resources": server_resources(),
            })),
            "resources/read" => {
                let params = req.params.clone().unwrap_or(Value::Null);
                let uri = params["uri"].as_str().unwrap_or("");
                match resource_content(uri) {
                    Ok(value) => ok(serde_json::json!({
                        "contents": [{
                            "uri": uri,
                            "mimeType": "application/json",
                            "text": value.to_string(),
                        }],
                    })),
                    Err(e) => err(-32602, e.to_string()),
                }
            }
            "tools/call" => {
                let params = req.params.clone().unwrap_or(Value::Null);
                let name = params["name"].as_str().unwrap_or("");
                let arguments = params["arguments"].clone();
                match (self.tool_handler)(name, arguments).await {
                    Ok(value) => {
                        let text = value
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| value.to_string());
                        ok(serde_json::json!({
                            "content": [{"type": "text", "text": text}],
                            "isError": false,
                        }))
                    }
                    Err(e) => err(-32602, format!("tool '{}' failed: {}", name, e)),
                }
            }
            other => err(-32601, format!("method not found: {}", other)),
        }
    }

    /// Serve requests from `reader`, writing responses to `writer`,
    /// until EOF. Notifications (no `id`) get no response; malformed
    /// lines are skipped, not fatal.
    pub async fn serve_io<R, W>(self, reader: R, mut writer: W) -> Result<()>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut lines = reader.lines();
        while let Some(line) = lines.next_line().await? {
            let line = line.trim().to_string();
            if line.is_empty() {
                continue;
            }
            let value: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if value.get("id").is_none() {
                continue; // notification — no response
            }
            let Ok(req) = serde_json::from_value::<JsonRpcRequest>(value) else {
                continue;
            };
            let resp = self.handle(&req).await;
            let out = serde_json::to_string(&resp)?;
            writer.write_all(out.as_bytes()).await?;
            writer.write_all(b"\n").await?;
            writer.flush().await?;
        }
        Ok(())
    }

    /// Serve on process stdio (`dream mcp serve`).
    pub async fn serve_stdio(self) -> Result<()> {
        let stdin = tokio::io::stdin();
        let stdout = tokio::io::stdout();
        self.serve_io(BufReader::new(stdin), stdout).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_request_shape() {
        let req = JsonRpcRequest::initialize();
        assert_eq!(req.jsonrpc, "2.0");
        assert_eq!(req.method, "initialize");
        let s = serde_json::to_string(&req).unwrap();
        let back: JsonRpcRequest = serde_json::from_str(&s).unwrap();
        assert_eq!(back.method, "initialize");
    }

    #[test]
    fn tools_call_request_shape() {
        let req = JsonRpcRequest::tools_call("fs_read", serde_json::json!({"path": "README.md"}));
        assert_eq!(req.method, "tools/call");
        assert_eq!(req.params.as_ref().unwrap()["name"], "fs_read");
    }

    #[test]
    fn response_roundtrip() {
        let resp = JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: Value::from(2),
            result: Some(serde_json::json!({"tools": [{"name": "search"}]})),
            error: None,
        };
        let names = parse_tools_list(&resp).unwrap();
        assert_eq!(names, vec!["search"]);
    }

    #[test]
    fn parse_tools_list_errors_without_result() {
        let resp = JsonRpcResponse {
            jsonrpc: "2.0".into(),
            id: Value::from(2),
            result: None,
            error: Some(JsonRpcError {
                code: -32601,
                message: "not found".into(),
            }),
        };
        assert!(parse_tools_list(&resp).is_err());
    }

    #[test]
    fn server_tools_come_from_the_registry_and_observe_is_read_only() {
        let observe = server_tools();
        assert_eq!(
            observe.len(),
            9,
            "read-only tool count changed; update SECURITY.md"
        );
        assert!(observe.iter().any(|t| t.name == "fs_read"));
        assert!(observe.iter().any(|t| t.name == "calculator"));
        assert!(observe.iter().any(|t| t.name == "git_status"));
        assert!(observe.iter().any(|t| t.name == "git_log"));
        assert!(!observe.iter().any(|t| t.name == "fs_write"));
        assert!(!observe.iter().any(|t| t.name == "terminal"));
        // The Git category is coarse: mutating git tools must not
        // leak into the Observe list.
        assert!(!observe.iter().any(|t| t.name == "git_push"));
        assert!(!observe.iter().any(|t| t.name == "git_commit"));
        assert!(!observe.iter().any(|t| t.name == "git_branch"));
        assert!(!observe.iter().any(|t| t.name == "git_pull"));
        assert!(!observe.iter().any(|t| t.name == "git_pr"));
        let all = server_tools_for(Mode::Autonomous);
        assert!(all.len() > observe.len());
        assert!(all.iter().any(|t| t.name == "fs_write"));
        assert!(all.iter().any(|t| t.name == "terminal"));
        // Observe is the default.
        assert_eq!(server_tools().len(), observe.len());
    }

    #[test]
    fn git_branch_is_mutating_for_the_observe_guard() {
        use dream_permissions::Category;
        // git_branch creates/switches branches: it must never be
        // listed or callable in Observe mode.
        assert!(!is_read_only_tool("git_branch", Category::GitWrite));
        // Even if a future registry change put git_branch back in
        // the read-only Git category, the name-level guard must
        // still exclude it from Observe mode.
        assert!(!is_read_only_tool("git_branch", Category::Git));
        assert!(is_read_only_tool("git_status", Category::Git));
        assert!(MUTATING_GIT_TOOLS.contains(&"git_branch"));
    }

    #[tokio::test]
    async fn server_handles_prompts_and_resources() {
        let server = McpServer::empty();
        let prompts = server
            .handle(&JsonRpcRequest::new(10, "prompts/list", None))
            .await;
        assert!(prompts.error.is_none());
        let names: Vec<_> = prompts.result.as_ref().unwrap()["prompts"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p["name"].as_str())
            .collect();
        assert!(names.contains(&"plan-goal"));
        let get = server
            .handle(&JsonRpcRequest::new(
                11,
                "prompts/get",
                Some(serde_json::json!({"name": "plan-goal", "arguments": {"goal": "ship it"}})),
            ))
            .await;
        assert!(get.error.is_none());
        let resources = server
            .handle(&JsonRpcRequest::new(12, "resources/list", None))
            .await;
        assert!(resources.error.is_none());
        let read = server
            .handle(&JsonRpcRequest::new(
                13,
                "resources/read",
                Some(serde_json::json!({"uri": "dream://status"})),
            ))
            .await;
        assert!(read.error.is_none());
        assert!(read.result.as_ref().unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap()
            .contains("dream-agent"));
        let bad = server
            .handle(&JsonRpcRequest::new(
                14,
                "resources/read",
                Some(serde_json::json!({"uri": "dream://nope"})),
            ))
            .await;
        assert!(bad.error.is_some());
    }

    #[tokio::test]
    async fn server_tools_list_respects_mode() {
        let observe = McpServer::empty();
        let list = observe.handle(&JsonRpcRequest::tools_list()).await;
        let tools = list.result.as_ref().unwrap()["tools"].as_array().unwrap();
        assert!(!tools.iter().any(|t| t["name"] == "fs_write"));
        let full =
            McpServer::with_mode(|_, _| async move { Err(anyhow!("none")) }, Mode::Autonomous);
        let list = full.handle(&JsonRpcRequest::tools_list()).await;
        let tools = list.result.as_ref().unwrap()["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["name"] == "fs_write"));
    }

    #[tokio::test]
    async fn server_handles_initialize_list_ping_and_unknown() {
        let server = McpServer::new(|name, _args| {
            let name = name.to_string();
            async move {
                if name == "calculator" {
                    Ok(serde_json::json!("42"))
                } else {
                    Err(anyhow!("unknown tool"))
                }
            }
        });
        let init = server.handle(&JsonRpcRequest::initialize()).await;
        assert!(init.error.is_none());
        assert_eq!(
            init.result.as_ref().unwrap()["serverInfo"]["name"],
            "dream-agent"
        );
        let list = server.handle(&JsonRpcRequest::tools_list()).await;
        assert!(list.error.is_none());
        let ping = server.handle(&JsonRpcRequest::ping()).await;
        assert!(ping.error.is_none());
        let unknown = server
            .handle(&JsonRpcRequest::new(9, "sampling/createMessage", None))
            .await;
        assert_eq!(unknown.error.as_ref().unwrap().code, -32601);
        let call = server
            .handle(&JsonRpcRequest::tools_call(
                "calculator",
                serde_json::json!({"expression": "6*7"}),
            ))
            .await;
        assert!(call.error.is_none());
        let bad_call = server
            .handle(&JsonRpcRequest::tools_call(
                "fs_write",
                serde_json::json!({"path": "x"}),
            ))
            .await;
        assert!(bad_call.error.is_some());
    }

    #[tokio::test]
    async fn registry_server_runs_real_tools_with_permission_checks() {
        let dir = std::env::temp_dir().join(format!(
            "dream-mcp-reg-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        let ws = dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("hello.txt"), "hello world").unwrap();
        let server = McpServer::with_registry(ws.clone(), dir.join("data"), Mode::Observe);
        let call = server
            .handle(&JsonRpcRequest::tools_call(
                "fs_read",
                serde_json::json!({"path": "hello.txt"}),
            ))
            .await;
        assert!(call.error.is_none());
        assert!(call.result.as_ref().unwrap()["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("hello world"));
        // Observe mode refuses a write: the tool is not even listed,
        // and the handler denies it.
        let denied = server
            .handle(&JsonRpcRequest::tools_call(
                "fs_write",
                serde_json::json!({"path": "x.txt", "content": "x"}),
            ))
            .await;
        assert!(denied.error.is_some());
        // Path escape is refused.
        let escape = server
            .handle(&JsonRpcRequest::tools_call(
                "fs_read",
                serde_json::json!({"path": "../secret.txt"}),
            ))
            .await;
        assert!(escape.error.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stdio_server_roundtrip_over_duplex() {
        let server = McpServer::new(|name, _args| {
            let name = name.to_string();
            async move { Ok(serde_json::json!(name)) }
        });
        let (mut client_side, server_side) = tokio::io::duplex(8192);
        let (server_read, server_write) = tokio::io::split(server_side);
        let serve = tokio::spawn(async move {
            server
                .serve_io(BufReader::new(server_read), server_write)
                .await
        });
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // Send initialize + tools/list, then close.
        let mut buf = vec![0u8; 8192];
        client_side
            .write_all(
                serde_json::to_string(&JsonRpcRequest::initialize())
                    .unwrap()
                    .as_bytes(),
            )
            .await
            .unwrap();
        client_side.write_all(b"\n").await.unwrap();
        client_side
            .write_all(
                serde_json::to_string(&JsonRpcRequest::tools_list())
                    .unwrap()
                    .as_bytes(),
            )
            .await
            .unwrap();
        client_side.write_all(b"\n").await.unwrap();
        // A notification gets no response.
        client_side
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        // A malformed line is skipped, not fatal.
        client_side.write_all(b"this is not json\n").await.unwrap();
        client_side.shutdown().await.unwrap();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            client_side.read(&mut buf),
        )
        .await
        .unwrap()
        .unwrap();
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        let responses: Vec<Value> = text
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        // Exactly two responses (initialize + tools/list) — the
        // notification and the malformed line produced none.
        assert_eq!(responses.len(), 2);
        assert_eq!(responses[0]["id"], 1);
        assert_eq!(responses[1]["id"], 2);
        assert!(responses[1]["result"]["tools"].is_array());
        drop(client_side);
        serve.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn sse_client_roundtrip_against_a_test_server() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        // A minimal MCP-over-SSE server: GET /mcp/sse holds a chunked
        // stream open; POST /mcp/messages answers by pushing a
        // `message` event into that stream.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (resp_tx, resp_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let resp_rx = std::sync::Arc::new(tokio::sync::Mutex::new(resp_rx));
        async fn write_chunk(socket: &mut tokio::net::TcpStream, data: &[u8]) {
            use tokio::io::AsyncWriteExt;
            let frame = format!("{:x}\r\n", data.len()).into_bytes();
            socket.write_all(&frame).await.unwrap();
            socket.write_all(data).await.unwrap();
            socket.write_all(b"\r\n").await.unwrap();
            socket.flush().await.unwrap();
        }
        let server = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let tx = resp_tx.clone();
                let resp_rx = resp_rx.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut byte = [0u8; 1];
                    loop {
                        let n = socket.read(&mut byte).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        head.extend_from_slice(&byte);
                        if head.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let head_str = String::from_utf8_lossy(&head).to_string();
                    let first_line = head_str.lines().next().unwrap_or("").to_string();
                    if first_line.starts_with("GET /mcp/sse") {
                        let headers = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n";
                        socket.write_all(headers.as_bytes()).await.unwrap();
                        let endpoint_event =
                            b"event: endpoint\ndata: /mcp/messages?session_id=test1\n\n";
                        write_chunk(&mut socket, endpoint_event).await;
                        loop {
                            let next = {
                                let mut rx = resp_rx.lock().await;
                                rx.recv().await
                            };
                            let Some(resp) = next else { break };
                            let event = format!("event: message\ndata: {}\n\n", resp);
                            write_chunk(&mut socket, event.as_bytes()).await;
                        }
                    } else if first_line.starts_with("POST /mcp/messages") {
                        let len = head_str
                            .lines()
                            .find_map(|l| {
                                l.strip_prefix("Content-Length:")
                                    .or_else(|| l.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        let mut body = vec![0u8; len];
                        socket.read_exact(&mut body).await.unwrap();
                        let req: Value = serde_json::from_slice(&body).unwrap();
                        let id = req["id"].clone();
                        let result = match req["method"].as_str() {
                            Some("initialize") => serde_json::json!({
                                "protocolVersion": PROTOCOL_VERSION,
                                "serverInfo": {"name": "test-sse", "version": "1"},
                            }),
                            Some("tools/list") => serde_json::json!({
                                "tools": [{"name": "calculator", "description": "calc", "inputSchema": {}}],
                            }),
                            Some("tools/call") => serde_json::json!({
                                "content": [{"type": "text", "text": "42"}],
                                "isError": false,
                            }),
                            _ => serde_json::json!({}),
                        };
                        let resp = serde_json::json!({
                            "jsonrpc": "2.0", "id": id, "result": result,
                        })
                        .to_string();
                        let _ = tx.send(resp);
                        socket
                            .write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n")
                            .await
                            .unwrap();
                    }
                });
            }
        });

        let url = format!("http://127.0.0.1:{}/mcp/sse", port);
        let mut client = McpSseClient::connect(&url).await.unwrap();
        let init = client.initialize().await.unwrap();
        assert_eq!(init["serverInfo"]["name"], "test-sse");
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools, vec!["calculator"]);
        let out = client
            .call_tool("calculator", serde_json::json!({"expression": "6*7"}))
            .await
            .unwrap();
        assert!(out["content"][0]["text"].as_str().unwrap().contains("42"));
        drop(client);
        server.abort();
    }

    #[tokio::test]
    async fn stdio_client_talks_to_a_fake_server() {
        // A fake MCP server in python: it answers initialize,
        // tools/list and tools/call with canned results.
        let script = r#"
import sys, json
for line in sys.stdin:
    try:
        req = json.loads(line)
    except Exception:
        continue
    rid = req.get("id")
    if rid is None:
        continue
    m = req.get("method")
    if m == "initialize":
        res = {"protocolVersion": "2025-06-18", "serverInfo": {"name": "fake"}}
    elif m == "tools/list":
        res = {"tools": [{"name": "echo", "description": "echo", "inputSchema": {}}]}
    elif m == "tools/call":
        res = {"content": [{"type": "text", "text": "echo:" + str(req["params"]["arguments"])}], "isError": False}
    else:
        print(json.dumps({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "nope"}}), flush=True)
        continue
    print(json.dumps({"jsonrpc": "2.0", "id": rid, "result": res}), flush=True)
"#;
        let mut client = McpStdioClient::spawn("python3", &["-c".to_string(), script.to_string()])
            .await
            .unwrap();
        let init = client.initialize().await.unwrap();
        assert_eq!(init["serverInfo"]["name"], "fake");
        let tools = client.list_tools().await.unwrap();
        assert_eq!(tools, vec!["echo"]);
        let out = client
            .call_tool("echo", serde_json::json!({"x": 1}))
            .await
            .unwrap();
        assert!(out["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("echo:"));
        client.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn stdio_client_errors_when_server_dies() {
        let mut client = McpStdioClient::spawn("true", &[]).await.unwrap();
        // `true` exits immediately: the next request must fail, not hang.
        let r = client.initialize().await;
        assert!(r.is_err());
        client.shutdown().await.unwrap();
    }
}
