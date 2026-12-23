//! `avatar-mcp` — a tiny, domain-agnostic Model Context Protocol (MCP) server over stdio.
//!
//! MCP lets an agent host discover and call tools by name with typed JSON arguments, instead of
//! shelling out to a CLI and parsing free-form stdout. This crate is the **protocol half only** — it
//! knows nothing about avatars. It speaks JSON-RPC 2.0 over newline-delimited stdio and dispatches
//! `tools/call` to a registry of [`Tool`]s the caller supplies. The avatar tools themselves are wired
//! in by the cli (`avatar mcp serve`), mirroring the way [`avatar-osc`](../avatar_osc/index.html)
//! keeps a pure `codec` apart from its thin UDP transport.
//!
//! The dispatch core — [`Session::handle`] — does no I/O, so it is exhaustively unit-testable;
//! [`Server::serve_stdio`] is the thin loop that reads stdin lines, feeds each to it, and writes the
//! response to stdout. Diagnostics must go to **stderr** (stdout is the protocol channel).
//!
//! ## Specification
//!
//! Implements MCP revision **2026-07-28** ([versioning], [stdio], [tools]), in which there is no
//! handshake: every request names its protocol version and client capabilities in `params._meta`,
//! and `server/discover` lists what the server supports. As that revision's *dual-era* server, it
//! also serves clients that open with the older `initialize` handshake ([`LEGACY_VERSIONS`]), for the
//! rest of the connection. Those get the `ping` method, and in revision 2025-03-26 only, JSON-RPC
//! batches; elsewhere a JSON array is an invalid request. `subscriptions/listen` is not implemented:
//! the tool list never changes, and the `tools` capability says so.
//!
//! [versioning]: https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning
//! [stdio]: https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/stdio
//! [tools]: https://modelcontextprotocol.io/specification/2026-07-28/server/tools
//!
//! ## Errors are two-layered, on purpose
//!
//! A *protocol* error (malformed JSON, unknown method, unknown tool) comes back as a JSON-RPC `error`
//! object. A *tool* failure (arguments that do not match the tool's schema, or a handler returning
//! `Err` or panicking) instead comes back as a successful `tools/call` result with `isError: true` and the error
//! text as content — because that text is meant for the **model** to read and act on, not for the
//! transport to choke on. Handlers return [`anyhow::Result`], and the server renders the failure with
//! the full `{:#}` context chain, so a handler that attaches actionable context (`"describing foo.fbx:
//! path does not exist: …"`) surfaces all of it to the agent.

use std::io::{BufRead, ErrorKind, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// The MCP revision this server implements.
pub const PROTOCOL_VERSION: &str = "2026-07-28";

/// The `initialize`-based revisions also served, newest first. They share one wire format for the
/// tools subset, except that only [`BATCH_VERSION`] has JSON-RPC batches.
pub const LEGACY_VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const BATCH_VERSION: &str = "2025-03-26";

// The reserved `_meta` keys.
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// How long a client may cache the tool list and `server/discover`. Both are fixed for the life of
/// the process, but a host may restart it as a newer build.
const CACHE_TTL_MS: u64 = 3_600_000;

// JSON-RPC 2.0 reserved error codes (see https://www.jsonrpc.org/specification#error_object).
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
/// MCP's own `UnsupportedProtocolVersionError`.
const UNSUPPORTED_VERSION: i64 = -32022;

/// A tool handler: given the call's `arguments` object, produce the textual result, or an error whose
/// context chain is shown to the model. Must be `Send + Sync` so a `Server` can be shared.
pub type ToolFn = Box<dyn Fn(&Value) -> Result<String> + Send + Sync>;

/// One callable tool: a name, a human/agent-readable description, a JSON Schema for its arguments
/// (published verbatim in `tools/list`, and enforced before the handler runs), and the handler.
pub struct Tool {
    /// Unique tool name the host calls by (`tools/call` `name`).
    pub name: String,
    /// What the tool does — shown to the agent when it chooses a tool.
    pub description: String,
    /// JSON Schema for the `arguments` object. The server enforces `type`, `properties`, `required`,
    /// `items` and `additionalProperties: false`; anything else is up to the handler.
    pub input_schema: Value,
    handler: ToolFn,
}

impl Tool {
    /// Define a tool. `input_schema` should be a JSON Schema `object` describing the arguments.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        handler: ToolFn,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            handler,
        }
    }
}

