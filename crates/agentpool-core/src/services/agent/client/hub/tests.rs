//! All sides in JSON: the agent, the host and the viewers.

use std::time::Duration;

use smol::future::or;

use super::*;

const PATIENCE: Duration = Duration::from_secs(20);

struct Wire {
    lobby: Arc<Lobby>,
    demands: Receiver<Demand>,
    hub: Hub,
    host: Channel,
    agent: Channel,
    /// Dropped, the process has ended.
    _process: smol::Task<()>,
}

struct Looker {
    channel: Channel,
    _serving: smol::Task<()>,
    count: u64,
}

fn send(channel: &Channel, mut message: Value) {
    message["jsonrpc"] = json!("2.0");
    let message = serde_json::from_value(message).unwrap();
    channel
        .tx
        .unbounded_send(TransportFrame::Single(message))
        .unwrap();
}

async fn next(channel: &mut Channel) -> Value {
    let message = or(async { channel.rx.next().await }, async {
        smol::Timer::after(PATIENCE).await;
        panic!("nothing came");
    });
    let Some(TransportFrame::Single(message)) = message.await else {
        panic!("closed");
    };
    let mut message = serde_json::to_value(message).unwrap();
    message.as_object_mut().unwrap().remove("jsonrpc");
    message
}

/// What is there already.
fn all(channel: &mut Channel) -> Vec<Value> {
    let mut messages = Vec::new();
    while let Some(Some(TransportFrame::Single(message))) =
        futures_util::FutureExt::now_or_never(channel.rx.next())
    {
        messages.push(serde_json::to_value(message).unwrap());
    }
    messages
}

impl Wire {
    /// With the session `s`, in which somebody has asked something.
    async fn new() -> Self {
        let (lobby, demands) = Lobby::new();
        let hub = lobby.hub("codex", "Codex");
        let (host, agent, process) = Self::process(&hub);
        let mut wire = Self {
            lobby: Arc::new(lobby),
            demands,
            hub,
            host,
            agent,
            _process: process,
        };
        let about = json!({
            "protocolVersion": 2, "info": { "name": "codex", "version": "1" },
            "capabilities": { "session": { "prompt": { "image": {} }, "fork": {} }, "quota": {} },
        });
        wire.host_asks(1, "initialize", json!({}), about).await;
        let params = json!({ "cwd": "/work" });
        let opened = json!({ "sessionId": "s", "configOptions": [{ "configId": "model" }] });
        wire.host_asks(2, "session/new", params, opened).await;
        let start = Start {
            client: Some("claude-code".into()),
            script: None,
            title: "Look at it".into(),
        };
        wire.hub.started("s", start);
        wire
    }

    fn process(hub: &Hub) -> (Channel, Channel, smol::Task<()>) {
        let (host, outside) = Channel::duplex();
        let (agent, inside) = Channel::duplex();
        (
            host,
            agent,
            smol::spawn(carry(hub.clone(), outside, inside)),
        )
    }

    async fn host_asks(&mut self, id: u64, method: &str, params: Value, answer: Value) {
        send(
            &self.host,
            json!({ "id": id, "method": method, "params": params }),
        );
        assert_eq!(next(&mut self.agent).await["method"], method);
        send(&self.agent, json!({ "id": id, "result": answer }));
        assert_eq!(next(&mut self.host).await["id"], id);
    }

    async fn update(&mut self, session: &str, update: Value) {
        let params = json!({ "sessionId": session, "update": update });
        send(
            &self.agent,
            json!({ "method": "session/update", "params": params }),
        );
        assert_eq!(next(&mut self.host).await["params"], params);
    }

    async fn say(&mut self, session: &str, message: &str, text: &str) {
        let update = json!({
            "sessionUpdate": "agent_message_chunk", "messageId": message,
            "content": { "type": "text", "text": text },
        });
        self.update(session, update).await;
    }

    async fn state(&mut self, state: &str) {
        let update = json!({ "sessionUpdate": "state_update", "state": state });
        self.update("s", update).await;
    }

    async fn hear(&mut self, message: &str, text: &str) {
        let update = json!({
            "sessionUpdate": "user_message", "messageId": message,
            "content": [{ "type": "text", "text": text }],
        });
        self.update("s", update).await;
    }

