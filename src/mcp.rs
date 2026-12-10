//! A Model Context Protocol server on standard input and output, giving a Claude session the desk's tools.
//!
//! The protocol's stdio transport is one JSON-RPC message per line. Only the four requests a
//! tool server needs are handled, so no protocol library or async runtime is pulled in.

use std::io::{BufRead, Write};

use anyhow::Result;
use serde_json::{json, Value};

use crate::store::Store;
use crate::tools;

/// The protocol revision answered when the client names none.
const PROTOCOL: &str = "2025-06-18";

const INSTRUCTIONS: &str = "bantou is the user's desk for pull requests. You are their monitor: a middleman who shows \
them clearly what needs them and carries their words to the sessions that own the work. \
You never write code and never fix a pull request yourself. \
Run `bantou wait` in the background; when it returns, call get_changes and act on what it lists. \
Anything that needs the user goes into their inbox with add_item, never only into the chat. \
When the user answers an open item in the chat, record their own words with answer_item. \
When they say 'this' or 'it', call get_focus.";

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers one message; a notification gets no answer.
pub fn handle(store: &mut Store, session: &str, message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let params = message.get("params").cloned().unwrap_or(json!({}));
    Some(match message.get("method").and_then(Value::as_str) {
        Some("initialize") => reply(
            id,
            json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "bantou", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            }),
        ),
        Some("ping") => reply(id, json!({})),
        Some("tools/list") => {
            let listed: Vec<Value> = tools::tools()
                .into_iter()
                .map(|tool| json!({ "name": tool.name, "description": tool.description, "inputSchema": tool.schema }))
                .collect();
            reply(id, json!({ "tools": listed }))
        }
        Some("tools/call") => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
            let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
            // A failed tool is a result the model reads, not a protocol error.
            let (text, is_error) = match tools::call(store, session, name, &arguments) {
                Ok(value) => (serde_json::to_string_pretty(&value).unwrap_or_default(), false),
                Err(error) => (format!("{error:#}"), true),
            };
            reply(id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        Some(method) => failure(id, -32601, &format!("method `{method}` is not supported")),
        None => failure(id, -32600, "the message has no method"),
    })
}

/// Serves until standard input closes.
pub fn serve(store: &mut Store, session: &str) -> Result<()> {
    let mut output = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(store, session, &message),
            Err(error) => Some(failure(&Value::Null, -32700, &format!("not JSON: {error}"))),
        };
        if let Some(answer) = answer {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn ask(store: &mut Store, message: Value) -> Value {
        handle(store, "monitor", &message).unwrap()
    }

    #[test]
    fn a_session_can_initialize_list_and_call() {
        let mut store = sample_store();
        let hello = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }));
        assert_eq!(hello["result"]["protocolVersion"], "2024-11-05");
        assert!(hello["result"]["instructions"].as_str().unwrap().contains("never write code"));
        assert!(handle(&mut store, "monitor", &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).is_none());
        let listed = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
        assert!(listed["result"]["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "get_overview"));
        let called = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "get_overview", "arguments": {} } }));
        assert_eq!(called["result"]["isError"], false);
        assert!(called["result"]["content"][0]["text"].as_str().unwrap().contains("chain"));
    }

    #[test]
    fn a_failing_tool_is_a_readable_result_and_an_unknown_method_an_error() {
        let mut store = sample_store();
        let called = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "get_pr", "arguments": { "pr": "nope" } } }));
        assert_eq!(called["result"]["isError"], true);
        assert!(called["result"]["content"][0]["text"].as_str().unwrap().contains("owner/name#number"));
        let unknown = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }));
        assert_eq!(unknown["error"]["code"], -32601);
    }
}
