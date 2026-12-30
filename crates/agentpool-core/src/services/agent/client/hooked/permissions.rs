//! Permission requests that are answered in place of the user, as `"permissions": "allow"` of the agent in
//! `agents.json` says. Hooks have looked at them before.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_client_protocol::RawJsonRpcMessage;
use serde_json::{Value, json};

use super::state::{State, params, text};
use crate::services::agent::profiles::{AgentProfilesFile, Permissions};

/// What the prompt that runs in a session has of its own, shared with who gives the prompts.
#[derive(Debug, Clone, Default)]
pub struct PromptPermissions(Arc<Mutex<HashMap<String, OfPrompt>>>);

#[derive(Debug, Default)]
struct OfPrompt {
    /// The user is asked, whatever the file says.
    asks: bool,
    allowed: Arc<AtomicUsize>,
}

impl PartialEq for PromptPermissions {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PromptPermissions {}

impl PromptPermissions {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, OfPrompt>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next prompt of `session` begins. What is allowed for it is counted in `allowed`.
    pub fn begin(&self, session: &str, asks: bool, allowed: Arc<AtomicUsize>) {
        let prompt = OfPrompt { asks, allowed };
        self.lock().insert(session.to_owned(), prompt);
    }

    /// From now on the user is asked in the turn that runs.
    pub fn ask(&self, session: &str) {
        self.lock().entry(session.to_owned()).or_default().asks = true;
    }
}

pub(super) struct Allowing {
    /// Read for each request, so that a change counts at once.
    agents: PathBuf,
    /// The ID of its profile.
    agent: Option<String>,
    prompts: PromptPermissions,
    /// Tool calls that change the agent's mode, by session: to approve a plan is a choice. A request need
    /// not repeat what kind of call it is about.
    choices: HashSet<(String, String)>,
    /// Sessions whose turn was cancelled, until their next prompt.
    cancelled: HashSet<String>,
}

impl Allowing {
    pub(super) fn new(agents: PathBuf, agent: Option<String>, prompts: PromptPermissions) -> Self {
        Self {
            agents,
            agent,
            prompts,
            choices: HashSet::new(),
            cancelled: HashSet::new(),
        }
    }

    pub(super) fn cancelled(&mut self, session: &str) {
        self.cancelled.insert(session.to_owned());
    }

    /// Learn from a message that goes on to the other side.
    pub(super) fn passed(&mut self, state: &State, message: &RawJsonRpcMessage) {
        let Some(params) = params(message) else {
            return;
        };
        let session = text(params, "sessionId").unwrap_or_default();
        match message {
            RawJsonRpcMessage::Request(request) if &*request.method == "session/prompt" => {
                self.cancelled.retain(|it| state.root(it) != session);
            }
            RawJsonRpcMessage::Notification(notification)
                if &*notification.method == "session/update" =>
            {
                let update = &params["update"];
                if update["kind"] == "switch_mode"
                    && let Some(call) = update["toolCallId"].as_str()
                {
                    self.choices.insert((session, call.to_owned()));
                }
            }
            _ => {}
        }
    }

    /// The answer to `message`, if it is a permission request that the user need not see.
    pub(super) fn answer(&self, state: &State, message: &RawJsonRpcMessage) -> Option<Value> {
        let RawJsonRpcMessage::Request(request) = message else {
            return None;
        };
        if &*request.method != "session/request_permission" {
            return None;
        }
        let params = params(message)?;
        let session = text(params, "sessionId")?;
        let call = &params.get("subject")?["toolCall"];
        let call_id = call["toolCallId"].as_str().unwrap_or_default();
        let is_choice = call["kind"] == "switch_mode"
            || self
                .choices
                .contains(&(session.clone(), call_id.to_owned()));
        let is_cancelled = state
            .with_parents(&session)
            .any(|it| self.cancelled.contains(it));
        if is_choice || is_cancelled {
            return None;
        }
        let option = the_yes(params.get("subject")?, params.get("options")?.as_array()?)?;
        if !allows(&self.agents, self.agent.as_deref()?) {
            return None;
        }
        let mut prompts = self.prompts.lock();
        let prompt = prompts.entry(state.root(&session).to_owned()).or_default();
        if prompt.asks {
            return None;
        }
        prompt.allowed.fetch_add(1, Ordering::Relaxed);
        Some(json!({ "outcome": { "outcome": "selected", "optionId": option } }))
    }
}

/// The option that means yes, once if possible. `None` if this does not look like a question for yes or no:
/// agents also have the user choose with these.
fn the_yes<'a>(subject: &Value, options: &'a [Value]) -> Option<&'a Value> {
    let of = |kind: &str| {
        let options = options.iter().filter(|option| option["kind"] == kind);
        options.collect::<Vec<_>>()
    };
    let can_refuse = !of("reject_once").is_empty() || !of("reject_always").is_empty();
    let is_known = subject["type"] == "tool_call" || subject["type"] == "command";
    if !can_refuse || !is_known {
        return None;
    }
    match (&of("allow_once")[..], &of("allow_always")[..]) {
        ([yes], _) | ([], [yes]) => Some(&yes["optionId"]),
        _ => None,
    }
}

fn allows(agents: &Path, id: &str) -> bool {
    let file = std::fs::read(agents).ok();
    let file = file.and_then(|file| serde_json::from_slice::<AgentProfilesFile>(&file).ok());
    file.is_some_and(|file| {
        let mut agents = file.agents.iter();
        agents.any(|it| it.id == id && it.permissions == Permissions::Allow)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_question_for_yes_or_no_has_a_yes() {
        let yes = |subject: &str, kinds: &[&str]| {
            let options = kinds.iter().enumerate();
            let options: Vec<_> = options
                .map(|(id, kind)| json!({ "optionId": id, "kind": kind }))
                .collect();
            the_yes(&json!({ "type": subject }), &options).cloned()
        };
        let (once, always, no) = ("allow_once", "allow_always", "reject_once");
        assert_eq!(
            yes("tool_call", &[always, always, once, no]),
            Some(json!(2))
        );
        assert_eq!(yes("command", &[no, always]), Some(json!(1)));
        for unclear in [&[once, once, no][..], &[always, always, no], &[once], &[no]] {
            assert_eq!(yes("tool_call", unclear), None, "{unclear:?}");
        }
        assert_eq!(yes("_other", &[once, no]), None);
    }
}