    /// The agent asks for permission, and the host gets that.
    async fn ask(&mut self, id: u64, session: &str) {
        let ask = json!({ "id": id, "method": "session/request_permission", "params": {
            "sessionId": session,
            "options": [
                { "optionId": "yes", "kind": "allow_once" },
                { "optionId": "never", "kind": "reject_always" },
                { "optionId": "no", "kind": "reject_once" },
            ],
        } });
        send(&self.agent, ask.clone());
        assert_eq!(next(&mut self.host).await, ask);
    }

    fn host_says(&self, id: u64, option: &str) {
        send(&self.host, json!({ "id": id, "result": chosen(option) }));
    }

    fn host_cannot(&self, id: u64) {
        let error = json!({ "code": -32603, "message": "nobody" });
        send(&self.host, json!({ "id": id, "error": error }));
    }

    async fn look(&self) -> Looker {
        let (channel, inside) = Channel::duplex();
        let hub = self.hub.clone();
        let mut looker = Looker {
            channel,
            _serving: smol::spawn(async move { hub.serve(inside).await }),
            count: 0,
        };
        let params = json!({
            "protocolVersion": 2, "info": { "name": "app", "version": "1" },
            "capabilities": { "elicitation": { "form": {} } },
        });
        let (_, about) = looker.ask("initialize", params).await;
        let can = json!({ "session": { "prompt": { "image": {} } } });
        assert_eq!(about["result"]["capabilities"], can);
        looker
    }
}

fn chosen(option: &str) -> Value {
    json!({ "outcome": { "outcome": "selected", "optionId": option } })
}

impl Looker {
    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.count += 1;
        let request = json!({ "id": self.count, "method": method, "params": params });
        send(&self.channel, request);
        self.count
    }

    /// What comes before the answer, and that.
    async fn ask(&mut self, method: &str, params: Value) -> (Vec<Value>, Value) {
        let id = self.request(method, params);
        let mut before = Vec::new();
        loop {
            let message = next(&mut self.channel).await;
            if message["id"] == id && message.get("method").is_none() {
                return (before, message);
            }
            before.push(message);
        }
    }

    /// Look at `s`. Returns the updates that this brings.
    async fn open(&mut self) -> Vec<Value> {
        let params = json!({ "sessionId": "s", "cwd": "/", "replayFrom": { "type": "start" } });
        let (before, answer) = self.ask("session/resume", params).await;
        assert_eq!(
            answer["result"]["configOptions"][0]["configId"], "model",
            "{answer}"
        );
        before
    }

    fn prompt(&mut self, text: &str) -> u64 {
        let prompt = json!([{ "type": "text", "text": text }]);
        self.request(
            "session/prompt",
            json!({ "sessionId": "s", "prompt": prompt }),
        )
    }
}

/// What somebody reads who gets these messages, a line for each message and tool call.
fn transcript(messages: &[Value]) -> Vec<String> {
    let mut lines: Vec<(String, String)> = Vec::new();
    for message in messages {
        let update = &message["params"]["update"];
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        let id = [&update["messageId"], &update["toolCallId"]];
        let Some(id) = id.into_iter().find_map(Value::as_str) else {
            continue;
        };
        let text = match &update["content"] {
            Value::Array(blocks) => text_of(blocks),
            block => text_of(std::slice::from_ref(block)),
        };
        let text = text + update["status"].as_str().unwrap_or_default();
        match lines.iter_mut().find(|(known, _)| known == id) {
            Some((_, line)) if kind.ends_with("_chunk") => line.push_str(&text),
            Some((_, line)) => *line = text,
            None => lines.push((id.to_owned(), text)),
        }
    }
    lines
        .into_iter()
        .map(|(id, text)| format!("{id}: {text}"))
        .collect()
}

