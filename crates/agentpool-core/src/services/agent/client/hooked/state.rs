//! What is known around a message: an update of a tool call can have only its ID and status, text
//! comes in chunks, and a response does not name its method.

use std::collections::{HashMap, HashSet};

use agent_client_protocol::{RawJsonRpcId, RawJsonRpcMessage, RawJsonRpcParams};
use serde_json::{Map, Value, json};

use super::Side;

pub(super) struct State {
    agent: Value,
    /// Whether the hooks want to know all this. Without them, only what can't be told later is kept:
    /// a hook can be added at any time.
    is_wanted: bool,
    /// Those not answered yet, by who asked.
    requests: HashMap<(Side, RawJsonRpcId), Value>,
    /// The folders of the sessions.
    folders: HashMap<String, Value>,
    /// Sessions whose past the agent repeats, as it was asked to.
    replaying: HashSet<String>,
    /// The sessions of subagents, with the one that each belongs to.
    parents: HashMap<String, String>,
    /// By session and ID, with all updates merged.
    tools: HashMap<(String, String), Value>,
    turns: HashMap<String, Turn>,
    /// How many there were in each session.
    turn_counts: HashMap<String, u64>,
}

struct Turn {
    number: u64,
    /// The agent works on it. Before that, an `idle` is old news.
    begun: bool,
    /// What the agent says, by message.
    texts: Vec<(Value, String)>,
}

/// What a message is about.
#[derive(Default)]
pub(super) struct About {
    pub(super) session: Option<String>,
    /// The request it is the response to.
    request: Option<Value>,
    /// The request that is cancelled with it.
    pub(super) cancels: Option<RawJsonRpcId>,
}

impl State {
    pub(super) fn new(agent: Value) -> Self {
        Self {
            agent,
            is_wanted: false,
            requests: HashMap::new(),
            folders: HashMap::new(),
            replaying: HashSet::new(),
            parents: HashMap::new(),
            tools: HashMap::new(),
            turns: HashMap::new(),
            turn_counts: HashMap::new(),
        }
    }

    /// The turn of a session, while it goes on.
    pub(super) fn turn(&self, session: &str) -> Option<u64> {
        self.turns.get(session).map(|turn| turn.number)
    }

    /// The turn that a message belongs to: a prompt begins one if there is none.
    pub(super) fn turn_of(&self, session: &str, message: &RawJsonRpcMessage) -> Option<u64> {
        let is_prompt = matches!(message, RawJsonRpcMessage::Request(request)
            if &*request.method == "session/prompt");
        let next = || self.turn_counts.get(session).copied().unwrap_or_default() + 1;
        self.turn(session).or_else(|| is_prompt.then(next))
    }

    /// To be asked once for each message, as a request is only remembered until its response.
    pub(super) fn about(&mut self, from: Side, message: &RawJsonRpcMessage) -> About {
        let params = params(message);
        let session = params.and_then(|params| text(params, "sessionId"));
        match message {
            RawJsonRpcMessage::Response(response) => {
                let id = response.id().clone();
                let request = self.requests.remove(&(from.other(), id));
                let opened = result(message).and_then(|result| result["sessionId"].as_str());
                let asked = request.as_ref();
                let asked = asked.and_then(|it| it["params"]["sessionId"].as_str());
                About {
                    session: opened.or(asked).map(str::to_owned),
                    request,
                    cancels: None,
                }
            }
            RawJsonRpcMessage::Notification(it) if &*it.method == "$/cancel_request" => {
                let id = params.and_then(|params| params.get("requestId"));
                About {
                    cancels: id.and_then(|id| serde_json::from_value(id.clone()).ok()),
                    ..About::default()
                }
            }
            _ => About {
                session,
                ..About::default()
            },
        }
    }

    /// Learn from a message, and make what the hooks get, if it `is_wanted`. They get nothing of the
    /// past that an agent repeats.
    pub(super) fn arrived(
        &mut self,
        from: Side,
        message: &RawJsonRpcMessage,
        about: &About,
        is_wanted: bool,
    ) -> Option<Value> {
        self.is_wanted = is_wanted;
        let session = about.session.as_deref();
        let is_update = matches!(message, RawJsonRpcMessage::Notification(it)
            if &*it.method == "session/update");
        if is_update && let Some(session) = session {
            self.learn_parent(session, message);
        }
        let is_past = is_update && session.is_some_and(|session| self.is_replaying(session));
        if let Some(request) = &about.request {
            self.answered(session, request, result(message).is_some());
        }
        if !is_wanted {
            return None;
        }
        let mut turn_text = Value::Null;
        if is_update
            && let Some(session) = session
            && let Some(Value::Object(update)) = params(message).and_then(|it| it.get("update"))
        {
            self.tool_update(session, update, is_past);
            if !is_past {
                turn_text = self.turn_update(session, update);
            }
        }
        if is_past {
            return None;
        }
        let message = serde_json::to_value(message).unwrap_or_default();
        let request = about.request.as_ref().unwrap_or(&Value::Null);
        if let Some(session) = session
            && let Value::Object(call) = &message["params"]["subject"]["toolCall"]
        {
            self.merge_tool(session, call);
        }
        let tool = session.zip(tool_id(&message).or_else(|| tool_id(request)));
        let tool = tool.and_then(|(session, id)| {
            let id = (session.to_owned(), id.to_owned());
            self.tools.get(&id).cloned()
        });
        let session = session.map(|session| {
            let folder = self.folders.get(session);
            json!({ "id": session, "cwd": folder })
        });
        Some(json!({
            "from": match from { Side::Client => "client", Side::Agent => "agent" },
            "agent": self.agent,
            "session": session,
            "message": message,
            "request": request,
            "tool": tool,
            "text": turn_text,
        }))
    }

