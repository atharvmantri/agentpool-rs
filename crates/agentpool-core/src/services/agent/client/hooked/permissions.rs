//! Permission requests that are answered in place of the user, as `"permissions": "allow"` of the agent in
//! `agents.json` says.
//!
//! That takes that all is known: a turn runs that a prompt has begun, the session belongs to it, what kind of
//! tool call it is about, that the options are a yes and a no, that every hook had its say, and what the file says
//! of the agent that was started. If anything is missing, the user is asked, which does no harm.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use agent_client_protocol::RawJsonRpcMessage;
use serde_json::{Map, Value, json};

use super::state::{State, params, text};
use crate::services::agent::profiles::{AgentLaunchTarget, AgentProfilesFile, Permissions};

/// What tool calls can be for a yes, of the kinds in ACP. `switch_mode` is none: to approve a plan is a choice.
const KINDS: [&str; 9] = [
    "read", "edit", "delete", "move", "search", "execute", "think", "fetch", "other",
];

/// Whether requests in one turn can be allowed, and how many were. Once the user is to be asked, that stays.
#[derive(Debug, Default)]
pub struct Permit {
    asks: AtomicBool,
    allowed: AtomicUsize,
}

impl Permit {
    pub fn new(asks: bool) -> Self {
        let asks = asks.into();
        Self {
            asks,
            ..Self::default()
        }
    }

    pub fn ask(&self) {
        self.asks.store(true, Ordering::Relaxed);
    }

    pub fn asks(&self) -> bool {
        self.asks.load(Ordering::Relaxed)
    }

    pub fn allowed(&self) -> usize {
        self.allowed.load(Ordering::Relaxed)
    }
}

/// The permits of prompts that are on their way, by session.
#[derive(Debug, Clone, Default)]
pub struct Permits(Arc<Mutex<HashMap<String, Arc<Permit>>>>);

impl PartialEq for Permits {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Permits {}

impl Permits {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Arc<Permit>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For the turn of the next prompt in `session`.
    pub fn give(&self, session: &str, permit: Arc<Permit>) {
        self.lock().insert(session.to_owned(), permit);
    }

    pub fn take(&self, session: &str) -> Option<Arc<Permit>> {
        self.lock().remove(session)
    }
}

/// What a turn has while it runs. Dropped, nothing is allowed any more, also not what a hook still holds.
#[derive(Default)]
pub(super) struct Permitted {
    permit: Arc<Permit>,
    /// The kinds of its tool calls, as last told, by session and ID.
    kinds: HashMap<(String, String), String>,
}

impl Permitted {
    pub(super) fn new(permit: Arc<Permit>) -> Self {
        let kinds = HashMap::new();
        Self { permit, kinds }
    }

    /// Learn from an update of a tool call, or what a question tells of it.
    pub(super) fn learn(&mut self, session: &str, call: &Map<String, Value>) {
        if let (Some(id), Some(kind)) = (text(call, "toolCallId"), call.get("kind")) {
            let kind = kind.as_str().unwrap_or_default().to_owned();
            self.kinds.insert((session.to_owned(), id), kind);
        }
    }
}

impl Drop for Permitted {
    fn drop(&mut self) {
        self.permit.ask();
    }
}

/// The agent as it was started, and where its profile is.
pub(super) struct Started {
    pub(super) agents: PathBuf,
    pub(super) id: String,
    pub(super) target: AgentLaunchTarget,
}

impl Started {
    /// What the file says now. As at the start the first profile with the ID counts, and it has to be the same
    /// agent still.
    fn is_allowed(&self) -> bool {
        let file = std::fs::read(&self.agents).ok();
        let file = file.and_then(|file| serde_json::from_slice::<AgentProfilesFile>(&file).ok());
        let profile = file.and_then(|file| file.agents.into_iter().find(|it| it.id == self.id));
        profile.is_some_and(|it| {
            let target = it.to_launch_target().ok();
            it.permissions == Permissions::Allow
                && !it.disabled
                && target.as_ref() == Some(&self.target)
        })
    }
}

/// The answer to a permission request. It is made when the request comes, and again when it is given: all has to be
/// true still.
pub(super) struct Yes {
    option: Value,
    permit: Arc<Permit>,
    started: Arc<Started>,
}

impl Yes {
    /// As things are now, all but the hooks and the file.
    pub(super) fn to(
        message: &RawJsonRpcMessage,
        state: &State,
        started: Option<&Arc<Started>>,
    ) -> Option<Self> {
        if !is_question(message) {
            return None;
        }
        let params = params(message)?;
        let session = text(params, "sessionId")?;
        let subject = params.get("subject")?;
        let call = match subject["type"].as_str()? {
            "tool_call" => &subject["toolCall"]["toolCallId"],
            "command" => &subject["toolCallId"],
            _ => return None,
        };
        let turn = state.permitted(&session)?;
        let kind = turn.kinds.get(&(session, call.as_str()?.to_owned()))?;
        (!turn.permit.asks() && KINDS.contains(&kind.as_str())).then_some(())?;
        Some(Self {
            option: the_yes(params.get("options")?.as_array()?)?.clone(),
            permit: Arc::clone(&turn.permit),
            started: Arc::clone(started?),
        })
    }

    pub(super) async fn is_allowed(&self) -> bool {
        let started = Arc::clone(&self.started);
        smol::unblock(move || started.is_allowed()).await
    }

    /// The result for the agent, if `before` was for the same turn. Whoever cancels voids the permit first, so
    /// that is looked at last.
    pub(super) fn give(self, before: &Self) -> Option<Value> {
        if !Arc::ptr_eq(&self.permit, &before.permit) || self.permit.asks() {
            return None;
        }
        self.permit.allowed.fetch_add(1, Ordering::Relaxed);
        Some(json!({ "outcome": { "outcome": "selected", "optionId": self.option } }))
    }
}

pub(super) fn is_question(message: &RawJsonRpcMessage) -> bool {
    matches!(message, RawJsonRpcMessage::Request(request)
        if &*request.method == "session/request_permission")
}

/// The option that means yes, once if possible. `None` if this does not look like a question for yes or no:
/// agents also have the user choose with these.
fn the_yes(options: &[Value]) -> Option<&Value> {
    let of = |kind: &str| {
        let options = options.iter().filter(|option| option["kind"] == kind);
        options.collect::<Vec<_>>()
    };
    if of("reject_once").is_empty() && of("reject_always").is_empty() {
        return None;
    }
    match (&of("allow_once")[..], &of("allow_always")[..]) {
        ([yes], _) | ([], [yes]) => Some(&yes["optionId"]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_question_for_yes_or_no_has_a_yes() {
        let yes = |kinds: &[&str]| {
            let options = kinds.iter().enumerate();
            let options: Vec<_> = options
                .map(|(id, kind)| json!({ "optionId": id, "kind": kind }))
                .collect();
            the_yes(&options).cloned()
        };
        let (once, always, no) = ("allow_once", "allow_always", "reject_once");
        assert_eq!(yes(&[always, always, once, no]), Some(json!(2)));
        assert_eq!(yes(&[no, always]), Some(json!(1)));
        for unclear in [&[once, once, no][..], &[always, always, no], &[once], &[no]] {
            assert_eq!(yes(unclear), None, "{unclear:?}");
        }
    }
}