#[test]
fn whoever_joins_during_a_turn_sees_all_of_it_once() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let mut first = wire.look().await;
        let mut seen = first.open().await;
        wire.hear("p", "Do it").await;
        wire.state("running").await;
        wire.say("s", "m", "Hel").await;
        wire.say("s", "m", "lo ").await;
        let call =
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t", "title": "Read" });
        wire.update("s", call).await;

        let mut second = wire.look().await;
        let mut seen_later = second.open().await;
        // Joined to what they belong to.
        assert_eq!(seen_later.len(), 5, "{seen_later:?}");
        let kinds: Vec<&Value> = seen_later
            .iter()
            .map(|it| &it["params"]["update"]["sessionUpdate"])
            .collect();
        assert_eq!(kinds[3..], ["replay_complete", "state_update"]);
        assert_eq!(seen_later[4]["params"]["update"]["state"], "running");

        wire.say("s", "m", "you").await;
        let done = json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t", "status": "completed" });
        wire.update("s", done).await;
        wire.state("idle").await;
        seen.extend(all(&mut first.channel));
        seen_later.extend(all(&mut second.channel));
        let wanted = ["p: Do it", "m: Hello you", "t: completed"];
        assert_eq!(transcript(&seen), wanted);
        assert_eq!(transcript(&seen_later), wanted);

        // One that leaves takes nothing with it.
        drop(first);
        let left = second
            .ask("session/close", json!({ "sessionId": "s" }))
            .await;
        assert_eq!(left.1["result"], json!({}));
        wire.say("s", "n", "On").await;
        assert_eq!(all(&mut second.channel), [] as [Value; 0]);
        assert_eq!(transcript(&second.open().await).last().unwrap(), "n: On");
    });
}

#[test]
fn the_first_answer_counts_and_the_others_are_withdrawn() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let (mut one, mut two) = (wire.look().await, wire.look().await);
        one.open().await;
        wire.ask(7, "s").await;
        let to_one = next(&mut one.channel).await;
        assert_eq!(to_one["params"]["sessionId"], "s");
        // Also for one who comes while it is open.
        two.open().await;
        let to_two = next(&mut two.channel).await;
        send(
            &two.channel,
            json!({ "id": to_two["id"], "result": chosen("never") }),
        );
        let answer = json!({ "id": 7, "result": chosen("never") });
        assert_eq!(next(&mut wire.agent).await, answer);
        let withdrawn =
            |id: &Value| json!({ "method": "$/cancel_request", "params": { "requestId": id } });
        assert_eq!(next(&mut one.channel).await, withdrawn(&to_one["id"]));
        assert_eq!(next(&mut wire.host).await, withdrawn(&json!(7)));
        // What the others say to it now is too late.
        send(
            &one.channel,
            json!({ "id": to_one["id"], "result": chosen("yes") }),
        );
        wire.host_cannot(7);

        wire.ask(8, "s").await;
        let to_one = next(&mut one.channel).await;
        wire.host_says(8, "yes");
        assert_eq!(
            next(&mut wire.agent).await,
            json!({ "id": 8, "result": chosen("yes") })
        );
        assert_eq!(next(&mut one.channel).await, withdrawn(&to_one["id"]));
        assert_eq!(
            next(&mut two.channel).await["method"],
            "session/request_permission"
        );
        assert_eq!(next(&mut two.channel).await["method"], "$/cancel_request");

        // The agent takes one back.
        wire.ask(9, "s").await;
        send(&wire.agent, withdrawn(&json!(9)));
        assert_eq!(next(&mut wire.host).await, withdrawn(&json!(9)));
        assert_eq!(next(&mut wire.agent).await["error"]["code"], -32800);
        for looker in [&mut one, &mut two] {
            next(&mut looker.channel).await;
            assert_eq!(
                next(&mut looker.channel).await["method"],
                "$/cancel_request"
            );
        }
    });
}