    fn learn_parent(&mut self, session: &str, message: &RawJsonRpcMessage) {
        let Some(update) = params(message).and_then(|params| params.get("update")) else {
            return;
        };
        if update["sessionUpdate"] == "subagent_update"
            && let Some(child) = update["sessionId"].as_str()
            // Neither known already nor one that `session` itself belongs to: that would be a circle.
            && !self.parents.contains_key(child)
            && self.root(session) != child
        {
            self.parents.insert(child.to_owned(), session.to_owned());
        }
    }

    /// `session`, the one that it works for as a subagent, and so on.
    pub(super) fn with_parents<'a>(
        &'a self,
        session: &'a str,
    ) -> impl Iterator<Item = &'a str> + use<'a> {
        let parent = |session: &&str| self.parents.get(*session).map(String::as_str);
        std::iter::successors(Some(session), parent)
    }

    /// The session that the subagent of `session` works for in the end, or itself.
    pub(super) fn root<'a>(&'a self, session: &'a str) -> &'a str {
        self.with_parents(session).last().unwrap_or(session)
    }

    /// Whether the agent repeats the past of a session, or of the one that its subagent works for.
    fn is_replaying(&self, session: &str) -> bool {
        let root = self.root(session);
        // Of a session that nobody has opened or announced, it is not known whose it is.
        let is_unknown = !self.folders.contains_key(root);
        self.replaying.contains(root) || is_unknown && !self.replaying.is_empty()
    }

    /// Learn from a message that goes on to the other side.
    pub(super) fn passed(&mut self, from: Side, message: &RawJsonRpcMessage) {
        let RawJsonRpcMessage::Request(request) = message else {
            return;
        };
        let params = params(message);
        let method = &*request.method;
        let session = params.and_then(|params| text(params, "sessionId"));
        let folder = params.and_then(|params| params.get("cwd"));
        if self.is_wanted || folder.is_some() || is_end(method) {
            let id = (from, request.id.clone());
            let message = serde_json::to_value(message).unwrap_or_default();
            self.requests.insert(id, message);
        }
        let (Side::Client, Some(session)) = (from, session) else {
            return;
        };
        match method {
            "session/resume" => {
                if let Some(folder) = folder {
                    self.folders.insert(session.clone(), folder.clone());
                }
                let past = params.and_then(|params| params.get("replayFrom"));
                if past.is_some_and(|past| !past.is_null()) {
                    self.replaying.insert(session);
                }
            }
            "session/prompt" if self.is_wanted => drop(self.open_turn(&session)),
            _ => {}
        }
    }

    /// `session` is that of the answer or else of the request.
    fn answered(&mut self, session: Option<&str>, request: &Value, is_ok: bool) {
        let method = request["method"].as_str().unwrap_or_default();
        let Some(session) = session else {
            return;
        };
        match method {
            "session/new" | "session/fork" if is_ok => {
                let folder = request["params"]["cwd"].clone();
                self.folders.insert(session.to_owned(), folder);
            }
            "session/resume" => {
                self.replaying.remove(session);
            }
            "session/prompt" => {
                if let Some(turn) = self.turns.get_mut(session) {
                    turn.begun |= is_ok;
                    if !turn.begun {
                        self.turns.remove(session);
                    }
                }
            }
            _ if is_ok && is_end(method) => {
                self.folders.remove(session);
                self.turns.remove(session);
                self.parents.retain(|_, parent| parent != session);
                self.tools.retain(|(of, _), _| of != session);
            }
            _ => {}
        }
    }

    fn open_turn(&mut self, session: &str) -> &mut Turn {
        self.turns.entry(session.to_owned()).or_insert_with(|| {
            let count = self.turn_counts.entry(session.to_owned()).or_default();
            *count += 1;
            Turn {
                number: *count,
                begun: false,
                texts: Vec::new(),
            }
        })
    }

    /// Returns the whole answer if this is the end of a turn.
    fn turn_update(&mut self, session: &str, update: &Map<String, Value>) -> Value {
        let is_text = |content: &Value| content["type"] == "text";
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        let id = update.get("messageId").cloned().unwrap_or_default();
        match kind.unwrap_or_default() {
            "agent_message_chunk" | "agent_message" => {
                // Without it, the text stays; `null` clears it.
                let Some(content) = update.get("content") else {
                    return Value::Null;
                };
                let blocks = match content {
                    Value::Array(blocks) => blocks.as_slice(),
                    Value::Null => &[],
                    block => std::slice::from_ref(block),
                };
                let turn = self.open_turn(session);
                turn.begun = true;
                let at = turn.texts.iter().rposition(|(it, _)| *it == id);
                let at = at.unwrap_or_else(|| {
                    turn.texts.push((id, String::new()));
                    turn.texts.len() - 1
                });
                let text = &mut turn.texts[at].1;
                // The whole message, and not one more chunk of it
                if !content.is_object() {
                    text.clear();
                }
                for block in blocks.iter().filter(|block| is_text(block)) {
                    text.push_str(block["text"].as_str().unwrap_or_default());
                }
            }
            "state_update" => match update.get("state").and_then(Value::as_str) {
                Some("running") => self.open_turn(session).begun = true,
                Some("idle") if self.turns.get(session).is_some_and(|turn| turn.begun) => {
                    let turn = self.turns.remove(session);
                    let texts = turn.into_iter().flat_map(|turn| turn.texts);
                    let texts = texts.map(|(_, text)| text).filter(|text| !text.is_empty());
                    return texts.collect::<Vec<_>>().join("\n\n").into();
                }
                _ => {}
            },
            _ => {}
        }
        Value::Null
    }

    fn tool_update(&mut self, session: &str, update: &Map<String, Value>, is_past: bool) {
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        let id = update.get("toolCallId").and_then(Value::as_str);
        match (kind.unwrap_or_default(), id) {
            ("tool_call_update", Some(id)) => {
                self.merge_tool(session, update);
                let id = (session.to_owned(), id.to_owned());
                if is_past && self.tools.get(&id).is_some_and(is_over) {
                    self.tools.remove(&id);
                }
            }
            ("tool_call_content_chunk", Some(id)) => {
                let content = update.get("content").cloned().unwrap_or_default();
                let tool = self.tool(session, id);
                match &mut tool["content"] {
                    Value::Array(all) => all.push(content),
                    none => *none = json!([content]),
                }
            }
            ("state_update", _) if update.get("state").is_some_and(|it| it == "idle") => {
                // Those that are over get no more updates in the next turn.
                self.tools
                    .retain(|(of, _), tool| of != session || !is_over(tool));
            }
            _ => {}
        }
    }

    fn tool(&mut self, session: &str, id: &str) -> &mut Value {
        let key = (session.to_owned(), id.to_owned());
        let new = || json!({ "toolCallId": id });
        self.tools.entry(key).or_insert_with(new)
    }

    fn merge_tool(&mut self, session: &str, update: &Map<String, Value>) {
        let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        let tool = self.tool(session, id);
        for (key, value) in update {
            if key != "sessionUpdate" {
                tool[key] = value.clone();
            }
        }
    }
}