/// An MCP server: server identity plus a registry of [`Tool`]s. Build it with [`Server::new`] +
/// [`Server::tool`], unit-test it through [`Session::handle`], and run it with [`Server::serve_stdio`].
pub struct Server {
    name: String,
    version: String,
    tools: Vec<Tool>,
}

impl Server {
    /// Create a server that identifies itself by the given name/version.
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
            tools: Vec::new(),
        }
    }

    /// Register a tool (builder style).
    pub fn tool(mut self, tool: Tool) -> Self {
        self.tools.push(tool);
        self
    }

    /// The registered tools, in registration order.
    pub fn tools(&self) -> &[Tool] {
        &self.tools
    }

    /// Begin a connection with one client.
    pub fn session(&self) -> Session<'_> {
        Session {
            server: self,
            legacy: None,
        }
    }

    /// Serve one client over stdio until stdin reaches EOF or the client closes stdout. Reads
    /// newline-delimited JSON-RPC from stdin, writes newline-delimited responses to stdout (flushing
    /// each), and never writes diagnostics to stdout.
    pub fn serve_stdio(&self) -> Result<()> {
        self.serve(std::io::stdin().lock(), std::io::stdout().lock())
    }

    /// Serve one client over any byte stream. A line that is not valid JSON (or not UTF-8) yields a
    /// parse error and the connection goes on; a blank line is skipped.
    pub fn serve(&self, mut input: impl BufRead, mut out: impl Write) -> Result<()> {
        let mut session = self.session();
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = input
                .read_until(b'\n', &mut line)
                .context("reading a message")?;
            if n == 0 {
                return Ok(());
            }
            if line.trim_ascii().is_empty() {
                continue;
            }
            let response = match serde_json::from_slice::<Value>(&line) {
                Ok(msg) => session.handle(&msg),
                Err(e) => Some(error(
                    None,
                    PARSE_ERROR,
                    &format!("message was not valid JSON: {e}"),
                )),
            };
            let Some(response) = response else { continue };
            let mut bytes = serde_json::to_vec(&response).context("serializing response")?;
            bytes.push(b'\n');
            match out.write_all(&bytes).and_then(|()| out.flush()) {
                Ok(()) => {}
                // The client hung up; that ends the connection like EOF does.
                Err(e) if e.kind() == ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => return Err(e).context("writing a response"),
            }
        }
    }

    fn info(&self) -> Value {
        json!({ "name": self.name, "version": self.version })
    }

    fn tool_list(&self) -> Value {
        self.tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.input_schema,
                })
            })
            .collect()
    }

    fn call_tool(&self, params: &Value) -> Result<Value, RpcError> {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return Err(RpcError::params("`tools/call` requires a string `name`"));
        };
        let no_args = json!({});
        // Some hosts send `null` for what they leave out.
        let args = params
            .get("arguments")
            .filter(|a| !a.is_null())
            .unwrap_or(&no_args);
        if !args.is_object() {
            return Err(RpcError::params("`arguments` must be an object"));
        }
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return Err(RpcError::params(&format!("Unknown tool: {name}")));
        };

        let required = tool.input_schema["required"].as_array();
        let is_required = |name: &str| required.is_some_and(|r| r.iter().any(|n| n == name));
        let mut args = args.clone();
        if let Some(fields) = args.as_object_mut() {
            fields.retain(|name, value| !value.is_null() || is_required(name));
        }
        let args = &args;

        let mut problems = Vec::new();
        check_schema(args, &tool.input_schema, "", &mut problems);
        let outcome = if problems.is_empty() {
            // `{:#}` renders the whole anyhow context chain — this is where a handler's actionable
            // context (path that was wrong, what was expected) reaches the agent.
            // A panic (its message goes to stderr as usual) must not take the connection down.
            // Handlers are `Fn` over shared state, so there is no half-updated state to see.
            match catch_unwind(AssertUnwindSafe(|| (tool.handler)(args))) {
                Ok(outcome) => outcome.map_err(|e| format!("{e:#}")),
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("unknown panic");
                    Err(format!("internal error in `{name}`: {message}"))
                }
            }
        } else {
            Err(format!(
                "invalid arguments for `{name}`: {}",
                problems.join("; ")
            ))
        };
        let is_error = outcome.is_err();
        let text = outcome.unwrap_or_else(|e| e);
        Ok(json!({
            "content": [ { "type": "text", "text": text } ],
            "isError": is_error,
        }))
    }
}