#[test]
fn who_cannot_answer_has_not_answered() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let refused = |id: u64| json!({ "id": id, "result": chosen("no") });
        // Nobody else is there.
        wire.ask(1, "s").await;
        wire.host_cannot(1);
        assert_eq!(next(&mut wire.agent).await, refused(1));

        let mut looker = wire.look().await;
        looker.open().await;
        wire.ask(2, "s").await;
        let asked = next(&mut looker.channel).await;
        wire.host_cannot(2);
        send(
            &looker.channel,
            json!({ "id": asked["id"], "result": chosen("yes") }),
        );
        assert_eq!(
            next(&mut wire.agent).await,
            json!({ "id": 2, "result": chosen("yes") })
        );

        // All have failed.
        wire.ask(3, "s").await;
        let asked = next(&mut looker.channel).await;
        send(
            &looker.channel,
            json!({ "id": asked["id"], "error": { "code": -32601, "message": "?" } }),
        );
        wire.host_cannot(3);
        assert_eq!(next(&mut wire.agent).await, refused(3));

        // The last who could leaves.
        wire.ask(4, "s").await;
        wire.host_cannot(4);
        next(&mut looker.channel).await;
        drop(looker);
        assert_eq!(next(&mut wire.agent).await, refused(4));

        // Who has the list sees that it waits, and can come.
        let (watcher, inside) = Channel::duplex();
        let lobby = Arc::clone(&wire.lobby);
        let watching = smol::spawn(async move { lobby.serve(inside).await });
        let mut watcher = Looker {
            channel: watcher,
            _serving: watching,
            count: 0,
        };
        watcher.ask("initialize", json!({})).await;
        wire.ask(5, "s").await;
        wire.host_cannot(5);
        let state = |message: &Value| message["_meta"]["agentpool"]["state"].clone();
        let told = next(&mut watcher.channel).await;
        assert_eq!(state(&told["params"]["update"]), "waiting");
        let mut looker = wire.look().await;
        looker.open().await;
        let asked = next(&mut looker.channel).await;
        send(
            &looker.channel,
            json!({ "id": asked["id"], "result": chosen("yes") }),
        );
        assert_eq!(
            next(&mut wire.agent).await,
            json!({ "id": 5, "result": chosen("yes") })
        );

        drop(looker);
        wire.ask(6, "s").await;
        wire.host_cannot(6);
        drop(watcher);
        assert_eq!(next(&mut wire.agent).await, refused(6));

        // The host cancels the turn: nobody else has to answer then.
        let mut looker = wire.look().await;
        looker.open().await;
        wire.ask(7, "s").await;
        wire.host_cannot(7);
        next(&mut looker.channel).await;
        send(
            &wire.host,
            json!({ "method": "session/cancel", "params": { "sessionId": "s" } }),
        );
        let cancelled = json!({ "outcome": { "outcome": "cancelled" } });
        assert_eq!(
            next(&mut wire.agent).await,
            json!({ "id": 7, "result": cancelled })
        );
        assert_eq!(
            next(&mut looker.channel).await["method"],
            "$/cancel_request"
        );
    });
}

#[test]
fn a_form_goes_to_those_who_know_forms_and_names_the_session() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let mut looker = wire.look().await;
        looker.open().await;
        let prompt = json!({ "sessionId": "s", "prompt": [] });
        let taken = json!({ "messageId": "p" });
        wire.host_asks(3, "session/prompt", prompt, taken).await;
        // A link is nothing for this one.
        for (id, mode) in [(1, "url"), (2, "form")] {
            let params = json!({ "requestId": 3, "mode": mode, "message": "Which?" });
            send(
                &wire.agent,
                json!({ "id": id, "method": "elicitation/create", "params": params }),
            );
            assert_eq!(next(&mut wire.host).await["params"], params);
        }
        let asked = next(&mut looker.channel).await;
        let params = json!({ "sessionId": "s", "mode": "form", "message": "Which?" });
        assert_eq!(asked["params"], params);
        wire.host_cannot(1);
        let declined = json!({ "id": 1, "result": { "action": "decline" } });
        assert_eq!(next(&mut wire.agent).await, declined);
    });
}

