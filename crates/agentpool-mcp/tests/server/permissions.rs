//! `"permissions": "allow"` in the file of the agents.

use super::*;

const ALLOWED: &str = "permissions allowed: 1 (by the agent's setting, nobody was asked)";

/// Set it for `agents`, and "ask" for the others.
pub fn allow(folder: &Folder, agents: &[&str]) {
    let path = folder.path().join("agents.json");
    let mut file: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    for agent in file["agents"].as_array_mut().unwrap() {
        let is_one = agents.iter().any(|id| agent["id"] == *id);
        agent["permissions"] = json!(if is_one { "allow" } else { "ask" });
    }
    std::fs::write(&path, file.to_string()).unwrap();
}

fn is_asked(client: &mut Client, prompt: &str, more: Value) {
    let task = client.start(prompt, more);
    let state = client.wait(&task);
    assert_eq!(state["status"], "input_required", "{prompt}: {state}");
    client.request("tasks/cancel", json!({ "taskId": task }));
}

#[test]
fn what_an_agent_asks_permission_for_is_allowed() {
    let folder = folder();
    let mut client = Client::start_in(&folder, can_all(), &[]);
    let pid = client.finish("pid", json!({})).0;
    allow(&folder, &["fake", "v1"]);
    for prompt in ["permission", "child asks"] {
        let (answer, about) = client.finish(prompt, json!({}));
        assert_eq!(answer, "permission: yes", "{prompt}");
        assert!(about.ends_with(&format!("\n{ALLOWED}")), "{about}");
    }
    let (answer, about) = client.finish("permission", json!({ "agent": "v1" }));
    assert_eq!(answer, "permission: yes");
    assert!(about.contains(ALLOWED), "{about}");
    // It counts for a process that runs, and that stays.
    let (same, about) = client.finish("pid", json!({}));
    assert_eq!((same, about), (pid, "session: session-4".into()));

    // To approve a plan is a choice, and a form a question.
    is_asked(&mut client, "plan", json!({}));
    is_asked(&mut client, "form", json!({}));
    // Not for the others
    is_asked(&mut client, "permission", json!({ "agent": "other" }));
    let agents = client.json("agent_info", json!({}));
    let agents = agents["agents"].as_array().unwrap().iter();
    for agent in agents.filter(|agent| agent["id"] == "fake" || agent["id"] == "other") {
        let expected = if agent["id"] == "fake" {
            "allow"
        } else {
            "ask"
        };
        assert_eq!(agent["permissions"], expected, "{agent}");
    }

    allow(&folder, &[]);
    is_asked(&mut client, "permission", json!({}));
}

#[test]
fn a_hook_refuses_what_would_be_allowed() {
    let mut client = Client::with_tasks();
    allow(&client.folder, &["fake"]);
    let when = r#".message.method == "session/request_permission" and (.tool.rawInput | tostring | test("rm\\W+-rf"))"#;
    client.set_hook(json!({ "id": "no-rm", "when": when, "run": "exit 2", "wait": true }));
    let (answer, about) = client.finish("permission", json!({}));
    assert_eq!(
        (&*answer, &*about),
        ("permission: no", "session: session-1")
    );
}

#[test]
fn a_caller_can_only_be_stricter() {
    let mut client = Client::with_tasks();
    allow(&client.folder, &["fake"]);
    let strict = json!({ "permissions": "ask" });
    is_asked(&mut client, "permission", strict.clone());
    is_asked(&mut client, "child asks", strict);
    let session = json!({ "session": "session-1" });
    assert_eq!(
        finish_when_free(&mut client, "permission", &session).0,
        "permission: yes"
    );
    let arguments = json!({
        "agent": "fake", "prompt": "permission", "cwd": client.folder.path(), "permissions": "allow",
    });
    let params = json!({ "name": "ask_agent", "arguments": arguments });
    let refused = client.message("tools/call", params)["error"]["message"].to_string();
    assert!(refused.contains("the user sets"), "{refused}");
}

#[test]
fn a_prompt_that_comes_into_a_turn_can_make_it_stricter() {
    let mut client = Client::with_tasks();
    allow(&client.folder, &["fake"]);
    let (task, more) = hang(&mut client, "fake");
    let mut steer = with_delivery(&more, "steer");
    client.finish("permission", steer.clone());
    let overview = client.overview_when(|it| it["prompts"][0]["permissions_allowed"] == 1);
    assert_eq!(overview["prompts"][0].get("waits_for_answer"), None);
    // What waits has a turn of its own, and its own answer to this.
    let queued = client.start("permission", with_delivery(&more, "queue"));
    steer["permissions"] = json!("ask");
    client.finish("permission", steer);
    client.overview_when(|it| it["prompts"][0]["waits_for_answer"] == true);
    client.request("tasks/cancel", json!({ "taskId": task }));
    assert_eq!(client.wait(&task)["status"], "cancelled");
    let (answer, about) = texts(&client.wait(&queued)["result"]);
    assert_eq!(answer, "permission: yes");
    assert!(about.contains(ALLOWED), "{about}");
}

#[test]
fn it_holds_in_a_session_that_is_opened_again() {
    let mut client = Client::with_idle("0.1");
    allow(&client.folder, &["fake"]);
    client.finish("hello", json!({}));
    client.wait_for_end_of_agents();
    let (answer, _) = client.finish("permission", json!({ "session": "session-1" }));
    assert_eq!(answer, "permission: yes");
    client.wait_for_end_of_agents();
    let strict = json!({ "session": "session-1", "permissions": "ask" });
    is_asked(&mut client, "permission", strict);
}