fn is_end(method: &str) -> bool {
    ["session/close", "session/delete"].contains(&method)
}

fn is_over(tool: &Value) -> bool {
    ["completed", "failed", "cancelled"]
        .map(Value::from)
        .contains(&tool["status"])
}

/// The tool call that a message is about.
fn tool_id(message: &Value) -> Option<&str> {
    let params = &message["params"];
    let of_update = &params["update"]["toolCallId"];
    let subject = &params["subject"];
    let of_question = &subject["toolCall"]["toolCallId"];
    let of_command = &subject["toolCallId"];
    let ids = [of_update, of_question, of_command, &params["toolCallId"]];
    ids.into_iter().find_map(Value::as_str)
}

pub(super) fn params(message: &RawJsonRpcMessage) -> Option<&Map<String, Value>> {
    let params = match message {
        RawJsonRpcMessage::Request(request) => &request.params,
        RawJsonRpcMessage::Notification(notification) => &notification.params,
        RawJsonRpcMessage::Response(_) => return None,
    };
    match params {
        Some(RawJsonRpcParams::Object(params)) => Some(params),
        _ => None,
    }
}

fn result(message: &RawJsonRpcMessage) -> Option<&Value> {
    use agent_client_protocol::RawJsonRpcResponse::Result;
    match message {
        RawJsonRpcMessage::Response(Result { result, .. }) => Some(result),
        _ => None,
    }
}

pub(super) fn text(params: &Map<String, Value>, key: &str) -> Option<String> {
    params.get(key)?.as_str().map(str::to_owned)
}