#[test]
fn what_viewers_want_goes_to_the_host() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let mut looker = wire.look().await;
        let refused = looker
            .ask("session/prompt", json!({ "sessionId": "s", "prompt": [1] }))
            .await;
        assert_eq!(refused.1["error"]["code"], -32602);
        for method in ["session/new", "session/delete", "auth/login"] {
            let refused = looker.ask(method, json!({ "sessionId": "s" })).await;
            assert_eq!(refused.1["error"]["code"], -32601, "{method}");
        }
        looker.open().await;

        // A prompt whose ID the host knows.
        let id = looker.prompt("Go on");
        let demand = wire.demands.recv().await.unwrap();
        assert_eq!(
            (&*demand.agent, &*demand.session, &*demand.client),
            ("codex", "s", "app")
        );
        demand.done(Some("p1".into()));
        assert_eq!(
            next(&mut looker.channel).await,
            json!({ "id": id, "result": { "messageId": "p1" } })
        );

        // One that it only knows the agent to have, before and after the agent repeats it.
        wire.hear("p2", "Stop").await;
        for (message, is_repeated) in [("p3", true), ("p4", false)] {
            all(&mut looker.channel);
            let id = looker.prompt("Stop");
            let demand = wire.demands.recv().await.unwrap();
            if is_repeated {
                wire.hear(message, "Stop").await;
                demand.done(None);
            } else {
                demand.done(None);
                wire.hear(message, "Stop").await;
            }
            assert_eq!(next(&mut looker.channel).await["method"], "session/update");
            let answer = json!({ "id": id, "result": { "messageId": message } });
            assert_eq!(next(&mut looker.channel).await, answer);
        }

        // Taken back.
        let id = looker.prompt("Never mind");
        let demand = wire.demands.recv().await.unwrap();
        let params = json!({ "requestId": id });
        send(
            &looker.channel,
            json!({ "method": "$/cancel_request", "params": params }),
        );
        assert_eq!(demand.withdrawn().await, Withdrawn::Cancelled);
        demand.drop_it();
        assert_eq!(next(&mut looker.channel).await["error"]["code"], -32800);

        send(
            &looker.channel,
            json!({ "method": "session/cancel", "params": { "sessionId": "s" } }),
        );
        assert_eq!(wire.demands.recv().await.unwrap().what, Wanted::Cancel);

        // An option, which all see.
        let params = json!({ "sessionId": "s", "configId": "model", "value": "large" });
        let id = looker.request("session/set_config_option", params.clone());
        let demand = wire.demands.recv().await.unwrap();
        let options = json!([{ "configId": "model", "currentValue": "large" }]);
        let done = json!({ "configOptions": options });
        wire.host_asks(5, "session/set_config_option", params, done.clone())
            .await;
        demand.done(None);
        let told = next(&mut looker.channel).await;
        assert_eq!(told["params"]["update"]["configOptions"], options);
        assert_eq!(
            next(&mut looker.channel).await,
            json!({ "id": id, "result": done })
        );

        // Of a subagent, straight to the agent.
        let update = json!({ "sessionUpdate": "subagent_update", "sessionId": "child" });
        wire.update("s", update).await;
        wire.say("child", "c", "Hi").await;
        assert_eq!(transcript(&all(&mut looker.channel)), ["c: Hi"]);
        let cancel = json!({ "method": "session/cancel", "params": { "sessionId": "child" } });
        send(&looker.channel, cancel.clone());
        assert_eq!(next(&mut wire.agent).await, cancel);
        let params = json!({ "sessionId": "child", "toolCallId": "t" });
        let id = looker.request("tool_call/cancel", params);
        let request = next(&mut wire.agent).await;
        send(&wire.agent, json!({ "id": request["id"], "result": {} }));
        assert_eq!(
            next(&mut looker.channel).await,
            json!({ "id": id, "result": {} })
        );
        // Its questions are the session's.
        wire.ask(9, "child").await;
        assert_eq!(
            next(&mut looker.channel).await["params"]["sessionId"],
            "child"
        );
    });
}