/// One client connection. The current protocol is stateless; the only thing remembered is whether
/// the client opened with the older `initialize` handshake.
pub struct Session<'a> {
    server: &'a Server,
    /// The revision `initialize` settled on, if it was called.
    legacy: Option<&'static str>,
}

/// How a request is served.
enum Era {
    /// By the current revision: the request carries its own metadata.
    Modern,
    /// By the revision an earlier `initialize` settled on.
    Legacy,
}

/// A JSON-RPC protocol error, before it is tied to a request.
struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    fn new(code: i64, message: &str) -> Self {
        Self {
            code,
            message: message.to_string(),
            data: None,
        }
    }

    fn params(message: &str) -> Self {
        Self::new(INVALID_PARAMS, message)
    }
}

impl Session<'_> {
    /// Dispatch one parsed JSON-RPC message. Returns `Some(response)` for a request (a message with
    /// an `id`) or an unusable message, and `None` for a notification (no `id` — these get no reply,
    /// per JSON-RPC). No I/O, so every dispatch path is testable by passing a `Value`.
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let Some(batch) = msg.as_array() else {
            return self.handle_one(msg);
        };
        if self.legacy != Some(BATCH_VERSION) {
            return Some(error(
                None,
                INVALID_REQUEST,
                "JSON-RPC batches are not part of this protocol revision; send one message per line",
            ));
        }
        if batch.is_empty() {
            return Some(error(None, INVALID_REQUEST, "empty batch"));
        }
        let replies: Vec<Value> = batch.iter().filter_map(|m| self.handle_one(m)).collect();
        (!replies.is_empty()).then_some(Value::Array(replies))
    }

    fn handle_one(&mut self, msg: &Value) -> Option<Value> {
        let invalid = |id, message| Some(error(id, INVALID_REQUEST, message));
        let Some(fields) = msg.as_object() else {
            return invalid(None, "a message must be a JSON object");
        };
        let id = fields.get("id");
        if id.is_some_and(|id| !(id.is_string() || id.as_f64().is_some_and(|n| n.fract() == 0.0))) {
            return invalid(None, "`id` must be a string or an integer");
        }
        let Some(method) = fields.get("method") else {
            // A response. We never send requests, so there is nothing it could answer.
            if fields.contains_key("result") || fields.contains_key("error") {
                return None;
            }
            return invalid(id, "request is missing a string `method`");
        };
        let Some(method) = method.as_str() else {
            return invalid(id, "request is missing a string `method`");
        };
        // No `id` ⇒ notification ⇒ no response is ever sent, and none we get needs acting on.
        let id = id?;
        if fields.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return invalid(Some(id), "`jsonrpc` must be \"2.0\"");
        }
        let params = fields.get("params").unwrap_or(&Value::Null);

        Some(match self.dispatch(method, params) {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(e) => {
                let mut response = error(Some(id), e.code, &e.message);
                if let Some(data) = e.data {
                    response["error"]["data"] = data;
                }
                response
            }
        })
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value, RpcError> {
        if !(params.is_object() || params.is_null()) {
            return Err(RpcError::params("`params` must be an object"));
        }
        if method == "initialize" {
            return self.initialize(params);
        }
        // The older revisions allow a ping even before `initialize`.
        if method == "ping" && !has_metadata(params) {
            return Ok(json!({}));
        }
        let known = matches!(method, "tools/list" | "tools/call" | "server/discover");
        let era = match self.era(params) {
            Ok(era) => era,
            // Missing metadata is not what is wrong with a method nobody has.
            Err(e) if known || e.code == UNSUPPORTED_VERSION => return Err(e),
            Err(_) => return Err(unknown_method(method)),
        };
        let mut result = match (method, &era) {
            ("tools/list", _) => json!({ "tools": self.server.tool_list() }),
            ("tools/call", _) => self.server.call_tool(params)?,
            ("server/discover", Era::Modern) => json!({
                "supportedVersions": [PROTOCOL_VERSION],
                "capabilities": capabilities(),
            }),
            _ => return Err(unknown_method(method)),
        };
        if matches!(era, Era::Modern) {
            result["resultType"] = json!("complete");
            result["_meta"] = json!({ META_SERVER_INFO: self.server.info() });
            if method != "tools/call" {
                result["ttlMs"] = json!(CACHE_TTL_MS);
                result["cacheScope"] = json!("public");
            }
        }
        Ok(result)
    }

    /// The handshake of the older revisions: agree on the client's version if we speak it, otherwise
    /// offer our newest and leave the choice to the client.
    fn initialize(&mut self, params: &Value) -> Result<Value, RpcError> {
        let Some(requested) = params.get("protocolVersion").and_then(Value::as_str) else {
            return Err(RpcError::params(
                "`initialize` requires a string `protocolVersion`",
            ));
        };
        let version = LEGACY_VERSIONS
            .into_iter()
            .find(|v| *v == requested)
            .unwrap_or(LEGACY_VERSIONS[0]);
        self.legacy = Some(version);
        Ok(json!({
            "protocolVersion": version,
            "capabilities": capabilities(),
            "serverInfo": self.server.info(),
        }))
    }

    /// Decide which revision a request is served by, rejecting one that does not say.
    fn era(&self, params: &Value) -> Result<Era, RpcError> {
        if !has_metadata(params) {
            return if self.legacy.is_some() {
                Ok(Era::Legacy)
            } else {
                Err(RpcError::params(&format!(
                    "request must carry `{META_VERSION}` and `{META_CAPABILITIES}` in \
                     `params._meta` (or follow an `initialize` handshake)"
                )))
            };
        }
        let meta = &params["_meta"];
        let Some(version) = meta[META_VERSION].as_str() else {
            return Err(RpcError::params(&format!(
                "`params._meta` must carry a string `{META_VERSION}`"
            )));
        };
        if version != PROTOCOL_VERSION {
            let mut e = RpcError::new(UNSUPPORTED_VERSION, "Unsupported protocol version");
            e.data = Some(json!({ "supported": [PROTOCOL_VERSION], "requested": version }));
            return Err(e);
        }
        if !meta[META_CAPABILITIES].is_object() {
            return Err(RpcError::params(&format!(
                "`params._meta` must carry an object `{META_CAPABILITIES}`"
            )));
        }
        Ok(Era::Modern)
    }
}

