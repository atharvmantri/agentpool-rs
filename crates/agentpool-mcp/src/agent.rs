//! One running agent: its connection, its sessions and the turns this server asks it for.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use agentpool_core::delegation::extract_turn_outcome;
use agentpool_core::secrets;
use agentpool_core::services::agent::{
    AgentEvent, AgentProfile, AgentRequest, ConfigCategoryUi, ConfigOptionKindUi, ConfigOptionUi,
    ConfigOptionValueUi, ConnectionStatus, QuotaPoolUi, SessionActivity, SessionSetupOptions,
    run_acp_worker,
};
use agentpool_core::thread::{ThreadEntry, ToolCallEntry};
use agentpool_core::workspace::HeadlessConnection;
use anyhow::{Context as _, Result, anyhow, bail};
use serde_json::Value;
use tokio::sync::watch;

use crate::questions::{Question, Reply};

/// Starting an agent can mean downloading it first.
const START_TIMEOUT: Duration = Duration::from_secs(180);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The quota comes without being asked for, right after the handshake.
const QUOTA_TIMEOUT: Duration = Duration::from_secs(3);

/// Who answers an agent's questions: gets the question and returns the client's `ElicitResult`,
/// or `None` when nobody can be asked.
pub trait User: Sync {
    fn ask(&self, agent: &str, question: &Question) -> impl Future<Output = Option<Value>> + Send;
    /// What the agent does right now.
    fn progress(&self, message: &str);
}

/// One prompt for an agent.
pub struct Prompt {
    pub text: String,
    pub cwd: PathBuf,
    /// Go on with this session instead of a new one.
    pub session: Option<String>,
    /// Session options to set first, by ID or category (`model`, `mode`, `thought_level`).
    pub options: BTreeMap<String, Value>,
}

/// What came of a [`Prompt`].
#[derive(Debug)]
pub struct Answer {
    pub session: String,
    pub text: String,
    /// Why the turn ended, unless it simply was done.
    pub stop_reason: Option<String>,
    pub failed: bool,
}

/// What an agent offers.
pub struct Offer {
    pub options: Vec<ConfigOptionUi>,
    pub quota: Option<Vec<QuotaPoolUi>>,
}

pub struct Agent {
    profile: AgentProfile,
    state: Arc<Mutex<State>>,
    changed: Arc<watch::Sender<()>>,
}

struct State {
    conn: HeadlessConnection,
    /// Sessions asked for, by request.
    created: HashMap<u64, Result<String, String>>,
    requests: u64,
    resumed: HashSet<String>,
    closed: Option<String>,
    options_loaded: bool,
    /// The turn running in a session.
    turns: HashMap<String, Turn>,
    /// The last error of a session outside its turn, e.g. of an option that could not be set.
    errors: HashMap<String, String>,
    /// Why the agent can't be used any more.
    over: Option<String>,
}

#[derive(Default)]
struct Turn {
    /// Set once the agent has taken the prompt: an `idle` before is about something else.
    begun: bool,
    end: Option<Result<Option<String>, String>>,
    questions: VecDeque<Question>,
}