#[test]
fn what_was_shown_outlives_the_process() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let mut looker = wire.look().await;
        looker.open().await;
        wire.state("running").await;
        wire.say("s", "m", "Hello").await;
        wire.ask(1, "s").await;
        let (host, agent, process) = Wire::process(&wire.hub);
        (wire.host, wire.agent, wire._process) = (host, agent, process);
        let mut seen = Vec::new();
        while seen
            .last()
            .is_none_or(|it: &Value| it["params"]["update"]["state"] != "idle")
        {
            seen.push(next(&mut looker.channel).await);
        }
        assert_eq!(seen[seen.len() - 2]["method"], "$/cancel_request");
        assert_eq!(
            seen.last().unwrap()["params"]["update"]["stopReason"],
            "error"
        );
        let refused = looker
            .ask("terminal/cancel", json!({ "sessionId": "s" }))
            .await;
        assert_eq!(refused.1["error"]["message"], "The agent has ended.");

        // The next process repeats what is known, which only the host needs.
        let params = json!({ "sessionId": "s", "cwd": "/work", "replayFrom": { "type": "start" } });
        send(
            &wire.host,
            json!({ "id": 1, "method": "session/resume", "params": params }),
        );
        next(&mut wire.agent).await;
        wire.say("s", "other", "Hello").await;
        send(&wire.agent, json!({ "id": 1, "result": {} }));
        next(&mut wire.host).await;
        wire.say("s", "n", "Again").await;
        assert_eq!(transcript(&all(&mut looker.channel)), ["n: Again"]);
        let mut later = wire.look().await;
        assert_eq!(transcript(&later.open().await), ["m: Hello", "n: Again"]);

        // One from before this server began is new here.
        let params = json!({ "sessionId": "old", "cwd": "/old" });
        send(
            &wire.host,
            json!({ "id": 2, "method": "session/resume", "params": params }),
        );
        next(&mut wire.agent).await;
        wire.say("old", "o", "Long ago").await;
        send(&wire.agent, json!({ "id": 2, "result": {} }));
        next(&mut wire.host).await;
        assert_eq!(wire.lobby.list().len(), 1);
        wire.hub.started("old", Start::default());
        let sessions = wire.lobby.list();
        assert_eq!(sessions[0].session, "old");
        assert_eq!(sessions[1].client.as_deref(), Some("claude-code"));
        assert_eq!(sessions[1].title, "Look at it");
    });
}

/// Whether its viewer takes `demand` back.
async fn is_withdrawn(demand: &Demand) -> bool {
    or(
        async {
            demand.withdrawn().await;
            true
        },
        async {
            smol::Timer::after(Duration::from_millis(200)).await;
            false
        },
    )
    .await
}

#[test]
fn a_session_that_had_to_make_room_comes_back() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        for number in 0..MAX_SESSIONS {
            let id = format!("other-{number}");
            let opened = json!({ "sessionId": id });
            let params = json!({ "cwd": "/work" });
            wire.host_asks(100 + number as u64, "session/new", params, opened)
                .await;
            wire.hub.started(&id, Start::default());
        }
        let is_listed = |wire: &Wire| wire.lobby.list().iter().any(|it| it.session == "s");
        assert!(!is_listed(&wire));
        assert_eq!(wire.lobby.list().len(), MAX_SESSIONS);
        // Nobody can find it, so nobody can answer.
        let (watcher, inside) = Channel::duplex();
        let lobby = Arc::clone(&wire.lobby);
        let _watching = smol::spawn(async move { lobby.serve(inside).await });
        while !wire.lobby.watchers.are_there() {
            smol::Timer::after(Duration::from_millis(1)).await;
        }
        wire.ask(1, "s").await;
        wire.host_cannot(1);
        let refused = json!({ "id": 1, "result": chosen("no") });
        assert_eq!(next(&mut wire.agent).await, refused);
        // The host still has it open.
        wire.hub.started("s", Start::default());
        assert!(is_listed(&wire));
        wire.hear("p", "Go on").await;
        let mut looker = wire.look().await;
        assert_eq!(transcript(&looker.open().await), ["p: Go on"]);
        drop(watcher);
    });
}

#[test]
fn a_cancel_settles_a_question_that_the_host_is_about_to_leave() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let mut looker = wire.look().await;
        looker.open().await;
        wire.ask(1, "s").await;
        let cancel = json!({ "method": "session/cancel", "params": { "sessionId": "s" } });
        send(&wire.host, cancel.clone());
        // Too late, as the cancel was faster.
        wire.host_cannot(1);
        let mut got = [next(&mut wire.agent).await, next(&mut wire.agent).await];
        got.sort_by_key(|it| it["method"].is_string());
        let cancelled = json!({ "outcome": { "outcome": "cancelled" } });
        assert_eq!(got, [json!({ "id": 1, "result": cancelled }), cancel]);
    });
}