/// Whether a request carries the current revision's per-request metadata (complete or not).
fn has_metadata(params: &Value) -> bool {
    let meta = &params["_meta"];
    [META_VERSION, META_CAPABILITIES]
        .iter()
        .any(|key| meta.get(key).is_some())
}

fn capabilities() -> Value {
    json!({ "tools": { "listChanged": false } })
}

fn unknown_method(method: &str) -> RpcError {
    RpcError::new(METHOD_NOT_FOUND, &format!("unknown method `{method}`"))
}

/// A JSON-RPC *protocol* error response. `id` is left out when the request's could not be read (MCP
/// does not allow the `null` that plain JSON-RPC uses there).
fn error(id: Option<&Value>, code: i64, message: &str) -> Value {
    let mut response = json!({
        "jsonrpc": "2.0",
        "error": { "code": code, "message": message },
    });
    if let Some(id) = id {
        response["id"] = id.clone();
    }
    response
}

/// Check `value` against the JSON Schema keywords listed on [`Tool::input_schema`], describing each
/// mismatch. `at` is the argument path so far, empty at the root.
fn check_schema(value: &Value, schema: &Value, at: &str, problems: &mut Vec<String>) {
    let label = if at.is_empty() { "arguments" } else { at };
    if let Some(expected) = schema["type"].as_str() {
        let ok = match expected {
            "object" => value.is_object(),
            "array" => value.is_array(),
            "string" => value.is_string(),
            "boolean" => value.is_boolean(),
            "number" => value.is_number(),
            // JSON Schema counts 1.0 as an integer.
            "integer" => value.as_f64().is_some_and(|n| n.fract() == 0.0),
            "null" => value.is_null(),
            _ => true,
        };
        if !ok {
            problems.push(format!("`{label}` must be of type {expected}, got {value}"));
            return;
        }
    }
    if let Some(object) = value.as_object() {
        for name in schema["required"].as_array().into_iter().flatten() {
            if let Some(name) = name.as_str()
                && !object.contains_key(name)
            {
                problems.push(format!("missing required argument `{}`", join(at, name)));
            }
        }
        for (name, member) in object {
            let path = join(at, name);
            match schema["properties"].get(name) {
                Some(schema) => check_schema(member, schema, &path, problems),
                None if schema["additionalProperties"] == false => {
                    let known: Vec<&str> = schema["properties"]
                        .as_object()
                        .into_iter()
                        .flat_map(|p| p.keys().map(String::as_str))
                        .collect();
                    problems.push(format!(
                        "unknown argument `{path}` (accepted: {})",
                        known.join(", ")
                    ));
                }
                None => {}
            }
        }
    }
    if let Some(items) = value.as_array()
        && schema["items"].is_object()
    {
        for (i, item) in items.iter().enumerate() {
            check_schema(item, &schema["items"], &format!("{label}[{i}]"), problems);
        }
    }
}

