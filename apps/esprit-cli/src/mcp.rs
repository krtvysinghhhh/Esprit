//! Local, read-only MCP tools. The process working directory fixes the workspace.
use serde_json::{json, to_value, Value};
use std::io::{self, BufRead, Read, Write};

const MODERN: &str = "2026-07-28";
const LEGACY: &str = "2025-11-25";
const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const FRAME_LIMIT: usize = 64 * 1024;
const RESULT_LIMIT: usize = 1024 * 1024;

// Action, description, required string argument. Only these actions are callable.
const TOOLS: &[(&str, &str, Option<&str>)] = &[
    ("stats", "Show workspace index statistics.", None),
    ("search", "Search indexed lines literally.", Some("query")),
    (
        "memory_search",
        "Search saved workspace conversations.",
        Some("text"),
    ),
    (
        "context",
        "Retrieve indexed evidence without inference.",
        Some("question"),
    ),
    ("symbols", "List indexed symbols.", None),
    ("definition", "Find a symbol definition.", Some("name")),
    ("references", "Find symbol references.", Some("name")),
    ("graph", "Show workspace dependencies.", None),
    ("outline", "Outline indexed code.", None),
    ("architecture", "Describe workspace architecture.", None),
];

fn tools() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|&(action, description, field)| {
            let mut properties = json!({});
            if let Some(key) = field {
                properties[key] = json!({"type":"string","minLength":1,"maxLength":1024,
                "description":"Nonblank text, at most 1024 UTF-8 bytes."});
            }
            if matches!(action, "search" | "memory_search") {
                properties["limit"] =
                    json!({"type":"integer","minimum":1,"maximum":100,"default":20});
                properties["offset"] =
                    json!({"type":"integer","minimum":0,"maximum":1000000,"default":0});
            }
            json!({"name":format!("esprit_{action}"),"description":description,
            "inputSchema":{"type":"object","properties":properties,
                "required":field.into_iter().collect::<Vec<_>>(),"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}})
        })
        .collect()
}

fn identity() -> Value {
    json!({"name":"esprit","version":env!("CARGO_PKG_VERSION")})
}

fn discovery() -> Value {
    json!({"supportedVersions":[MODERN,LEGACY],"capabilities":{"tools":{}}})
}

fn complete(mut result: Value) -> Value {
    result["resultType"] = json!("complete");
    result["_meta"] = json!({"io.modelcontextprotocol/serverInfo":identity()});
    result
}

pub fn inspect() -> Value {
    let mut info = complete(discovery());
    info["transport"] = json!("stdio");
    info["tools"] = json!(tools());
    info
}

fn execute(action: &str, text: &str, offset: usize, limit: usize) -> anyhow::Result<Value> {
    match action {
        "stats" => crate::stats(),
        "search" => {
            let options = esprit_index::SearchOptions {
                limit,
                offset,
                ..Default::default()
            };
            Ok(to_value(esprit_index::search_lines(text, &options)?)?)
        }
        "memory_search" => Ok(to_value(esprit_memory::search(text, offset, limit)?)?),
        "context" => Ok(to_value(esprit_rag::context(text)?)?),
        "definition" | "references" => crate::structure(action, Some(text)),
        "symbols" | "graph" | "outline" | "architecture" => crate::structure(action, None),
        _ => anyhow::bail!("unknown tool"),
    }
}

type Rpc = Result<Value, Value>;

fn invalid() -> Value {
    json!({"code":-32602,"message":"Invalid params"})
}

fn tool_error(message: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":message}]})
}

fn call(params: &Value, modern: bool) -> Rpc {
    let name = params["name"].as_str().ok_or_else(invalid)?;
    let &(action, _, field) = TOOLS
        .iter()
        .find(|t| Some(t.0) == name.strip_prefix("esprit_"))
        .ok_or_else(|| json!({"code":-32602,"message":"Unknown tool"}))?;
    let empty = json!({});
    let args = params
        .get("arguments")
        .unwrap_or(&empty)
        .as_object()
        .ok_or_else(invalid)?;
    let paged = matches!(action, "search" | "memory_search");
    if args
        .keys()
        .any(|k| Some(k.as_str()) != field && !(paged && matches!(k.as_str(), "offset" | "limit")))
    {
        return Ok(tool_error("Unexpected argument. Check tools/list."));
    }
    let text = if let Some(key) = field {
        let Some(s) = args
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && s.len() <= 1024 && !s.contains('\0'))
        else {
            return Ok(tool_error(
                "Expected nonblank text of at most 1024 bytes. Check tools/list.",
            ));
        };
        s
    } else {
        ""
    };
    let number = |key: &str, default| args.get(key).map_or(Some(default), Value::as_u64);
    let (Some(limit @ 1..=100), Some(offset @ 0..=1_000_000)) =
        (number("limit", 20), number("offset", 0))
    else {
        return Ok(tool_error(
            "Expected integer limit 1–100 and offset 0–1000000.",
        ));
    };
    let Ok(data) = execute(action, text, offset as usize, limit as usize) else {
        // Backend errors may contain local paths and private data.
        return Ok(tool_error(
            "Workspace query failed. Check the workspace and its index.",
        ));
    };
    let text = data.to_string();
    if text.len() > RESULT_LIMIT {
        return Ok(tool_error("Result exceeds 1 MiB. Narrow the query."));
    }
    let mut result = json!({"isError":false,"content":[{"type":"text","text":text}]});
    // Legacy structured content is restricted to objects.
    if modern || data.is_object() {
        result["structuredContent"] = data;
    }
    Ok(result)
}