#[test]
fn a_prompt_that_is_sent_again_is_one() {
    smol::block_on(async {
        let wire = Wire::new().await;
        let prompt = json!({
            "sessionId": "s", "prompt": [{ "type": "text", "text": "Go" }], "idempotencyKey": "k",
        });
        let mut one = wire.look().await;
        one.open().await;
        one.request("session/prompt", prompt.clone());
        let demand = wire.demands.recv().await.unwrap();
        // Its connection is lost.
        drop(one);
        let mut two = wire.look().await;
        two.open().await;
        let id = two.request("session/prompt", prompt.clone());
        assert!(two.ask("session/list", json!({})).await.0.is_empty());
        assert!(wire.demands.try_recv().is_err());
        demand.done(Some("p".into()));
        let taken = json!({ "messageId": "p" });
        let answer = json!({ "id": id, "result": taken });
        assert_eq!(next(&mut two.channel).await, answer);
        let again = two.ask("session/prompt", prompt.clone()).await;
        assert_eq!(again.1["result"], taken);
        assert!(wire.demands.try_recv().is_err());

        // One that was refused can be tried again.
        let mut other = prompt;
        other["idempotencyKey"] = json!("other");
        for _ in 0..2 {
            two.request("session/prompt", other.clone());
            wire.demands.recv().await.unwrap().refuse("not now");
            let refused = next(&mut two.channel).await;
            assert_eq!(refused["error"]["message"], "not now");
        }
    });
}

#[test]
fn who_cancels_or_closes_takes_back_own_prompts() {
    smol::block_on(async {
        let wire = Wire::new().await;
        let (mut one, mut two) = (wire.look().await, wire.look().await);
        one.open().await;
        two.open().await;
        for method in ["session/cancel", "session/close"] {
            one.prompt("Mine");
            let mine = wire.demands.recv().await.unwrap();
            two.prompt("Theirs");
            let theirs = wire.demands.recv().await.unwrap();
            let params = json!({ "sessionId": "s" });
            if method == "session/close" {
                one.request(method, params);
            } else {
                send(&one.channel, json!({ "method": method, "params": params }));
                assert_eq!(wire.demands.recv().await.unwrap().what, Wanted::Cancel);
            }
            assert!(is_withdrawn(&mine).await, "{method}");
            assert!(!is_withdrawn(&theirs).await, "{method}");
        }
        // A connection that is lost takes nothing back.
        two.prompt("Still");
        let still = wire.demands.recv().await.unwrap();
        drop(two);
        assert!(!is_withdrawn(&still).await);
    });
}

#[test]
fn a_prompt_that_nobody_can_read_is_refused() {
    smol::block_on(async {
        let wire = Wire::new().await;
        let mut looker = wire.look().await;
        looker.open().await;
        let text = json!({ "type": "text", "text": "Go" });
        for (prompt, key) in [
            (json!([1]), json!("k")),
            (json!([text, 1]), json!("k")),
            (json!([]), json!("k")),
            (json!([text]), json!("x".repeat(256))),
        ] {
            let params = json!({ "sessionId": "s", "prompt": prompt, "idempotencyKey": key });
            let refused = looker.ask("session/prompt", params).await;
            assert_eq!(refused.1["error"]["code"], -32602, "{prompt}");
        }
        assert!(wire.demands.try_recv().is_err());
    });
}

#[test]
fn who_takes_too_little_is_disconnected() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        for id in 0..7 {
            wire.say("s", &id.to_string(), &"x".repeat(1_000_000)).await;
        }
        let mut looker = wire.look().await;
        let params = json!({ "sessionId": "s", "cwd": "/", "replayFrom": { "type": "start" } });
        for _ in 0..5 {
            looker.open().await;
        }
        assert!(!looker._serving.is_finished(), "it reads");
        for _ in 0..20 {
            looker.request("session/resume", params.clone());
        }
        let ended = async {
            looker._serving.await;
            true
        };
        let waited = async {
            smol::Timer::after(PATIENCE).await;
            false
        };
        assert!(or(ended, waited).await);
    });
}