fn join(at: &str, name: &str) -> String {
    if at.is_empty() {
        name.to_string()
    } else {
        format!("{at}.{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A server with one tool that echoes its `text` argument and one that always fails with a
    /// context-rich error (to exercise the `isError` path and chain rendering).
    fn test_server() -> Server {
        Server::new("test", "9.9.9")
            .tool(Tool::new(
                "echo",
                "echo the text argument back",
                json!({
                    "type": "object",
                    "properties": {
                        "text": {"type": "string"},
                        "loud": {"type": "boolean"},
                        "tags": {"type": "array", "items": {"type": "string"}},
                    },
                    "required": ["text"],
                    "additionalProperties": false,
                }),
                Box::new(|args| Ok(args["text"].as_str().unwrap_or("").to_string())),
            ))
            .tool(Tool::new(
                "boom",
                "always fails",
                json!({"type": "object"}),
                Box::new(|_| Err(anyhow::anyhow!("inner cause").context("outer"))),
            ))
    }

    /// A request in the current revision, metadata included.
    fn req(id: i64, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({ META_VERSION: PROTOCOL_VERSION, META_CAPABILITIES: {} });
        legacy_req(id, method, params)
    }

    fn legacy_req(id: i64, method: &str, params: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
    }

    /// The response to `msg` as the first message of a connection.
    fn ask(msg: &Value) -> Value {
        test_server()
            .session()
            .handle(msg)
            .expect("request gets a response")
    }

    #[test]
    fn null_stands_for_an_argument_left_out() {
        let reply = call("echo", json!({"text": "hi", "loud": null, "tags": null}));
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        // Not for one that is required.
        let reply = call("echo", json!({"text": null}));
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let reply = call("echo", Value::Null);
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("missing required argument `text`"), "{text}");
    }

    fn call(name: &str, arguments: Value) -> Value {
        ask(&req(
            1,
            "tools/call",
            json!({"name": name, "arguments": arguments}),
        ))
    }

    /// Feed raw bytes through the stream loop and parse the response lines.
    fn serve(input: &[u8]) -> Vec<Value> {
        let mut out = Vec::new();
        test_server().serve(input, &mut out).unwrap();
        out.split(|&b| b == b'\n')
            .filter(|l| !l.is_empty())
            .map(|l| serde_json::from_slice(l).unwrap())
            .collect()
    }

    #[test]
    fn discover_reports_versions_capabilities_and_identity() {
        let result = &ask(&req(1, "server/discover", json!({})))["result"];
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["supportedVersions"], json!([PROTOCOL_VERSION]));
        assert!(result["capabilities"]["tools"].is_object());
        assert_eq!(result["_meta"][META_SERVER_INFO]["name"], "test");
        assert!(result["ttlMs"].is_u64() && result["cacheScope"].is_string());
    }

    #[test]
    fn unsupported_request_version_is_rejected_with_the_supported_ones() {
        for method in ["tools/list", "server/discover", "something/new"] {
            let mut msg = req(1, method, json!({}));
            msg["params"]["_meta"][META_VERSION] = json!("1900-01-01");
            let error = &ask(&msg)["error"];
            assert_eq!(error["code"], UNSUPPORTED_VERSION, "{method}");
            assert_eq!(error["data"]["supported"], json!([PROTOCOL_VERSION]));
            assert_eq!(error["data"]["requested"], "1900-01-01");
        }
    }

    #[test]
    fn request_without_required_metadata_is_invalid_params() {
        let bare = legacy_req(1, "tools/list", json!({}));
        assert_eq!(ask(&bare)["error"]["code"], INVALID_PARAMS);
        let mut partial = req(1, "tools/list", json!({}));
        partial["params"]["_meta"]
            .as_object_mut()
            .unwrap()
            .remove(META_CAPABILITIES);
        assert_eq!(ask(&partial)["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn initialize_agrees_only_to_versions_it_speaks() {
        for (requested, agreed) in [
            ("2025-06-18", "2025-06-18"),
            ("2024-11-05", "2024-11-05"),
            ("1999-01-01", "2025-11-25"),
            // Has no handshake, so `initialize` cannot select it.
            (PROTOCOL_VERSION, "2025-11-25"),
        ] {
            let params = json!({"protocolVersion": requested});
            let resp = ask(&legacy_req(1, "initialize", params));
            assert_eq!(resp["result"]["protocolVersion"], agreed, "{requested}");
            assert_eq!(resp["result"]["serverInfo"]["version"], "9.9.9");
        }
        let resp = ask(&legacy_req(1, "initialize", json!({})));
        assert_eq!(resp["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn initialized_connection_needs_no_metadata() {
        let server = test_server();
        let mut s = server.session();
        let init = json!({"protocolVersion": "2025-11-25"});
        s.handle(&legacy_req(1, "initialize", init)).unwrap();
        let list = s.handle(&legacy_req(2, "tools/list", json!({}))).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 2);
        assert!(list["result"].get("resultType").is_none());
        // A request that does carry metadata is still served by the current revision.
        let list = s.handle(&req(3, "tools/list", json!({}))).unwrap();
        assert_eq!(list["result"]["resultType"], "complete");
    }

    #[test]
    fn ping_belongs_to_the_older_revisions() {
        let resp = ask(&legacy_req(7, "ping", json!({})));
        assert_eq!(resp["result"], json!({}));
        let resp = ask(&req(7, "ping", json!({})));
        assert_eq!(resp["error"]["code"], METHOD_NOT_FOUND);
    }

    #[test]
    fn tools_list_publishes_names_and_schemas() {
        let result = &ask(&req(2, "tools/list", json!({})))["result"];
        let tools = result["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0]["name"], "echo");
        assert_eq!(tools[0]["inputSchema"]["type"], "object");
        assert!(result["ttlMs"].is_u64() && result["cacheScope"].is_string());
    }

    #[test]
    fn tools_call_success_returns_text_content() {
        let resp = call("echo", json!({"text": "hi"}));
        let result = &resp["result"];
        assert_eq!(result["isError"], false);
        assert_eq!(result["resultType"], "complete");
        assert_eq!(result["content"][0]["type"], "text");
        assert_eq!(result["content"][0]["text"], "hi");
    }

    #[test]
    fn tools_call_failure_is_iserror_with_chain() {
        let resp = call("boom", json!({}));
        // A tool failure is a *successful* JSON-RPC response carrying isError, not a protocol error.
        assert!(resp.get("error").is_none());
        assert_eq!(resp["result"]["isError"], true);
        assert_eq!(resp["result"]["content"][0]["text"], "outer: inner cause");
    }

    /// A handler bug costs that one call, not the connection.
    #[test]
    fn panicking_tool_is_iserror() {
        let server = Server::new("test", "1").tool(Tool::new(
            "bug",
            "panics",
            json!({"type": "object"}),
            Box::new(|_| panic!("index {} out of range", 5)),
        ));
        let mut session = server.session();
        let reply = session.handle(&req(1, "tools/call", json!({"name": "bug"})));
        let result = &reply.unwrap()["result"];
        assert_eq!(result["isError"], true);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("index 5 out of range"), "{text}");
        assert!(session.handle(&req(2, "tools/list", json!({}))).is_some());
    }

    #[test]
    fn mistyped_arguments_are_reported_to_the_model() {
        for (arguments, expected) in [
            (json!({"text": 5}), "`text` must be of type string, got 5"),
            (json!({}), "missing required argument `text`"),
            (json!({"text": "a", "lud": true}), "unknown argument `lud`"),
            (json!({"text": "a", "loud": "yes"}), "`loud` must be"),
            (json!({"text": "a", "tags": ["x", 1]}), "`tags[1]` must be"),
        ] {
            let resp = call("echo", arguments);
            assert_eq!(resp["result"]["isError"], true, "{expected}");
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains(expected), "wanted {expected}, got: {text}");
        }
        // Not an object at all is a malformed request, not a wrong argument.
        assert_eq!(call("echo", json!([]))["error"]["code"], INVALID_PARAMS);
    }

    #[test]
    fn unknown_tool_is_invalid_params() {
        let resp = call("nope", json!({}));
        assert_eq!(resp["error"]["code"], INVALID_PARAMS);
        assert_eq!(resp["error"]["message"], "Unknown tool: nope");
    }

    #[test]
    fn unknown_method_is_protocol_error() {
        for msg in [
            req(6, "frobnicate", json!({})),
            legacy_req(6, "frobnicate", json!({})),
        ] {
            assert_eq!(ask(&msg)["error"]["code"], METHOD_NOT_FOUND);
        }
    }

    #[test]
    fn notifications_and_responses_get_no_reply() {
        let server = test_server();
        for msg in [
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 1, "result": {}}),
        ] {
            assert!(server.session().handle(&msg).is_none(), "{msg}");
        }
    }

    #[test]
    fn unusable_messages_are_invalid_requests() {
        for (msg, id) in [
            (json!({"jsonrpc": "2.0", "id": 8}), Some(json!(8))),
            (json!({"id": 8, "method": "ping"}), Some(json!(8))),
            (
                json!({"jsonrpc": "2.0", "id": null, "method": "ping"}),
                None,
            ),
            (json!("hello"), None),
            (json!([req(1, "tools/list", json!({}))]), None),
        ] {
            let resp = ask(&msg);
            assert_eq!(resp["error"]["code"], INVALID_REQUEST, "{msg}");
            assert_eq!(resp.get("id"), id.as_ref(), "{msg}");
        }
    }

    #[test]
    fn batches_work_in_the_one_revision_that_has_them() {
        let server = test_server();
        let mut s = server.session();
        let init = json!({"protocolVersion": BATCH_VERSION});
        s.handle(&legacy_req(1, "initialize", init)).unwrap();
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        let batch = json!([legacy_req(2, "ping", json!({})), note, 5]);
        let replies = s.handle(&batch).unwrap();
        assert_eq!(replies.as_array().unwrap().len(), 2);
        assert_eq!(replies[0]["id"], 2);
        assert_eq!(replies[1]["error"]["code"], INVALID_REQUEST);
        assert!(s.handle(&json!([note])).is_none());
        assert_eq!(
            s.handle(&json!([])).unwrap()["error"]["code"],
            INVALID_REQUEST
        );
    }

    #[test]
    fn bad_bytes_do_not_end_the_connection() {
        let mut input = b"{\"id\": \"\xff\"}\n\nnot json\n".to_vec();
        input.extend(req(9, "tools/list", json!({})).to_string().bytes());
        let replies = serve(&input);
        assert_eq!(replies.len(), 3);
        for bad in &replies[..2] {
            assert_eq!(bad["error"]["code"], PARSE_ERROR);
            assert!(bad.get("id").is_none());
        }
        assert_eq!(replies[2]["id"], 9);
    }

    #[test]
    fn client_hanging_up_is_a_clean_end_but_other_write_errors_are_not() {
        struct Fails(ErrorKind);
        impl Write for Fails {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let server = test_server();
        assert!(
            server
                .serve(&b"x\n"[..], Fails(ErrorKind::BrokenPipe))
                .is_ok()
        );
        assert!(
            server
                .serve(&b"x\n"[..], Fails(ErrorKind::StorageFull))
                .is_err()
        );
    }
}