impl Agent {
    /// Start the agent of `profile`. Returns at once; its answers wait until it is up.
    pub async fn start(profile: AgentProfile, cwd: &Path) -> Result<Self> {
        let mut request = AgentRequest::Connect {
            target: profile.to_launch_target()?,
            cwd: cwd.to_path_buf(),
            setup: SessionSetupOptions {
                defer_initial_session: true,
                secret_refs: profile.secret_refs(),
                ..Default::default()
            },
        };
        if secrets::has_secret_refs(&request) {
            request = tokio::task::spawn_blocking(move || {
                let store = secrets::store();
                secrets::resolve_request(&mut request, |location| {
                    store.get(&location.account()).ok().flatten()
                });
                request
            })
            .await?;
        }
        let AgentRequest::Connect { target, setup, .. } = request else {
            unreachable!("built above");
        };

        let (request_tx, request_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        smol::spawn(run_acp_worker(request_rx, event_tx)).detach();
        let mut conn = HeadlessConnection::new(1, &profile.name, cwd.to_path_buf(), request_tx);
        conn.connect(target, setup);

        let state = Arc::new(Mutex::new(State {
            conn,
            created: HashMap::new(),
            requests: 0,
            resumed: HashSet::new(),
            closed: None,
            options_loaded: false,
            turns: HashMap::new(),
            errors: HashMap::new(),
            over: None,
        }));
        let changed = Arc::new(watch::Sender::new(()));
        // Weak: the worker (and with it the agent) ends when this `Agent` is dropped.
        let (weak_state, weak_changed) = (Arc::downgrade(&state), Arc::downgrade(&changed));
        tokio::spawn(async move {
            while let Ok(event) = event_rx.recv().await {
                let (Some(state), Some(changed)) = (weak_state.upgrade(), weak_changed.upgrade())
                else {
                    break;
                };
                state.lock().expect("agent state").apply(event);
                changed.send_replace(());
            }
        });
        Ok(Self {
            profile,
            state,
            changed,
        })
    }

    pub fn profile(&self) -> &AgentProfile {
        &self.profile
    }

    /// Whether the agent has ended, or needs a login before it can be used.
    pub fn is_over(&self) -> bool {
        self.lock().over.is_some()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("agent state")
    }

    /// Wait until `ready` has a value, looking again after every event of the agent.
    async fn until<T>(&self, mut ready: impl FnMut(&mut State) -> Option<T>) -> Result<T> {
        let mut changed = self.changed.subscribe();
        loop {
            {
                let mut state = self.lock();
                if let Some(value) = ready(&mut state) {
                    return Ok(value);
                }
                if let Some(reason) = &state.over {
                    bail!("{}: {reason}", self.profile.name);
                }
            }
            changed.changed().await.context("the agent is gone")?;
        }
    }

    async fn within<T>(
        &self,
        limit: Duration,
        what: &str,
        ready: impl FnMut(&mut State) -> Option<T>,
    ) -> Result<T> {
        tokio::time::timeout(limit, self.until(ready))
            .await
            .map_err(|_| {
                anyhow!(
                    "{} did not {what} within {}s",
                    self.profile.name,
                    limit.as_secs()
                )
            })?
    }

    async fn connected(&self) -> Result<()> {
        self.within(START_TIMEOUT, "start", |state| {
            state.conn.is_connected().then_some(())
        })
        .await
    }

    /// The options of a session in `cwd` (models, modes, ...) and the account's quota.
    pub async fn offer(&self, cwd: &Path) -> Result<Offer> {
        self.connected().await?;
        let (queries, has_quota) = {
            let mut state = self.lock();
            let queries = state.conn.capabilities.can_session_options;
            if queries {
                state.options_loaded = false;
                state.conn.send(AgentRequest::QuerySessionOptions {
                    cwd: cwd.to_path_buf(),
                    additional_directories: Vec::new(),
                    session_id: None,
                });
            }
            (queries, state.conn.capabilities.can_quota)
        };
        let options = if queries {
            self.within(REQUEST_TIMEOUT, "tell its options", |state| {
                state
                    .options_loaded
                    .then(|| state.conn.pre_session_options.clone())
            })
            .await?
        } else {
            // Without `session/options` the core has opened a first session, which tells them.
            self.lock().conn.active_thread().config_options().to_vec()
        };
        let quota = if has_quota {
            let known = self.within(QUOTA_TIMEOUT, "tell its quota", |state| {
                state.conn.quota.clone()
            });
            known.await.ok()
        } else {
            None
        };
        Ok(Offer { options, quota })
    }

    /// Run `prompt` as one turn. Dropping the future cancels the turn; the session stays.
    pub async fn ask(&self, prompt: Prompt, user: &impl User) -> Result<Answer> {
        self.connected().await?;
        let session = match prompt.session {
            Some(session) => {
                self.resume(&session, &prompt.cwd).await?;
                session
            }
            None => {
                let session = self.create(&prompt.cwd).await?;
                for (key, value) in &self.profile.default_config_options {
                    // The app saved them for this agent: one that is gone is no reason to stop.
                    if !prompt.options.contains_key(key) {
                        let _ = self.set_option(&session, key, value).await;
                    }
                }
                session
            }
        };

        let running = RunningTurn::claim(self, &session)?;
        // The model first: which modes and levels there are can depend on it.
        let mut options: Vec<_> = prompt.options.iter().collect();
        options.sort_by_key(|(key, _)| key.as_str() != "model");
        for (key, value) in options {
            self.set_option(&session, key, value).await?;
        }
        let before = {
            let mut state = self.lock();
            let before = state.thread(&session).map_or(0, |t| t.entries().len());
            state
                .conn
                .prompt(Some(session.clone()), prompt.text, Vec::new(), Vec::new());
            before
        };

        let mut doing = String::new();
        let end = loop {
            let step = self
                .until(|state| {
                    let turn = state.turns.get_mut(&session)?;
                    if let Some(end) = turn.end.clone() {
                        return Some(Step::End(end));
                    }
                    if let Some(question) = turn.questions.front() {
                        let mut question = question.clone();
                        if let Some(call) = state.call_of(&session, &question) {
                            question.explain(call);
                        }
                        return Some(Step::Question(question));
                    }
                    state
                        .last_tool_call(&session, before)
                        .filter(|title| *title != doing)
                        .map(|title| Step::Doing(title.to_owned()))
                })
                .await?;
            match step {
                Step::End(end) => break end,
                Step::Doing(title) => {
                    user.progress(&title);
                    doing = title;
                }
                Step::Question(question) => self.answer(&session, &question, user).await?,
            }
        };
        let (text, _, error) = {
            let mut state = self.lock();
            let entries = state.thread(&session).map_or(&[][..], |t| t.entries());
            extract_turn_outcome(entries, before, None)
        };
        drop(running);

        let (stop_reason, rejected) = match end {
            Ok(reason) => (reason.filter(|reason| reason != "end_turn"), None),
            Err(error) => (None, Some(error)),
        };
        let failed = rejected.is_some()
            || (text.is_empty() && error.is_some())
            || stop_reason.as_ref().is_some_and(|r| r.starts_with("error"));
        Ok(Answer {
            session,
            text: match rejected.or(error) {
                Some(error) if text.is_empty() => error,
                Some(error) if failed => format!("{text}\n\n{error}"),
                _ => text,
            },
            stop_reason,
            failed,
        })
    }

    async fn create(&self, cwd: &Path) -> Result<String> {
        let request = {
            let mut state = self.lock();
            state.requests += 1;
            let request = state.requests;
            state.conn.send(AgentRequest::NewSession {
                cwd: Some(cwd.to_path_buf()),
                setup: SessionSetupOptions::default(),
                delegation_id: Some(request),
            });
            request
        };
        self.within(REQUEST_TIMEOUT, "open a session", |state| {
            state.created.remove(&request)
        })
        .await?
        .map_err(|error| anyhow!("{}: {error}", self.profile.name))
    }

    /// Open `session` again if this process has not got it open already.
    async fn resume(&self, session: &str, cwd: &Path) -> Result<()> {
        {
            let mut state = self.lock();
            if state.thread(session).is_some() {
                return Ok(());
            }
            state.errors.remove(session);
            state.resumed.remove(session);
            state.conn.send(AgentRequest::ResumeSession {
                session_id: session.to_owned(),
                cwd: cwd.to_path_buf(),
                title: None,
                cursor: None,
                setup: SessionSetupOptions::default(),
            });
        }
        self.within(REQUEST_TIMEOUT, "open the session again", |state| {
            if let Some(error) = state.errors.remove(session) {
                return Some(Err(anyhow!("{error}")));
            }
            state.resumed.contains(session).then_some(Ok(()))
        })
        .await?
    }

    /// Set a session option and wait until the agent has confirmed it. A turn must not run with
    /// another model or mode than the caller asked for, so everything else is an error.
    async fn set_option(&self, session: &str, key: &str, wanted: &Value) -> Result<()> {
        let id = {
            let mut state = self.lock();
            let options = state
                .thread(session)
                .map(|thread| thread.config_options().to_vec())
                .unwrap_or_default();
            let option = find_option(&options, key).with_context(|| {
                let known: Vec<&str> = options.iter().map(|option| option.id.as_str()).collect();
                format!(
                    "{} has no session option `{key}` (it has: {})",
                    self.profile.name,
                    known.join(", ")
                )
            })?;
            let value = option_value(option, wanted)?;
            if is_set(option, wanted) {
                return Ok(());
            }
            state.errors.remove(session);
            state.conn.send(AgentRequest::SetConfigOption {
                session_id: Some(session.to_owned()),
                config_id: option.id.clone(),
                value,
            });
            option.id.clone()
        };
        self.within(REQUEST_TIMEOUT, "set the option", |state| {
            if let Some(error) = state.errors.remove(session) {
                return Some(Err(anyhow!("{key}: {error}")));
            }
            let option = find_option(state.thread(session)?.config_options(), &id)?;
            is_set(option, wanted).then_some(Ok(()))
        })
        .await?
    }

    /// Have `user` answer `question`, unless the agent takes it back or ends the turn meanwhile.
    async fn answer(&self, session: &str, question: &Question, user: &impl User) -> Result<()> {
        let withdrawn = self.until(|state| {
            let turn = state.turns.get(session)?;
            let open = turn.end.is_none() && turn.questions.iter().any(|q| q.id() == question.id());
            (!open).then_some(())
        });
        let result = tokio::select! {
            biased;
            withdrawn = withdrawn => return withdrawn,
            result = user.ask(&self.profile.name, question) => result,
        };
        let reply = result.map_or_else(|| question.refusal(), |result| question.reply(&result));
        let mut state = self.lock();
        if let Some(turn) = state.turns.get_mut(session) {
            turn.questions.retain(|open| open.id() != question.id());
        }
        state.respond(question.id(), reply);
        Ok(())
    }
}

enum Step {
    End(Result<Option<String>, String>),
    Question(Question),
    Doing(String),
}

/// The one turn a session can run. Dropped before its end, it cancels the turn.
struct RunningTurn<'a> {
    agent: &'a Agent,
    session: &'a str,
}

