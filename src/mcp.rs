//! A Model Context Protocol server on standard input and output, giving the monitor the desk's tools.
//!
//! The protocol's stdio transport is one JSON-RPC message per line. Only the four requests a
//! tool server needs are handled, so no protocol library or async runtime is pulled in.

use std::io::{BufRead, Write};

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::Config;
use crate::store::Store;
use crate::tools;

/// The protocol revision answered when the client names none.
const PROTOCOL: &str = "2025-06-18";

/// The launcher or session-start hook supplies the full role.
const INSTRUCTIONS: &str = "bantou is the user's desk for pull requests; these tools read and write it. \
You never write code and never fix a pull request yourself: work goes to the owning session with send_task. \
When the user answers an open inbox item in the chat, record their own words with answer_item.";

fn reply(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Answers one message; a notification gets no answer.
pub fn handle(store: &mut Store, config: &Config, session: &str, message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let params = message.get("params").cloned().unwrap_or(json!({}));
    Some(match message.get("method").and_then(Value::as_str) {
        Some("initialize") => reply(
            id,
            json!({
                "protocolVersion": params.get("protocolVersion").and_then(Value::as_str).unwrap_or(PROTOCOL),
                "capabilities": { "tools": { "listChanged": true } },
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
            let (text, is_error) = match tools::call(store, config, session, name, &arguments) {
                Ok(value) => (value.to_string(), false),
                Err(error) => (format!("{error:#}"), true),
            };
            reply(id, json!({ "content": [{ "type": "text", "text": text }], "isError": is_error }))
        }
        Some(method) => failure(id, -32601, &format!("method `{method}` is not supported")),
        None => failure(id, -32600, "the message has no method"),
    })
}

/// Set on the program it replaces itself with, so the new one tells the client its tools changed.
const RESTARTED: &str = "BANTOU_MCP_RESTARTED";

/// Serves until standard input closes. When the program file is rebuilt, the server replaces itself
/// with the new one between two messages, on the same standard input and output, so a long session
/// never runs old tools.
pub fn serve(store: &mut Store, config: &Config, session: &str) -> Result<()> {
    let exe = std::env::current_exe()?;
    let built = std::fs::metadata(&exe)?.modified()?;
    let mut output = std::io::stdout().lock();
    if std::env::var_os(RESTARTED).is_some() {
        writeln!(output, "{}", json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }))?;
        output.flush()?;
    }
    let mut input = std::io::BufReader::new(std::io::stdin().lock());
    let mut line = String::new();
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(store, config, session, &message),
            Err(error) => Some(failure(&Value::Null, -32700, &format!("not JSON: {error}"))),
        };
        if let Some(answer) = answer {
            writeln!(output, "{answer}")?;
            output.flush()?;
        }
        // Only with nothing read ahead, so no message is lost in the switch.
        let rebuilt = std::fs::metadata(&exe).and_then(|meta| meta.modified()).is_ok_and(|now| now != built);
        if rebuilt && input.buffer().is_empty() {
            use std::os::unix::process::CommandExt;
            let error = std::process::Command::new(&exe).args(std::env::args_os().skip(1)).env(RESTARTED, "1").exec();
            eprintln!("bantou mcp: could not restart on the rebuilt program: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::sample_store;

    fn ask(store: &mut Store, message: Value) -> Value {
        handle(store, &Config::default(), "monitor", &message).unwrap()
    }

    #[test]
    fn a_session_can_initialize_list_and_call() {
        let mut store = sample_store();
        let hello =
            ask(&mut store, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2024-11-05" } }));
        assert_eq!(hello["result"]["protocolVersion"], "2024-11-05");
        assert!(hello["result"]["instructions"].as_str().unwrap().contains("never write code"));
        assert!(handle(&mut store, &Config::default(), "monitor", &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none());
        let listed = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }));
        assert!(listed["result"]["tools"].as_array().unwrap().iter().any(|tool| tool["name"] == "get_overview"));
        let called = ask(
            &mut store,
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "get_overview", "arguments": {} } }),
        );
        assert_eq!(called["result"]["isError"], false);
        assert!(called["result"]["content"][0]["text"].as_str().unwrap().contains("chain"));
    }

    #[test]
    fn a_monitor_can_wait_for_a_reply_and_an_approval_without_consuming_either() {
        let mut store = sample_store();
        let call = |store: &mut Store, name: &str, args: Value| -> Value {
            let response = ask(store, json!({"id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}}));
            assert_eq!(response["result"]["isError"], false, "{response}");
            serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
        };
        let waiting = |store: &mut Store| call(store, "wait_for_changes", json!({"seconds": 0}));
        // The start of the watch hours would count as news on a weekday morning: this test is about the rest.
        store.claim_day(crate::wake::WATCH_WAKE_DAY, &chrono::Local::now().format("%Y-%m-%d").to_string()).unwrap();
        store.join_session("dev", "/work/widgets", "t").unwrap();
        let task = call(&mut store, "send_task", json!({"to": "dev", "kind": "question", "text": "Ready?"}));
        store.reply_task(task["id"].as_i64().unwrap(), "dev", "Yes", "t").unwrap();
        let item = call(&mut store, "add_item", json!({"kind": "approve_post", "title": "Post it?"}));
        store.answer_item(item["id"].as_i64().unwrap(), "hold", "inbox", "t").unwrap();
        store.add_desk_msg("acme/widgets#1", "user", "What changed?", "t").unwrap();
        assert_eq!(waiting(&mut store)["ready"], true);
        crate::rest::start(&store, chrono::Utc::now() + chrono::Duration::hours(1)).unwrap();
        assert_eq!(waiting(&mut store)["ready"], false);
        assert!(call(&mut store, "get_changes", json!({}))["resting"].is_string());
        crate::rest::stop(&store).unwrap();
        assert_eq!(waiting(&mut store)["ready"], true);
        let changes = call(&mut store, "get_changes", json!({}));
        assert_eq!(changes["task_messages"][0]["text"], "Yes");
        assert_eq!(changes["answers"][0]["answer"], "hold");
        assert_eq!(changes["user_on_the_desk"][0]["text"], "What changed?");
        assert_eq!(waiting(&mut store)["ready"], false);
    }

    #[test]
    fn a_failing_tool_is_a_readable_result_and_an_unknown_method_an_error() {
        let mut store = sample_store();
        let called = ask(
            &mut store,
            json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "get_pr", "arguments": { "pr": "nope" } } }),
        );
        assert_eq!(called["result"]["isError"], true);
        assert!(called["result"]["content"][0]["text"].as_str().unwrap().contains("owner/name#number"));
        let unknown = ask(&mut store, json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" }));
        assert_eq!(unknown["error"]["code"], -32601);
    }
}