#[test]
fn what_follows_a_repeated_past_is_new() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        wire.hear("p", "Go").await;
        let mut looker = wire.look().await;
        looker.open().await;
        let (host, agent, process) = Wire::process(&wire.hub);
        (wire.host, wire.agent, wire._process) = (host, agent, process);
        let params = json!({ "sessionId": "s", "cwd": "/work", "replayFrom": { "type": "start" } });
        send(
            &wire.host,
            json!({ "id": 1, "method": "session/resume", "params": params }),
        );
        next(&mut wire.agent).await;
        wire.hear("other", "Go").await;
        wire.update("s", json!({ "sessionUpdate": "replay_complete" }))
            .await;
        wire.state("running").await;
        wire.say("s", "n", "On its own").await;
        let mut seen = vec![next(&mut looker.channel).await];
        assert_eq!(seen[0]["params"]["update"]["state"], "running");
        seen.push(next(&mut looker.channel).await);
        send(&wire.agent, json!({ "id": 1, "result": {} }));
        next(&mut wire.host).await;
        assert_eq!(transcript(&seen), ["n: On its own"]);
        let mut later = wire.look().await;
        let seen = later.open().await;
        assert_eq!(transcript(&seen), ["p: Go", "n: On its own"]);
        assert_eq!(seen.last().unwrap()["params"]["update"]["state"], "running");
    });
}

#[test]
fn what_a_question_says_of_its_tool_call_is_kept() {
    smol::block_on(async {
        let mut wire = Wire::new().await;
        let call =
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t", "kind": "execute" });
        wire.update("s", call).await;
        // Antigravity names the kind of an update in it, that of v1.
        let call =
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "rm -rf build" });
        let ask = json!({ "id": 1, "method": "session/request_permission", "params": {
            "sessionId": "s", "options": [], "subject": { "type": "tool_call", "toolCall": call },
        } });
        send(&wire.agent, ask);
        next(&mut wire.host).await;
        wire.host_says(1, "yes");
        next(&mut wire.agent).await;
        let mut later = wire.look().await;
        let seen = later.open().await;
        let known = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "t", "kind": "execute",
            "title": "rm -rf build",
        });
        assert_eq!(seen[0]["params"]["update"], known);
    });
}

#[test]
fn a_replay_stays_small() {
    let mut replay = Replay::default();
    let add = |replay: &mut Replay, update: Value| replay.add("s", update.as_object().unwrap());
    let chunk = |id: &str, text: &str| {
        let content = json!({ "type": "text", "text": text });
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": id, "content": content })
    };
    for _ in 0..1000 {
        add(&mut replay, chunk("a", "word "));
    }
    let image = json!({ "type": "image", "data": "x" });
    let update =
        json!({ "sessionUpdate": "agent_message_chunk", "messageId": "a", "content": image });
    add(&mut replay, update);
    add(&mut replay, chunk("a", "after"));
    let output =
        json!({ "sessionUpdate": "terminal_output_chunk", "terminalId": "t", "data": "eA==" });
    add(&mut replay, output.clone());
    add(&mut replay, output);
    let updates: Vec<Value> = replay.updates().map(|(_, it)| json!(it)).collect();
    // Bytes are not joined.
    assert_eq!(updates.len(), 3);
    let blocks = updates[0]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["text"].as_str().unwrap().len(), 5000);
    assert_eq!(
        (&blocks[1], &blocks[2]["text"]),
        (&image_of("x"), &json!("after"))
    );

    let long = "x".repeat(1_000_000);
    for id in 0..20 {
        add(&mut replay, chunk(&id.to_string(), &long));
    }
    assert!(replay.bytes() <= 8_000_000);
    // One of those that are gone goes on.
    add(&mut replay, chunk("0", "more"));
    add(&mut replay, chunk("19", "more"));
    let updates: Vec<&Update> = replay.updates().map(|(_, it)| it).collect();
    assert_eq!(updates.last().unwrap()["messageId"], "0");
    assert_eq!(
        updates[0]["content"][0]["text"].as_str().unwrap().len(),
        1_000_000
    );
    let last = &updates[updates.len() - 2]["content"][0]["text"];
    assert_eq!(last.as_str().unwrap().len(), 1_000_004);
}

fn image_of(data: &str) -> Value {
    json!({ "type": "image", "data": data })
}
