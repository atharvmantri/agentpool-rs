//! The ACP v1 counterpart of `fake_agent`: a prompt is answered at the end of its turn, the model
//! and mode are lists beside the options. With `echo` as argument it claims to speak v2, with
//! `forgets` it can't open earlier sessions.
//!
//! The prompt says what it does: `permission` asks for one, `hang` waits to be cancelled, `fail`
//! fails, `answer` hands in the lines after it (see `tool`), anything else is echoed.

mod tool;

use std::collections::HashMap;
use std::io::{BufRead as _, Write as _};

use serde_json::{Value, json};

struct Session {
    model: String,
    mode: String,
    prompts: usize,
    server: Value,
}

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{message}").unwrap();
    out.flush().unwrap();
}

fn respond(id: &Value, result: Value) {
    send(&json!({ "jsonrpc": "2.0", "id": id, "result": result }));
}

fn fail(id: &Value, code: i32, message: &str, data: Value) {
    let error = json!({ "code": code, "message": message, "data": data });
    send(&json!({ "jsonrpc": "2.0", "id": id, "error": error }));
}

fn update(session: &str, update: Value) {
    send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": session, "update": update },
    }));
}

fn say(session: &str, text: &str) {
    update(
        session,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }),
    );
}

fn opened(params: &Value) -> (Session, Value) {
    let session = Session {
        model: "small".into(),
        mode: "edit".into(),
        prompts: 0,
        server: params["mcpServers"][0].clone(),
    };
    let result = json!({
        "models": { "currentModelId": "small", "availableModels": [
            { "modelId": "small", "name": "small" }, { "modelId": "large", "name": "large" },
        ] },
        "modes": { "currentModeId": "edit", "availableModes": [
            { "id": "edit", "name": "edit" }, { "id": "read-only", "name": "read-only" },
        ] },
    });
    (session, result)
}

fn main() {
    let version = if std::env::args().any(|arg| arg == "echo") {
        2
    } else {
        1
    };
    let mut sessions: HashMap<String, Session> = HashMap::new();
    let mut made = 0;
    // The prompt that waits for something, and its session.
    let mut open: Option<(Value, String)> = None;

    for line in std::io::stdin().lock().lines() {
        let Ok(message) = serde_json::from_str::<Value>(&line.unwrap()) else {
            continue;
        };
        let (id, params) = (&message["id"], &message["params"]);
        let session = params["sessionId"].as_str().unwrap_or_default().to_owned();
        let Some(method) = message["method"].as_str() else {
            // The answer to our permission request.
            if let Some((prompt, session)) = open.take() {
                let outcome = &message["result"]["outcome"];
                let chosen = outcome["optionId"].as_str().unwrap_or("none");
                say(&session, &format!("permission: {chosen}"));
                respond(&prompt, json!({ "stopReason": "end_turn" }));
            }
            continue;
        };
        match method {
            "initialize" => {
                let files = &params["clientCapabilities"]["fs"];
                assert_eq!(files["readTextFile"], false, "v1's fields are missing");
                respond(
                    id,
                    json!({
                        "protocolVersion": version,
                        "agentInfo": { "name": "fake-v1", "version": "1" },
                        "agentCapabilities": {
                            "loadSession": !std::env::args().any(|arg| arg == "forgets"),
                            "sessionCapabilities": { "delete": {} },
                        },
                    }),
                );
            }
            "session/new" => {
                made += 1;
                let session = format!("session-{made}");
                let (state, mut result) = opened(params);
                sessions.insert(session.clone(), state);
                result["sessionId"] = json!(session);
                respond(id, result);
            }
            "session/delete" => {
                sessions.remove(&session);
                respond(id, json!({}));
            }
            "session/load" if session == "stored" => {
                let (state, result) = opened(params);
                sessions.insert(session.clone(), state);
                say(&session, "from before");
                respond(id, result);
            }
            "session/set_model" => {
                let model = params["modelId"].as_str().unwrap();
                sessions.get_mut(&session).unwrap().model = model.to_owned();
                respond(id, json!({}));
            }
            "session/set_mode" => {
                let mode = params["modeId"].as_str().unwrap();
                sessions.get_mut(&session).unwrap().mode = mode.to_owned();
                respond(id, json!({}));
            }
            "session/prompt" => {
                let count = sessions.len();
                let state = sessions.get_mut(&session).unwrap();
                state.prompts += 1;
                let text = params["prompt"][0]["text"].as_str().unwrap_or_default();
                match tool::without_request(text) {
                    text if text.starts_with("answer\n") => {
                        let said = tool::use_it(&state.server, text, |_, _| Value::Null);
                        say(&session, &said);
                        respond(id, json!({ "stopReason": "end_turn" }));
                    }
                    "fail" => fail(id, -32603, "Internal error", json!("out of quota")),
                    "hang" => open = Some((id.clone(), session)),
                    "permission" => {
                        open = Some((id.clone(), session.clone()));
                        send(&json!({
                            "jsonrpc": "2.0", "id": 0, "method": "session/request_permission",
                            "params": {
                                "sessionId": session,
                                "toolCall": {
                                    "toolCallId": "call",
                                    "title": "Clean up",
                                    "kind": "execute",
                                    "rawInput": { "command": ["rm", "-rf", "build"] },
                                },
                                "options": [
                                    { "optionId": "yes", "name": "Yes", "kind": "allow_once" },
                                    { "optionId": "no", "name": "No", "kind": "reject_once" },
                                ],
                            },
                        }));
                    }
                    text => {
                        let Session {
                            model,
                            mode,
                            prompts,
                            ..
                        } = state;
                        say(&session, &format!("{text} (prompt {prompts}, "));
                        say(&session, &format!("{model}, {mode}, {count} open)"));
                        respond(id, json!({ "stopReason": "end_turn" }));
                    }
                }
            }
            "session/cancel" => {
                if let Some((prompt, _)) = open.take() {
                    respond(&prompt, json!({ "stopReason": "cancelled" }));
                }
            }
            _ if !id.is_null() => {
                fail(id, -32601, &format!("no {method} here"), Value::Null);
            }
            _ => {}
        }
    }
}
