//! The server as a client sees it: the real binary on stdio with a fake agent behind it.

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(30);

struct Client {
    server: Child,
    stdin: Option<ChildStdin>,
    messages: Receiver<Value>,
    requests: u64,
    capabilities: Value,
    folder: tempfile::TempDir,
}

/// Next to the server's binary: `cargo test` builds the examples too.
fn example(name: &str) -> PathBuf {
    let server = Path::new(env!("CARGO_BIN_EXE_agentpool-mcp"));
    let name = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    server.parent().unwrap().join("examples").join(name)
}

impl Client {
    fn new(capabilities: Value) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let profiles = folder.path().join("agents.json");
        let profile = |id: &str, command: PathBuf, args: &[&str]| {
            json!({
                "id": id, "name": format!("The {id}"),
                "source": { "type": "custom", "command": command, "args": args },
            })
        };
        let mut off = profile("off", example("fake_agent"), &[]);
        off["disabled"] = json!(true);
        let agents = json!({ "agents": [
            off,
            profile("fake", example("fake_agent"), &[]),
            profile("v1", example("fake_v1_agent"), &[]),
            profile("v1-echo", example("fake_v1_agent"), &["echo"]),
            profile("broken", folder.path().join("missing"), &[]),
            profile("many", example("fake_agent"), &["many"]),
            profile("quota", example("fake_agent"), &["quota"]),
            profile("in-session", example("fake_agent"), &["in-session"]),
        ] });
        std::fs::write(&profiles, agents.to_string()).unwrap();
        // Recent copies of the model catalog and the scores, so that no test needs the network.
        let models = folder.path().join("agentpool-rs/models");
        std::fs::create_dir_all(&models).unwrap();
        let catalog = json!({ "maker": { "id": "maker", "name": "Maker", "models": { "large": {
            "id": "large", "name": "Large", "canonical_model_id": "maker/large",
            "description": "Sees everything", "modalities": { "input": ["text", "video"] },
            "limit": { "context": 1000 }, "cost": {
                "input": 3, "output": 15.5,
                "tiers": [{ "tier": { "type": "context", "size": 500 }, "input": 6, "output": 20 }],
            },
        } } } });
        std::fs::write(models.join("models-dev.txt"), format!("\n{catalog}")).unwrap();
        let benchmarks = json!([
            { "id": "maker/large", "name": "Maker: Large", "indexes": { "coding_agent": 60, "legal": 7.5 },
              "elo": { "agents": { "webapps": 1200.4 } }, "faster_than_percent": 75 },
            { "id": "maker/small", "name": "Maker: Small", "indexes": {}, "elo": {} },
        ]);
        std::fs::write(models.join("model-benchmarks.json"), benchmarks.to_string()).unwrap();

