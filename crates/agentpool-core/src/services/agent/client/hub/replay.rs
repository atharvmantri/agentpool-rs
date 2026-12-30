//! What a session has shown so far, short: chunks are joined to their message, and updates merged into
//! what they update, as ACP's `session/update` says for each kind.

use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value, json};

/// Beyond it, the oldest updates go.
const MAX_BYTES: usize = 8_000_000;

pub(super) type Update = Map<String, Value>;

#[derive(Default)]
pub(super) struct Replay {
    entries: VecDeque<Entry>,
    /// The number of the first one that is still here.
    first: usize,
    /// The numbers of those that further updates belong to.
    known: HashMap<Key, usize>,
    bytes: usize,
    /// The prompts so far, those of subagents too.
    turns: usize,
}

struct Entry {
    session: String,
    update: Update,
    bytes: usize,
}

/// A session (or that of a subagent), the kind of update and its ID.
type Key = (String, &'static str, String);

impl Replay {
    pub(super) fn bytes(&self) -> usize {
        self.bytes
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many prompts there were, also those that are gone.
    pub(super) fn prompts(&self) -> usize {
        self.turns
    }

    /// The ID of a prompt with this text that came after the first `count`.
    pub(super) fn prompt_after(&self, count: usize, text: &str) -> Option<String> {
        let entries = self.entries.iter().rev();
        let prompts = entries.filter(|entry| entry.update["sessionUpdate"] == "user_message");
        let mut new = prompts.take(self.turns.saturating_sub(count));
        let found = new.find(|entry| {
            let blocks = entry.update.get("content").and_then(Value::as_array);
            blocks.is_some_and(|blocks| super::text_of(blocks) == text)
        });
        Some(found?.update["messageId"].as_str()?.to_owned())
    }

    /// Each with the session it is of.
    pub(super) fn updates(&self) -> impl DoubleEndedIterator<Item = (&str, &Update)> {
        let entries = self.entries.iter();
        entries.map(|entry| (entry.session.as_str(), &entry.update))
    }

    pub(super) fn add(&mut self, session: &str, update: &Update) {
        let text = |key: &str| update.get(key).and_then(Value::as_str).unwrap_or_default();
        let key = |kind, id: &str| (session.to_owned(), kind, id.to_owned());
        let message = text("messageId");
        match text("sessionUpdate") {
            "user_message_chunk" => self.append(key("user_message", message), update),
            "agent_message_chunk" => self.append(key("agent_message", message), update),
            "agent_thought_chunk" => self.append(key("agent_thought", message), update),
            "tool_call_content_chunk" => {
                self.append(key("tool_call_update", text("toolCallId")), update);
            }
            "user_message" => self.merge(key("user_message", message), update),
            "agent_message" => self.merge(key("agent_message", message), update),
            "agent_thought" => self.merge(key("agent_thought", message), update),
            "tool_call_update" => self.merge(key("tool_call_update", text("toolCallId")), update),
            "subagent_update" => self.merge(key("subagent_update", text("sessionId")), update),
            "session_info_update" => self.merge(key("session_info_update", ""), update),
            "state_update" => self.merge(key("state_update", ""), update),
            // One for each turn, which its statistics are made of.
            "usage_update" => {
                let turn = self.turns.to_string();
                self.merge(key("usage_update", &turn), update);
            }
            "plan_update" => {
                let plan = update.get("plan").and_then(|plan| plan["planId"].as_str());
                self.merge(key("plan_update", plan.unwrap_or_default()), update);
            }
            _ => self.push(None, session.to_owned(), update.clone()),
        }
        while self.bytes > MAX_BYTES && self.entries.len() > 1 {
            if let Some(entry) = self.entries.pop_front() {
                self.bytes -= entry.bytes;
                self.first += 1;
            }
        }
        // Not each time: it looks at all of them.
        if self.known.len() > 2 * self.entries.len() + 16 {
            self.known.retain(|_, number| *number >= self.first);
        }
    }

    fn push(&mut self, key: Option<Key>, session: String, update: Update) {
        if let Some(key) = key {
            self.turns += usize::from(key.1 == "user_message");
            self.known.insert(key, self.first + self.entries.len());
        }
        let bytes = update
            .iter()
            .map(|(key, value)| key.len() + size(value))
            .sum();
        self.bytes += bytes;
        self.entries.push_back(Entry {
            session,
            update,
            bytes,
        });
    }

    fn known(&mut self, key: &Key) -> Option<&mut Entry> {
        let index = self.known.get(key)?.checked_sub(self.first)?;
        self.entries.get_mut(index)
    }

    /// The fields that `update` has replace those before.
    fn merge(&mut self, key: Key, update: &Update) {
        let Some(entry) = self.known(&key) else {
            let session = key.0.clone();
            return self.push(Some(key), session, update.clone());
        };
        let mut grown = 0;
        let mut shrunk = 0;
        for (field, value) in update {
            grown += field.len() + size(value);
            if let Some(old) = entry.update.insert(field.clone(), value.clone()) {
                shrunk += field.len() + size(&old);
            }
        }
        entry.bytes = entry.bytes + grown - shrunk;
        self.bytes = self.bytes + grown - shrunk;
    }

    /// Add the content of a chunk to that of what it is one of.
    fn append(&mut self, key: Key, chunk: &Update) {
        let content = chunk.get("content").cloned().unwrap_or_default();
        let grown = size(&content);
        let Some(entry) = self.known(&key) else {
            let id = if key.1 == "tool_call_update" {
                "toolCallId"
            } else {
                "messageId"
            };
            let mut whole = Update::new();
            whole.insert("sessionUpdate".into(), json!(key.1));
            whole.insert(id.into(), json!(key.2));
            whole.insert("content".into(), json!([content]));
            let session = key.0.clone();
            return self.push(Some(key), session, whole);
        };
        match entry.update.get_mut("content") {
            Some(Value::Array(blocks)) => match blocks.last_mut() {
                Some(last) if is_plain_text(last) && is_plain_text(&content) => {
                    if let (Value::String(text), Some(more)) =
                        (&mut last["text"], content["text"].as_str())
                    {
                        text.push_str(more);
                    }
                }
                _ => blocks.push(content),
            },
            _ => {
                entry.update.insert("content".into(), json!([content]));
            }
        }
        entry.bytes += grown;
        self.bytes += grown;
    }
}

fn is_plain_text(block: &Value) -> bool {
    let fields = block.as_object();
    block["type"] == "text" && fields.is_some_and(|fields| fields.len() == 2)
}

/// About as many bytes as it takes.
pub(super) fn size(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len() + 24,
        Value::Array(items) => items.iter().map(size).sum::<usize>() + 24,
        Value::Object(fields) => {
            let fields = fields.iter();
            fields
                .map(|(key, value)| key.len() + size(value))
                .sum::<usize>()
                + 24
        }
        _ => 8,
    }
}
