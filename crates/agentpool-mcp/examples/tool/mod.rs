//! How the fake agents use the MCP server they were given for the answer.

use std::io::{BufRead, BufReader, Write as _};
use std::process::{Command, Stdio};

use serde_json::{Value, json};

/// The prompt without what is added to it if there is such a server.
pub fn without_request(text: &str) -> &str {
    text.split("\n\nGive your answer with the tool")
        .next()
        .unwrap()
}

/// The first line of `prompt` says what to do: `answer` calls the tool with each of the other lines,
/// `tool` lists it. Returns what the server says.
pub fn use_it(server: &Value, prompt: &str, acp: impl FnMut(&str, Value) -> Value) -> String {
    let mut lines = prompt.lines();
    if lines.next() == Some("tool") {
        let result = run(server, vec![("tools/list", json!({}))], acp);
        return result[0]["tools"].to_string();
    }
    let calls = lines.map(|line| {
        let input: Value = serde_json::from_str(line).unwrap();
        (
            "tools/call",
            json!({ "name": "answer", "arguments": input }),
        )
    });
    let results = run(server, calls.collect(), acp);
    let results = results.iter().map(|result| {
        let kind = if result["isError"] == true {
            "error"
        } else {
            "ok"
        };
        format!("{kind}: {}", result["content"][0]["text"].as_str().unwrap())
    });
    results.collect::<Vec<_>>().join("\n")
}

fn run(
    server: &Value,
    requests: Vec<(&str, Value)>,
    mut acp: impl FnMut(&str, Value) -> Value,
) -> Vec<Value> {
    assert_eq!(server["name"], "agentpool-answer", "{server}");
    let hello = json!({
        "protocolVersion": "2025-06-18", "capabilities": {},
        "clientInfo": { "name": "fake", "version": "1" },
    });
    let mut all = vec![("initialize", hello)];
    all.extend(requests);
    let mut results: Vec<Value> = if server["type"] == "acp" {
        let all = all.into_iter();
        all.map(|(method, params)| acp(method, params)).collect()
    } else {
        let env = server["env"].as_array().unwrap();
        let env = env
            .iter()
            .map(|v| (v["name"].as_str().unwrap(), v["value"].as_str().unwrap()));
        let args = server["args"].as_array().unwrap();
        let mut process = Command::new(server["command"].as_str().unwrap())
            .args(args.iter().map(|arg| arg.as_str().unwrap()))
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = process.stdin.take().unwrap();
        let mut stdout = BufReader::new(process.stdout.take().unwrap()).lines();
        let mut results = Vec::new();
        for (id, (method, params)) in all.into_iter().enumerate() {
            let request = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            writeln!(stdin, "{request}").unwrap();
            let answer: Value = serde_json::from_str(&stdout.next().unwrap().unwrap()).unwrap();
            assert_eq!(answer["id"], id, "{answer}");
            results.push(answer["result"].clone());
            if id == 0 {
                let ready = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
                writeln!(stdin, "{ready}").unwrap();
            }
        }
        drop(stdin);
        assert!(process.wait().unwrap().success());
        results
    };
    results.remove(0);
    results
}