fn dispatch(method: &str, params: &Value, legacy: &mut bool) -> Rpc {
    let meta = &params["_meta"];
    if params.get("_meta").is_some() && !meta.is_object() {
        return Err(invalid());
    }
    if method == "initialize" && meta.get(VERSION).is_none() {
        if *legacy
            || !params["protocolVersion"].is_string()
            || !params["capabilities"].is_object()
            || !params["clientInfo"]["name"].is_string()
            || !params["clientInfo"]["version"].is_string()
        {
            return Err(invalid());
        }
        *legacy = true;
        return Ok(
            json!({"protocolVersion":LEGACY,"capabilities":{"tools":{}},"serverInfo":identity()}),
        );
    }
    let modern = !*legacy || meta.get(VERSION).is_some() || meta.get(CAPS).is_some();
    if modern {
        let requested = meta[VERSION].as_str().ok_or_else(invalid)?;
        if !meta[CAPS].is_object() {
            return Err(invalid());
        }
        if requested != MODERN {
            return Err(
                json!({"code":-32022,"message":"Unsupported protocol version",
                "data":{"supported":[MODERN,LEGACY],"requested":requested}}),
            );
        }
    }
    let result = match method {
        "server/discover" if modern => discovery(),
        "ping" => json!({}),
        "tools/list" if params.get("cursor").is_none() => json!({"tools":tools()}),
        "tools/list" => return Err(invalid()),
        "tools/call" => call(params, modern)?,
        _ => return Err(json!({"code":-32601,"message":"Method not found"})),
    };
    Ok(if modern { complete(result) } else { result })
}

fn response(frame: &[u8], legacy: &mut bool) -> Option<Value> {
    let Ok(message) = serde_json::from_slice::<Value>(frame) else {
        return Some(json!({"jsonrpc":"2.0","error":{"code":-32700,"message":"Parse error"}}));
    };
    let id = message.get("id");
    let method = message["method"].as_str();
    let valid_id = id.filter(|v| v.is_string() || v.is_i64() || v.is_u64());
    if message["jsonrpc"] != "2.0" || method.is_none() || id != valid_id {
        let mut error =
            json!({"jsonrpc":"2.0","error":{"code":-32600,"message":"Invalid Request"}});
        if let Some(value) = valid_id {
            error["id"] = value.clone();
        }
        return Some(error);
    }
    let id = id?; // Notifications never invoke tools or receive replies.
    let empty = json!({});
    let params = message.get("params").unwrap_or(&empty);
    let result = if params.is_object() {
        dispatch(method?, params, legacy)
    } else {
        Err(invalid())
    };
    Some(match result {
        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
        Err(error) => json!({"jsonrpc":"2.0","id":id,"error":error}),
    })
}

pub fn serve() -> anyhow::Result<()> {
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut legacy = false;
    let mut frame = Vec::new();
    loop {
        frame.clear();
        let n = (&mut input)
            .take(FRAME_LIMIT as u64 + 1)
            .read_until(b'\n', &mut frame)?;
        if n == 0 {
            return Ok(());
        }
        if n > FRAME_LIMIT {
            // Drain the remainder without allocating or treating the suffix as another request.
            if !frame.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            frame.clear();
        }
        if let Some(reply) = response(&frame, &mut legacy) {
            serde_json::to_writer(&mut output, &reply)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}