impl<'a> RunningTurn<'a> {
    fn claim(agent: &'a Agent, session: &'a str) -> Result<Self> {
        let mut state = agent.lock();
        let busy = state.thread(session).is_some_and(|t| t.is_running());
        if busy || state.turns.contains_key(session) {
            bail!("Session `{session}` is still busy with another prompt.");
        }
        state.turns.insert(session.to_owned(), Turn::default());
        Ok(Self { agent, session })
    }
}

impl Drop for RunningTurn<'_> {
    fn drop(&mut self) {
        let Ok(mut state) = self.agent.state.lock() else {
            return;
        };
        let Some(turn) = state.turns.remove(self.session) else {
            return;
        };
        let running = state.thread(self.session).is_some_and(|t| t.is_running());
        if turn.end.is_none() && running {
            for question in turn.questions {
                state.respond(question.id(), question.refusal());
            }
            state.conn.send(AgentRequest::Cancel {
                session_id: Some(self.session.to_owned()),
            });
        }
    }
}

impl State {
    fn thread(&mut self, session: &str) -> Option<&agentpool_core::thread::AcpThread> {
        self.conn.sessions.get(session)
    }

    fn last_tool_call(&self, session: &str, since: usize) -> Option<&str> {
        let entries = self.conn.sessions.get(session)?.entries().get(since..)?;
        entries.iter().rev().find_map(|entry| match entry {
            ThreadEntry::ToolCall(call) => Some(call.title.as_str()),
            _ => None,
        })
    }