        let mut server = Command::new(env!("CARGO_BIN_EXE_agentpool-mcp"))
            .arg("--agents")
            .arg(&profiles)
            .env("XDG_CACHE_HOME", folder.path())
            .env("LOCALAPPDATA", folder.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = server.stdin.take();
        let stdout = BufReader::new(server.stdout.take().unwrap());
        let (tx, messages) = channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = tx.send(serde_json::from_str(&line).unwrap());
            }
        });
        Self {
            server,
            stdin,
            messages,
            requests: 0,
            capabilities,
            folder,
        }
    }

    /// A client with background tasks whose user can be asked.
    fn with_tasks() -> Self {
        Self::new(json!({
            "elicitation": { "form": {} },
            "extensions": { "io.modelcontextprotocol/tasks": {} },
        }))
    }

    fn request(&mut self, method: &str, mut params: Value) -> Value {
        self.requests += 1;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
            "io.modelcontextprotocol/clientCapabilities": self.capabilities,
        });
        let request = json!({
            "jsonrpc": "2.0", "id": self.requests, "method": method, "params": params,
        });
        writeln!(self.stdin.as_mut().unwrap(), "{request}").unwrap();
        loop {
            let message = self.messages.recv_timeout(PATIENCE).expect("an answer");
            if message["id"] == self.requests {
                assert!(message.get("error").is_none(), "{message}");
                return message["result"].clone();
            }
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": tool, "arguments": arguments }),
        )
    }

    fn ask(&mut self, prompt: &str, more: Value) -> Value {
        let mut arguments = json!({
            "agent": "fake", "prompt": prompt, "cwd": self.folder.path(),
        });
        for (key, value) in more.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        self.call("ask_agent", arguments)
    }

    /// Start a task and return its ID.
    fn start(&mut self, prompt: &str, more: Value) -> String {
        let created = self.ask(prompt, more);
        assert_eq!(created["resultType"], "task", "{created}");
        created["taskId"].as_str().unwrap().to_owned()
    }

    /// The task once its status is no longer `working`.
    fn wait(&mut self, task: &str) -> Value {
        let start = Instant::now();
        loop {
            let state = self.request("tasks/get", json!({ "taskId": task }));
            if state["status"] != "working" {
                return state;
            }
            assert!(start.elapsed() < PATIENCE, "{state}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn finish(&mut self, prompt: &str, more: Value) -> (String, String) {
        let task = self.start(prompt, more);
        let state = self.wait(&task);
        assert_eq!(state["status"], "completed", "{state}");
        texts(&state["result"])
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// The answer and what is said about it.
fn texts(result: &Value) -> (String, String) {
    let text = |index: usize| {
        let text = result["content"][index]["text"].as_str();
        text.unwrap_or_default().to_owned()
    };
    (text(0), text(1))
}

#[test]
fn an_agent_that_is_turned_off_is_not_offered() {
    let mut client = Client::with_tasks();
    let (text, _) = texts(&client.call("agent_info", json!({})));
    assert!(!text.contains(r#""id":"off""#), "{text}");
    assert!(text.contains(r#""turned_off":["off"]"#), "{text}");
    for name in ["off", "The off"] {
        let (text, _) = texts(&client.call("agent_info", json!({ "agent": name })));
        assert!(text.contains("`off` is turned off"), "{text}");
    }
}

#[test]
fn an_agent_can_be_turned_on_and_off() {
    let mut client = Client::with_tasks();
    let profiles = client.folder.path().join("agents.json");
    let mut set = |agent: &str, enabled: bool| {
        let set = json!({ "agent": agent, "enabled": enabled });
        texts(&client.call("set_agent_enabled", set)).0
    };
    assert_eq!(set("The off", true), "`off` is on.");
    assert_eq!(set("fake", false), "`fake` is off.");
    assert_eq!(set("fake", false), "`fake` is off.");
    assert!(set("nobody", true).contains("There is no agent"));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(profiles).unwrap()).unwrap();
    let is_off = |agent: &&Value| agent["disabled"] == true;
    let off: Vec<&Value> = saved["agents"]
        .as_array()
        .unwrap()
        .iter()
        .filter(is_off)
        .collect();
    assert_eq!(off.len(), 1);
    assert_eq!(off[0]["id"], "fake");
    let (answer, _) = client.finish("hello", json!({ "agent": "off" }));
    assert!(answer.starts_with("hello (prompt 1"), "{answer}");
}

#[test]
fn lists_models_modes_and_quota_and_says_what_is_broken() {
    let mut client = Client::with_tasks();
    let (text, _) = texts(&client.call("agent_info", json!({})));
    let list: Value = serde_json::from_str(&text).unwrap();
    let [fake, v1, v1_echo, broken, ..] = list["agents"].as_array().unwrap().as_slice() else {
        panic!("{list}");
    };
    assert_eq!(fake["id"], "fake");
    assert_eq!(
        fake["options"][0],
        json!({ "id": "model", "default": "small", "values": ["small", "large"] })
    );
    let options = json!([
        { "id": "model", "default": "small", "values": ["small", "large"] },
        { "id": "mode", "default": "edit", "values": ["edit", "read-only"] },
    ]);
    assert_eq!(v1["options"], options, "{v1}");
    assert_eq!(v1_echo["options"], options, "{v1_echo}");
    assert_eq!(fake["accepts"], json!(["text", "image"]));
    assert_eq!(v1["accepts"], json!(["text"]));
    assert!(fake.get("initialize").is_none());
    assert_eq!(fake["quota"][0]["meters"][0]["used_percent"], 42.0);
    assert_eq!(broken["id"], "broken");
    assert!(broken["unavailable"].is_string(), "{broken}");
}

#[test]
fn one_agent_is_shown_with_all_it_says_of_itself() {
    let mut client = Client::with_tasks();
    let (text, _) = texts(&client.call("agent_info", json!({ "agent": "fake" })));
    let list: Value = serde_json::from_str(&text).unwrap();
    let said = &list["agents"][0]["initialize"];
    assert_eq!(said["info"]["name"], "fake");
    assert_eq!(said["_meta"]["fake"]["steering"], true);
}

#[test]
fn long_lists_come_in_pages_and_can_be_searched() {
    let mut client = Client::with_tasks();
    let mut info = |arguments: Value| {
        let (text, _) = texts(&client.call("agent_info", arguments));
        let list: Value = serde_json::from_str(&text).unwrap();
        list["agents"][0].clone()
    };

    let first = info(json!({}));
    let voice = &first["options"][2];
    assert_eq!(voice["values"].as_array().unwrap().len(), 50);
    assert_eq!(voice["values"][0], "voice-1");
    assert_eq!(
        (&voice["more_values"], &first["next_page"]),
        (&json!(70), &json!(2))
    );

    let last = info(json!({ "agent": "fake", "page": 3 }));
    // Only what goes on: the short lists and the rest were on the first page.
    assert_eq!(last["options"].as_array().unwrap().len(), 1);
    let values = last["options"][0]["values"].as_array().unwrap();
    assert_eq!(values.len(), 20);
    assert_eq!(
        values[19],
        json!({ "value": "voice-120", "description": "Speaks like number 120" })
    );
    assert!(last.get("next_page").is_none() && last.get("initialize").is_none());

    let found = info(json!({ "search": "Number 12" }));
    let values = found["options"][0]["values"].as_array().unwrap();
    let values: Vec<_> = values.iter().map(|found| &found["value"]).collect();
    assert_eq!(values, ["voice-12", "voice-112", "voice-120"]);
    assert_eq!(info(json!({ "search": "nothing" }))["options"], json!([]));
}

#[test]
fn models_are_described_with_what_the_catalog_knows() {
    let mut client = Client::with_tasks();
    let mut models = |arguments: Value| {
        let (text, _) = texts(&client.call("agent_info", arguments));
        let list: Value = serde_json::from_str(&text).unwrap();
        // What is said about the values belongs to those that are shown.
        let notes = list["about_models"].to_string();
        let agents = list["agents"].to_string();
        for (source, value) in [
            ("Artificial Analysis", "scores"),
            ("Design Arena", "design_arena_elo"),
            ("a subscription", "faster_than_percent"),
        ] {
            assert_eq!(notes.contains(source), agents.contains(value), "{list}");
        }
        let values = list["agents"][0]["options"][0]["values"].clone();
        (values, notes.contains("more scores"))
    };
    let mut large = json!({
        "value": "large", "description": "Sees everything", "accepts": ["text", "video"],
        "context": 1000, "api_usd_per_mtok": {
            "input": 3.0, "output": 15.5,
            "long_context": [{ "over_tokens": 500, "input": 6.0, "output": 20.0 }],
        },
        "scores": { "coding_agent": 60, "legal": 7.5 },
        "design_arena_elo": { "agents": { "webapps": 1200 } }, "faster_than_percent": 75,
    });
    let all = models(json!({ "agent": "fake" }));
    assert_eq!(all, (json!(["small", large]), false));
    assert_eq!(
        models(json!({ "search": "video" })),
        (json!([large]), false)
    );
    assert_eq!(models(json!({})), (json!(["small", "large"]), false));

    // Among many models only the main things.
    large["scores"] = json!({ "coding_agent": 60 });
    large.as_object_mut().unwrap().remove("design_arena_elo");
    let (values, more) = models(json!({ "agent": "many" }));
    assert_eq!((&values[1], more), (&large, true));
}

/// `agent_info` with a pick among `agents`.
fn best(client: &mut Client, agents: &[&str], limit: usize) -> Value {
    let pick = json!({ "best": "coding_agent", "agents": agents });
    let result = client.call("agent_info", json!({ "pick": pick, "limit": limit }));
    serde_json::from_str(&texts(&result).0).unwrap()
}

#[test]
fn the_best_models_are_listed_shortly() {
    let mut client = Client::with_tasks();
    let agents = ["v1", "fake", "many", "broken"];
    let mut list = best(&mut client, &agents, 2);
    let broken = list["left_out"]["broken"].take();
    assert!(
        broken.as_str().unwrap().contains("not available"),
        "{broken}"
    );
    let model = |agent: &str| {
        json!({
            "agent": agent, "model": "large", "vendor": "maker",
            "values": { "coding_agent": 60, "quota": 58 },
        })
    };
    let source = "Indexes: Artificial Analysis (https://artificialanalysis.ai) via OpenRouter; \
        small differences mean little.";
    // `v1` tells no quota.
    let expected = json!({
        "models": [model("fake"), model("many")], "more": 1, "left_out": { "broken": null },
        "sources": [source],
    });
    assert_eq!(list, expected);
}

#[test]
fn the_quota_is_asked_for_each_time() {
    let mut client = Client::with_tasks();
    let mut quota = || {
        let found = best(&mut client, &["quota"], 1)["models"][0].take();
        let is_old = found["quota_is_old"] == true;
        (found["values"]["quota"].as_i64().unwrap(), is_old)
    };
    // The core has asked once after the start.
    assert_eq!(quota(), (80, false));
    assert_eq!(quota(), (70, false));
    assert_eq!(quota(), (60, false));
    assert_eq!(quota(), (60, true));
}

#[test]
fn an_agent_that_tells_its_quota_only_in_a_session_gets_one() {
    let mut client = Client::with_tasks();
    for left in [90, 80] {
        let list = best(&mut client, &["in-session"], 1);
        assert_eq!(list["models"][0]["values"]["quota"], left, "{list}");
    }
}

#[test]
fn the_best_model_is_asked() {
    let mut client = Client::with_tasks();
    let pick =
        json!({ "best": "coding_agent", "min": { "quota": 50 }, "not_agents": ["in-session"] });
    let more = json!({ "agent": null, "pick": pick, "options": { "mode": "read-only" } });
    let (answer, about) = client.finish("hello", more);
    assert_eq!(answer, "hello (prompt 1, large, read-only)");
    let about: Vec<&str> = about.lines().collect();
    let [session, picked, left_out, source] = about.as_slice() else {
        panic!("{about:?}");
    };
    // The model is the same everywhere, but `quota` has more left.
    let expected = "picked: quota with the model large (coding_agent 60, quota 80 % left)";
    assert_eq!((*session, *picked), ("session: session-1", expected));
    assert!(left_out.contains("v1 (tells no quota)"), "{left_out}");
    assert!(source.contains("Artificial Analysis"), "{source}");
    let more = json!({ "agent": "quota", "session": "session-1" });
    assert_eq!(
        client.finish("again", more).0,
        "again (prompt 2, large, read-only)"
    );
}

#[test]
fn a_pick_that_can_not_be_met_asks_nobody() {
    let mut client = Client::with_tasks();
    let best = json!({ "best": "coding_agent", "agents": ["fake", "v1"] });
    let with = |key: &str, value: Value| {
        let mut pick = best.clone();
        pick[key] = value;
        json!({ "agent": null, "pick": pick })
    };
    let mut two = with("agents", json!(["fake"]));
    two["agent"] = json!("fake");
    let mut in_session = with("agents", json!(["fake"]));
    in_session["session"] = json!("session-1");
    let mut with_model = with("agents", json!(["fake"]));
    with_model["options"] = json!({ "model": "small" });
    let mut wrong_mode = with("agents", json!(["fake"]));
    wrong_mode["options"] = json!({ "mode": "none" });
    for (more, hint) in [
        (
            with("min", json!({ "quota": 60 })),
            "\nfake: 58 % of its quota left\nv1: tells no quota",
        ),
        (
            with("not_vendor", json!(["Maker"])),
            "fake: only has models of makers",
        ),
        (with("not_vendor", json!(["marker"])), "Known: maker"),
        (
            with("best", json!("code")),
            "indexes: coding_agent, legal; categories",
        ),
        (with("not_agents", json!(["nobody"])), "no agent `nobody`"),
        (with("not_agents", json!(["fake", "v1"])), "leave no agent"),
        (json!({ "agent": null }), "Say who"),
        (two, "either `agent` or `pick`"),
        (in_session, "belongs to one agent"),
        (with_model, "leave `model` out"),
    ] {
        let task = client.start("hello", more);
        let state = client.wait(&task);
        assert_eq!(state["result"]["isError"], true, "{state}");
        let error = texts(&state["result"]).0;
        assert!(error.contains(hint), "{error}");
    }
    // None of them has got to a session.
    assert_eq!(client.finish("hello", json!({})).1, "session: session-1");

    let task = client.start("hello", wrong_mode);
    let error = texts(&client.wait(&task)["result"]).0;
    assert!(
        error.starts_with("Picked fake") && error.contains("read-only"),
        "{error}"
    );
}

#[test]
fn files_are_attached_as_the_agent_takes_them() {
    let mut client = Client::with_tasks();
    let folder = client.folder.path().to_owned();
    for name in ["a.png", "b.wav", "c.mp4"] {
        std::fs::write(folder.join(name), "x").unwrap();
    }
    // One absolute, the others in the folder the agent works in.
    let files = json!({ "files": [folder.join("a.png"), "b.wav", "c.mp4"] });
    let sent = "image image/png, resource_link audio/wav, resource_link video/mp4";
    assert_eq!(client.finish("files", files).0, sent);

    let missing = client.finish("files", json!({ "files": ["d.png"] })).0;
    assert!(missing.contains("d.png"), "{missing}");
}

#[test]
fn a_session_keeps_its_context_and_options() {
    let mut client = Client::with_tasks();
    let options = json!({ "options": { "mode": "read-only", "model": "large" } });
    let first = client.finish("hello", options);
    assert_eq!(first.0, "hello (prompt 1, large, read-only)");
    assert_eq!(first.1, "session: session-1");
    let second = client.finish("again", json!({ "session": "session-1" }));
    assert_eq!(second.0, "again (prompt 2, large, read-only)");
    let other = client.finish("new", json!({}));
    assert_eq!(other.0, "new (prompt 1, small, edit)");
    assert_eq!(other.1, "session: session-2");
}

#[test]
fn a_session_of_an_earlier_process_is_opened_again() {
    let mut client = Client::with_tasks();
    let stored = client.finish("hello", json!({ "session": "stored" }));
    assert_eq!(stored.0, "hello (prompt 1, small, edit)");
    let task = client.start("hello", json!({ "session": "unknown" }));
    let state = client.wait(&task);
    assert_eq!(state["result"]["isError"], true, "{state}");
    assert!(texts(&state["result"]).0.contains("unknown"), "{state}");
}

#[test]
fn meta_goes_to_the_agent_as_it_is_when_a_session_is_opened() {
    let mut client = Client::with_tasks();
    let meta = json!({ "fake": { "options": { "tools": ["Read"], "depth": 2 } } });
    for session in [None, Some("stored")] {
        let (answer, _) = client.finish("meta", json!({ "meta": meta, "session": session }));
        assert_eq!(serde_json::from_str::<Value>(&answer).unwrap(), meta);
    }
    let task = client.start("meta", json!({ "meta": meta, "session": "stored" }));
    let state = client.wait(&task);
    assert_eq!(state["result"]["isError"], true, "{state}");
    let (error, _) = texts(&state["result"]);
    assert!(
        error.contains("only counts when a session is opened"),
        "{error}"
    );
    assert_eq!(client.finish("meta", json!({})).0, "null");
}

#[test]
fn a_prompt_does_not_run_with_other_options_than_asked_for() {
    let mut client = Client::with_tasks();
    for (options, hint) in [
        (json!({ "mode": "readonly" }), "edit, read-only"),
        (json!({ "effort": "high" }), "model, mode"),
    ] {
        let task = client.start("hello", json!({ "options": options }));
        let state = client.wait(&task);
        assert_eq!(state["result"]["isError"], true, "{state}");
        assert!(texts(&state["result"]).0.contains(hint), "{state}");
    }
}

#[test]
fn a_turn_that_ends_with_an_error_is_one() {
    let mut client = Client::with_tasks();
    let task = client.start("fail", json!({}));
    let state = client.wait(&task);
    assert_eq!(state["result"]["isError"], true, "{state}");
    let about = texts(&state["result"]).1;
    assert_eq!(
        about,
        "session: session-1\nstopped early: error: out of quota"
    );
}

#[test]
fn a_turn_can_be_over_before_the_prompt_is_answered() {
    let mut client = Client::with_tasks();
    assert_eq!(client.finish("short", json!({})).0, "done");
    let more = json!({ "session": "session-1" });
    assert_eq!(client.finish("short", more).0, "done");
}

#[test]
fn a_question_without_a_session_reaches_the_user() {
    let mut client = Client::with_tasks();
    let task = client.start("form", json!({}));
    let state = client.wait(&task);
    assert_eq!(state["status"], "input_required", "{state}");
    let key = state["inputRequests"].as_object().unwrap().keys().next();
    let answer = json!({ key.unwrap(): { "action": "accept", "content": { "name": "this" } } });
    client.request(
        "tasks/update",
        json!({ "taskId": task, "inputResponses": answer }),
    );
    let state = client.wait(&task);
    assert_eq!(texts(&state["result"]).0, "answer: \"this\"", "{state}");
}

#[test]
fn when_the_client_goes_the_turn_is_cancelled() {
    let mut client = Client::with_tasks();
    client.finish("hello", json!({}));
    client.start("hang", json!({ "session": "session-1" }));
    // The turn runs once another prompt is refused.
    let busy = client.finish("hello", json!({ "session": "session-1" }));
    assert!(busy.0.contains("busy"), "{busy:?}");
    drop(client.stdin.take());
    assert!(client.server.wait().unwrap().success());
    let cancelled = client.folder.path().join("cancelled");
    assert_eq!(std::fs::read_to_string(cancelled).unwrap(), "session-1");
}

#[test]
fn a_permission_is_the_users_to_give() {
    let mut client = Client::with_tasks();
    for (action, content, outcome) in [
        ("accept", json!({ "decision": "yes" }), "yes"),
        ("decline", Value::Null, "no"),
    ] {
        let task = client.start("permission", json!({}));
        let state = client.wait(&task);
        assert_eq!(state["status"], "input_required", "{state}");
        let (key, question) = state["inputRequests"]
            .as_object()
            .and_then(|requests| requests.iter().next())
            .unwrap();
        let message = &question["params"]["message"];
        assert_eq!(message, "The fake: Run command?\nClean up\nrm -rf build");
        let answer = json!({ key: { "action": action, "content": content } });
        client.request(
            "tasks/update",
            json!({ "taskId": task, "inputResponses": answer }),
        );
        let state = client.wait(&task);
        let expected = format!("permission: {outcome}");
        assert_eq!(texts(&state["result"]).0, expected, "{state}");
    }
}

#[test]
fn without_a_user_to_ask_the_answer_is_no() {
    let mut client = Client::new(json!({}));
    let result = client.ask("permission", json!({}));
    assert_eq!(texts(&result).0, "permission: no", "{result}");
}

#[test]
fn a_cancelled_task_cancels_the_turn_and_leaves_the_session() {
    let mut client = Client::with_tasks();
    let (_, about) = client.finish("hello", json!({}));
    assert_eq!(about, "session: session-1");
    let more = json!({ "session": "session-1" });
    let task = client.start("hang", more.clone());
    let busy = client.start("hello", more.clone());
    let busy = client.wait(&busy);
    assert!(texts(&busy["result"]).0.contains("busy"), "{busy}");

    client.request("tasks/cancel", json!({ "taskId": task }));
    assert_eq!(client.wait(&task)["status"], "cancelled");
    let start = Instant::now();
    let answer = loop {
        // The agent needs a moment to stop.
        let (answer, _) = client.finish("still there?", more.clone());
        if !answer.contains("busy") {
            break answer;
        }
        assert!(start.elapsed() < PATIENCE, "{answer}");
    };
    assert_eq!(answer, "still there? (prompt 3, small, edit)");
}

#[test]
fn a_v1_agent_works_like_a_v2_agent() {
    let mut client = Client::with_tasks();
    client.call("agent_info", json!({}));
    for agent in ["v1", "v1-echo"] {
        let options = json!({ "mode": "read-only", "model": "large" });
        let more = json!({ "agent": agent, "options": options });
        let (answer, about) = client.finish("hello", more);
        // The session that `agent_info` read the options from is deleted.
        assert_eq!(answer, "hello (prompt 1, large, read-only, 1 open)");
        assert_eq!(about, "session: session-2");
        let more = json!({ "agent": agent, "session": "session-2" });
        let (answer, _) = client.finish("again", more);
        assert_eq!(answer, "again (prompt 2, large, read-only, 1 open)");
    }
}

#[test]
fn a_v1_agent_opens_an_earlier_session() {
    let mut client = Client::with_tasks();
    let (answer, _) = client.finish("hello", json!({ "agent": "v1", "session": "stored" }));
    assert_eq!(answer, "hello (prompt 1, small, edit, 1 open)");
    let task = client.start("hello", json!({ "agent": "v1", "session": "unknown" }));
    let state = client.wait(&task);
    assert_eq!(state["result"]["isError"], true, "{state}");
}

#[test]
fn a_v1_agents_failed_prompt_is_an_error() {
    let mut client = Client::with_tasks();
    let task = client.start("fail", json!({ "agent": "v1" }));
    let state = client.wait(&task);
    assert_eq!(state["result"]["isError"], true, "{state}");
    assert_eq!(
        texts(&state["result"]).1,
        "session: session-1\nstopped early: error: Internal error: out of quota"
    );
}

#[test]
fn a_v1_agents_permission_is_the_users_to_give() {
    let mut client = Client::with_tasks();
    for (action, content, outcome) in [
        ("accept", json!({ "decision": "yes" }), "yes"),
        ("decline", Value::Null, "no"),
    ] {
        let task = client.start("permission", json!({ "agent": "v1" }));
        let state = client.wait(&task);
        assert_eq!(state["status"], "input_required", "{state}");
        let requests = state["inputRequests"].as_object().unwrap();
        let (key, question) = requests.iter().next().unwrap();
        let message = question["params"]["message"].as_str().unwrap();
        assert_eq!(message, "The v1: Clean up\nrm -rf build");
        let answer = json!({ key: { "action": action, "content": content } });
        client.request(
            "tasks/update",
            json!({ "taskId": task, "inputResponses": answer }),
        );
        let state = client.wait(&task);
        let expected = format!("permission: {outcome}");
        assert_eq!(texts(&state["result"]).0, expected, "{state}");
    }
}

#[test]
fn cancelling_a_v1_agent_leaves_the_session() {
    let mut client = Client::with_tasks();
    let more = json!({ "agent": "v1", "session": "session-1" });
    client.finish("hello", json!({ "agent": "v1" }));
    for prompt in ["hang", "permission"] {
        let task = client.start(prompt, more.clone());
        if prompt == "permission" {
            assert_eq!(client.wait(&task)["status"], "input_required");
        }
        client.request("tasks/cancel", json!({ "taskId": task }));
        assert_eq!(client.wait(&task)["status"], "cancelled");
        let start = Instant::now();
        while client.finish("ready?", more.clone()).0.contains("busy") {
            assert!(start.elapsed() < PATIENCE);
        }
    }
}