    /// The tool call a permission is about.
    fn call_of(&self, session: &str, question: &Question) -> Option<&ToolCallEntry> {
        let Question::Permission(permission) = question else {
            return None;
        };
        let id = permission.tool_call_id.as_deref()?;
        let entries = self.conn.sessions.get(session)?.entries();
        entries.iter().rev().find_map(|entry| match entry {
            ThreadEntry::ToolCall(call) if call.id == id => Some(call),
            _ => None,
        })
    }

    fn respond(&mut self, id: u64, reply: Reply) {
        match reply {
            Reply::Permission(decision) => self.conn.respond_permission(id, decision),
            Reply::Elicitation(decision) => self.conn.respond_elicitation(id, decision),
        }
    }

    fn apply(&mut self, event: AgentEvent) {
        let mut unasked = None;
        match &event {
            AgentEvent::SessionCreated {
                session_id,
                delegation_id: Some(request),
                ..
            } => {
                self.created.insert(*request, Ok(session_id.clone()));
            }
            AgentEvent::DelegatedSessionFailed {
                delegation_id,
                error,
            } => {
                self.created.insert(*delegation_id, Err(error.clone()));
            }
            AgentEvent::SessionOptionsLoaded {
                session_id: None, ..
            } => self.options_loaded = true,
            AgentEvent::SessionResumed { session_id, .. } => {
                self.resumed.insert(session_id.clone());
            }
            // A session that can't be opened again: `SessionClosed`, then why.
            AgentEvent::SessionClosed { session_id } => self.closed = Some(session_id.clone()),
            AgentEvent::Error(error) => {
                if let Some(session) = self.closed.take() {
                    self.errors.insert(session, error.clone());
                }
            }
            AgentEvent::SessionEvent { session_id, event } => {
                unasked = self.note(session_id, event);
            }
            _ => {}
        }
        let over = match &event {
            AgentEvent::Disconnected { reason } => Some(reason.clone()),
            AgentEvent::AuthRequired { .. } => Some(None),
            _ => None,
        };
        self.conn.apply_event(event);
        if let Some(question) = unasked {
            self.respond(question.id(), question.refusal());
        }
        if let Some(reason) = over {
            self.over = Some(self.why_over(reason));
        }
    }

    /// Follow the turn of `session`. Returns a question nobody waits for.
    fn note(&mut self, session: &str, event: &AgentEvent) -> Option<Question> {
        let mut turn = self.turns.get_mut(session);
        // A subagent's questions are the turn's too; the rest of what it does is its own.
        let mut inner = event;
        while let AgentEvent::SubagentEvent { event, .. } = inner {
            inner = event;
        }
        let question = match inner {
            AgentEvent::PermissionRequested(request) => Question::Permission(request.clone()),
            AgentEvent::ElicitationRequested(request) => Question::Elicitation(request.clone()),
            AgentEvent::PermissionCancelled { request_id }
            | AgentEvent::ElicitationCancelled { request_id } => {
                if let Some(turn) = turn {
                    turn.questions.retain(|open| open.id() != *request_id);
                }
                return None;
            }
            _ => {
                match (event, &mut turn) {
                    (AgentEvent::PromptRejected { error, .. }, Some(turn)) => {
                        turn.end = Some(Err(error.clone()));
                    }
                    (
                        AgentEvent::SessionState(SessionActivity::Idle { stop_reason }),
                        Some(turn),
                    ) => {
                        if turn.begun {
                            turn.end = Some(Ok(stop_reason.clone()));
                        }
                    }
                    (
                        AgentEvent::PromptAccepted { .. }
                        | AgentEvent::SessionState(_)
                        | AgentEvent::AgentMessageChunk { .. }
                        | AgentEvent::ToolCallUpdate { .. },
                        Some(turn),
                    ) => turn.begun = true,
                    (AgentEvent::Error(error), _) => {
                        self.errors.insert(session.to_owned(), error.clone());
                    }
                    _ => {}
                }
                return None;
            }
        };
        match turn {
            Some(turn) => {
                turn.questions.push_back(question);
                None
            }
            None => Some(question),
        }
    }

    fn why_over(&self, reason: Option<String>) -> String {
        if let ConnectionStatus::AuthRequired {
            methods, message, ..
        } = &self.conn.status
        {
            let methods: Vec<&str> = methods.iter().map(|m| m.name.as_str()).collect();
            return format!(
                "it needs a login first{}. Log in with the agent's own command or in the \
                 agentpool-rs app ({}).",
                message
                    .as_ref()
                    .map(|m| format!(" ({m})"))
                    .unwrap_or_default(),
                methods.join(", ")
            );
        }
        let mut text = reason
            .or_else(|| self.conn.last_error.clone())
            .unwrap_or_else(|| "it has ended".into());
        let stderr: Vec<&str> = self
            .conn
            .stderr_tail
            .iter()
            .rev()
            .take(5)
            .map(String::as_str)
            .collect();
        for line in stderr.into_iter().rev() {
            text.push_str(&format!("\n{line}"));
        }
        text
    }
}

/// The name of an option's category, as callers can use it.
pub fn category_name(category: ConfigCategoryUi) -> Option<&'static str> {
    match category {
        ConfigCategoryUi::Mode => Some("mode"),
        ConfigCategoryUi::Model => Some("model"),
        ConfigCategoryUi::ThoughtLevel => Some("thought_level"),
        ConfigCategoryUi::Speed => Some("speed"),
        ConfigCategoryUi::ModelConfig | ConfigCategoryUi::Other => None,
    }
}

fn find_option<'a>(options: &'a [ConfigOptionUi], key: &str) -> Option<&'a ConfigOptionUi> {
    options.iter().find(|option| option.id == key).or_else(|| {
        options
            .iter()
            .find(|option| category_name(option.category) == Some(key))
    })
}

fn option_value(option: &ConfigOptionUi, wanted: &Value) -> Result<ConfigOptionValueUi> {
    match (&option.kind, wanted) {
        (ConfigOptionKindUi::Boolean { .. }, Value::Bool(value)) => {
            Ok(ConfigOptionValueUi::Boolean(*value))
        }
        (ConfigOptionKindUi::Boolean { .. }, _) => bail!("`{}` is true or false", option.id),
        (ConfigOptionKindUi::Select { options, .. }, wanted) => {
            match options.iter().find(|choice| wanted == &choice.value) {
                Some(choice) => Ok(ConfigOptionValueUi::Id(choice.value.clone())),
                None => {
                    let known: Vec<&str> = options.iter().map(|c| c.value.as_str()).collect();
                    bail!(
                        "`{}` can't be {wanted}; it can be: {}",
                        option.id,
                        known.join(", ")
                    )
                }
            }
        }
    }
}

fn is_set(option: &ConfigOptionUi, wanted: &Value) -> bool {
    match &option.kind {
        ConfigOptionKindUi::Select { current_value, .. } => wanted == current_value,
        ConfigOptionKindUi::Boolean { current_value } => wanted == &Value::Bool(*current_value),
    }
}
