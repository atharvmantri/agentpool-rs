//! The MCP side: `agent_info` and `ask_agent`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentpool_core::services::agent::{
    AgentProfile, AgentProfileStore, AgentSource, ConfigCategoryUi, ConfigOptionKindUi,
    ConfigOptionUi, ConfigSelectOption, PromptCapabilitiesInfo, QuotaMeterStatusUi, QuotaMeterUi,
    QuotaPoolStateUi, QuotaPoolUi,
};
use anyhow::{Context as _, Result, anyhow, bail};
use model_scores::Scores;
use models_dev::{Catalog, Model};
use rmcp::handler::server::common::schema_for_type;
use rmcp::model::*;
use rmcp::service::{Peer, RequestContext, RoleServer};
use rmcp::task_manager::{TaskContext, TaskExit, TaskManager, TaskOptions};
use rmcp::{ErrorData, ServerHandler, schemars};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use crate::agent::{Agent, Answer, Prompt, User, category_name};
use crate::models::{self, Models};
use crate::questions::Question;

const AGENT_INFO: &str = "agent_info";
const ASK_AGENT: &str = "ask_agent";

/// A result stays readable for a day after the call, and so does a question.
const TASK_TTL_MS: u64 = 24 * 60 * 60 * 1000;
const TASK_POLL_MS: u64 = 1000;
/// Some agents offer more than a thousand models: an option shows so many values at once.
const PAGE_SIZE: usize = 50;
/// Some descriptions are whole prompts.
const MAX_DESCRIPTION: usize = 200;
/// Up to so many models are shown with all their scores.
const FEW: usize = 10;

const INSTRUCTIONS: &str = "Ask other coding agents (other models, other vendors) for a review, \
    a second opinion or a piece of work. `agent_info` tells which there are, with their models, \
    modes and remaining quota; `ask_agent` gives one a prompt. The agent sees only that prompt and \
    the folder, nothing of this conversation. Each answer names its session: pass it back to \
    follow up in the same context.";

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct AgentInfo {
    /// Leave it out to see which agents there are. With it (ID or name): only this one, with the
    /// descriptions of its option values, what is known of its models (content they accept,
    /// context, API prices, benchmark scores, speed) and all it says of itself: version, logins,
    /// capabilities and extensions (`_meta`).
    agent: Option<String>,
    /// Only the option values that have all these words in their ID, name, description or the
    /// content they accept, e.g. "deepseek free" or "gemini video". Also without `agent`, to see
    /// who has a model. Up to 10 models of an agent are shown with all their scores, not only the
    /// main ones.
    search: Option<String>,
    /// Long lists come in pages, from 1. An agent with more values says its `next_page`.
    page: Option<usize>,
}

/// The option values a call asks for.
#[derive(Clone)]
struct Selection {
    words: Vec<String>,
    page: usize,
    /// With all that is known of each value: for one agent, or what was searched for.
    detailed: bool,
    /// Only for the details.
    catalog: Option<Arc<Catalog>>,
    scores: Option<Arc<Scores>>,
    /// What has to be said once about the values shown.
    notes: Arc<std::sync::Mutex<BTreeSet<&'static str>>>,
}

impl Selection {
    /// Whether the agent as a whole is asked for, not some values of it.
    fn is_all(&self) -> bool {
        self.words.is_empty() && self.page == 0
    }

    /// What the catalog knows of a value of `option`.
    fn model(&self, option: &ConfigOptionUi, choice: &ConfigSelectOption) -> Option<&Model> {
        let catalog = self.catalog.as_deref()?;
        let is_model = option.category == ConfigCategoryUi::Model;
        is_model.then(|| models::find(catalog, &choice.value, &choice.name))?
    }

    /// What a value of `option` can do; `all` that is known of it, or only the main things.
    fn abilities(
        &self,
        option: &ConfigOptionUi,
        choice: &ConfigSelectOption,
        all: bool,
    ) -> Option<Map<String, Value>> {
        let scores = self.scores.as_deref()?;
        if option.category != ConfigCategoryUi::Model {
            return None;
        }
        let mut notes = self.notes.lock().ok()?;
        models::abilities(scores, (&choice.value, &choice.name), all, &mut notes)
    }

    fn has(&self, choice: &ConfigSelectOption, model: Option<&Model>) -> bool {
        if self.words.is_empty() {
            return true;
        }
        let mut text = vec![choice.value.clone(), choice.name.clone()];
        text.extend(choice.description.clone());
        if let Some(model) = model {
            text.extend(models::accepts(model));
            text.extend(model.description.clone());
        }
        let text = text.join(" ").to_lowercase();
        self.words.iter().all(|word| text.contains(word))
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct AskAgent {
    /// The agent's ID or name from `agent_info`.
    agent: String,
    /// What to do, with everything the agent needs to know.
    prompt: String,
    /// The folder the agent works in, as an absolute path.
    cwd: PathBuf,
    /// Files to attach, as absolute paths or relative to `cwd`. Images, audio and short texts go
    /// into the prompt itself if the agent accepts them (`agent_info`), others as a link to the
    /// file, which the agent can open.
    #[serde(default)]
    files: Vec<PathBuf>,
    /// The session of an earlier answer of this agent, to go on in the same context.
    session: Option<String>,
    /// Session options to set first, e.g. {"model": "...", "mode": "..."}: IDs and values as in
    /// `agent_info`. Without: the agent's own defaults, or the session's current values.
    #[serde(default)]
    options: BTreeMap<String, Value>,
}

/// The agents of a profile file, started when they are needed and kept running.
pub struct Agents {
    profiles: PathBuf,
    running: Mutex<HashMap<String, Arc<Agent>>>,
    models: Models,
}

impl Agents {
    pub fn new(profiles: PathBuf) -> Self {
        Self {
            profiles,
            running: Mutex::default(),
            models: Models::default(),
        }
    }

    /// Read on every call: the file changes when the user adds an agent in the app.
    fn profiles(&self) -> Vec<AgentProfile> {
        AgentProfileStore::load_from(self.profiles.clone())
            .profiles()
            .to_vec()
    }

    fn find(&self, agent: &str) -> Result<AgentProfile> {
        let profiles = self.profiles();
        let wanted = agent.trim();
        let by_id = profiles.iter().find(|profile| profile.id == wanted);
        by_id
            .or_else(|| {
                profiles
                    .iter()
                    .find(|profile| profile.name.eq_ignore_ascii_case(wanted))
            })
            .cloned()
            .ok_or_else(|| {
                let known: Vec<&str> = profiles.iter().map(|p| p.id.as_str()).collect();
                anyhow!("There is no agent `{wanted}`. Known: {}", known.join(", "))
            })
    }

    /// The running agent of `profile`; started (again) if there is none or its profile changed.
    async fn running(&self, profile: AgentProfile, cwd: &Path) -> Result<Arc<Agent>> {
        let mut running = self.running.lock().await;
        if let Some(agent) = running.get(&profile.id)
            && !agent.is_over()
            && *agent.profile() == profile
        {
            return Ok(Arc::clone(agent));
        }
        let id = profile.id.clone();
        let agent = Arc::new(Agent::start(profile, cwd).await?);
        running.insert(id, Arc::clone(&agent));
        Ok(agent)
    }

    async fn shut_down(&self) {
        let agents: Vec<_> = self.running.lock().await.drain().collect();
        let mut ending = tokio::task::JoinSet::new();
        for (_, agent) in agents {
            ending.spawn(async move { agent.shut_down().await });
        }
        while ending.join_next().await.is_some() {}
    }

    async fn list(&self, request: AgentInfo) -> Result<Value> {
        let only = request.agent.as_deref();
        let search = request.search.unwrap_or_default().to_lowercase();
        let detailed = only.is_some() || !search.trim().is_empty();
        let profiles = match only {
            Some(agent) => vec![self.find(agent)?],
            None => self.profiles(),
        };
        if profiles.is_empty() {
            bail!(
                "No agents are set up in {}. Add them in the agentpool-rs app or in that file.",
                self.profiles.display()
            );
        }
        let (catalog, scores) = if detailed {
            self.models.load().await
        } else {
            (None, None)
        };
        let selection = Selection {
            words: search.split_whitespace().map(str::to_owned).collect(),
            page: request.page.unwrap_or(1).saturating_sub(1),
            detailed,
            catalog,
            scores,
            notes: Arc::default(),
        };
        let notes = Arc::clone(&selection.notes);
        let cwd = std::env::current_dir().context("no working directory")?;
        let mut described = tokio::task::JoinSet::new();
        let count = profiles.len();
        for (index, profile) in profiles.into_iter().enumerate() {
            let agent = self.running(profile.clone(), &cwd).await;
            let (cwd, selection) = (cwd.clone(), selection.clone());
            described.spawn(async move {
                let (offer, description) = match agent {
                    Ok(agent) => (agent.offer(&cwd).await, agent.description()),
                    Err(error) => (Err(error), None),
                };
                let mut entry = json!({ "id": profile.id, "name": profile.name });
                if matches!(profile.source, AgentSource::Remote { .. }) {
                    // It works on its own machine: a folder of this one means nothing there.
                    entry["remote"] = json!(true);
                }
                // Also of an agent that is not logged in.
                if let Some(Value::Object(mut description)) = description
                    && selection.detailed
                    && selection.is_all()
                {
                    // It is v2's form in any case, not what the agent speaks.
                    description.remove("protocolVersion");
                    entry["initialize"] = Value::Object(description);
                }
                match offer {
                    Ok(offer) => {
                        entry["accepts"] = accepts(&offer.prompt);
                        let options = offer.options.iter();
                        let options: Vec<Value> =
                            options.filter_map(|o| describe(o, &selection)).collect();
                        if options.iter().any(|o| o.get("more_values").is_some()) {
                            entry["next_page"] = json!(selection.page + 2);
                        }
                        entry["options"] = json!(options);
                        if let Some(quota) = offer.quota.filter(|_| selection.is_all()) {
                            entry["quota"] = quota.iter().map(describe_quota).collect();
                        }
                    }
                    Err(error) => entry["unavailable"] = json!(format!("{error:#}")),
                }
                (index, entry)
            });
        }
        let mut agents = vec![Value::Null; count];
        while let Some(done) = described.join_next().await {
            let (index, entry) = done?;
            agents[index] = entry;
        }
        let mut list = json!({ "agents": agents });
        if let Ok(notes) = notes.lock()
            && !notes.is_empty()
        {
            list["about_models"] = json!(*notes);
        }
        Ok(list)
    }

    async fn ask(&self, request: AskAgent, user: &impl User) -> Result<Answer> {
        let profile = self.find(&request.agent)?;
        if !request.cwd.is_absolute() {
            bail!("`cwd` has to be an absolute path.");
        }
        let remote = matches!(profile.source, AgentSource::Remote { .. });
        if !remote && !request.cwd.is_dir() {
            bail!("`cwd` is no folder: {}", request.cwd.display());
        }
        let mut files = request.files;
        for file in &mut files {
            // An absolute path stays as it is.
            *file = request.cwd.join(&*file);
            if !file.is_file() {
                bail!("There is no file `{}` to attach.", file.display());
            }
        }
        let agent = self.running(profile, &request.cwd).await?;
        let prompt = Prompt {
            text: request.prompt,
            files,
            cwd: request.cwd,
            session: request.session,
            options: request.options,
        };
        agent.ask(prompt, user).await
    }
}

/// The kinds of content the agent takes in a prompt. It says so for itself, not for each model.
fn accepts(prompt: &PromptCapabilitiesInfo) -> Value {
    let kinds = [
        ("text", true),
        ("image", prompt.image),
        ("audio", prompt.audio),
    ];
    kinds
        .iter()
        .filter(|(_, taken)| *taken)
        .map(|(kind, _)| *kind)
        .collect()
}

fn describe(option: &ConfigOptionUi, selection: &Selection) -> Option<Value> {
    let mut entry = json!({ "id": option.id });
    if says_more(&option.name, &option.id) {
        entry["name"] = json!(option.name);
    }
    if let Some(category) = category_name(option.category)
        && category != option.id
    {
        entry["category"] = json!(category);
    }
    match &option.kind {
        ConfigOptionKindUi::Boolean { current_value } => {
            if !selection.is_all() {
                return None;
            }
            entry["default"] = json!(current_value);
        }
        ConfigOptionKindUi::Select {
            current_value,
            options,
        } => {
            entry["default"] = json!(current_value);
            let found = options.iter().map(|o| (o, selection.model(option, o)));
            let found: Vec<_> = found
                .filter(|(choice, model)| selection.has(choice, *model))
                .collect();
            let start = selection.page.saturating_mul(PAGE_SIZE);
            let page = found.iter().skip(start).take(PAGE_SIZE);
            let few = page.len() <= FEW;
            let page: Vec<Value> = page
                .map(|(choice, model)| {
                    let abilities = selection.abilities(option, choice, few);
                    describe_choice(choice, *model, abilities, selection.detailed)
                })
                .collect();
            if page.is_empty() && !selection.is_all() {
                return None;
            }
            let more = found.len().saturating_sub(start + page.len());
            entry["values"] = json!(page);
            if more > 0 {
                entry["more_values"] = json!(more);
            }
        }
    }
    Some(entry)
}

/// Only the value itself, if there is no more to say.
fn describe_choice(
    choice: &ConfigSelectOption,
    model: Option<&Model>,
    abilities: Option<Map<String, Value>>,
    detailed: bool,
) -> Value {
    let mut entry = json!({ "value": choice.value });
    if says_more(&choice.name, &choice.value) {
        entry["name"] = json!(choice.name);
    }
    let known = model.and_then(|model| model.description.as_ref());
    let description = choice.description.as_ref().or(known);
    if let Some(description) = description.filter(|_| detailed) {
        let mut short: String = description.chars().take(MAX_DESCRIPTION).collect();
        if short.len() < description.len() {
            short.push('…');
        }
        entry["description"] = json!(short);
    }
    if let Some(entry) = entry.as_object_mut() {
        if let Some(Value::Object(about)) = model.map(models::describe) {
            entry.extend(about);
        }
        entry.extend(abilities.unwrap_or_default());
    }
    if entry.as_object().is_some_and(|entry| entry.len() == 1) {
        return json!(choice.value);
    }
    entry
}

/// Whether a name tells more than the ID it belongs to: "Read-only" is only `read-only` again.
fn says_more(name: &str, id: &str) -> bool {
    let letters = |text: &str| -> String {
        let letters = text.chars().filter(|c| c.is_alphanumeric());
        letters.flat_map(char::to_lowercase).collect()
    };
    letters(name) != letters(id)
}

fn describe_quota(pool: &QuotaPoolUi) -> Value {
    let state = pool.state.map(|state| match state {
        QuotaPoolStateUi::Available => "available",
        QuotaPoolStateUi::Exhausted => "exhausted",
        QuotaPoolStateUi::Unavailable => "unavailable",
    });
    let meters: Vec<Value> = pool.meters.iter().map(describe_meter).collect();
    without_nulls(json!({
        "id": pool.id, "label": pool.label, "state": state, "meters": meters,
    }))
}

fn describe_meter(meter: &QuotaMeterUi) -> Value {
    let status = meter.status.map(|status| match status {
        QuotaMeterStatusUi::Ok => "ok",
        QuotaMeterStatusUi::Warning => "warning",
        QuotaMeterStatusUi::Exceeded => "exceeded",
    });
    without_nulls(json!({
        "id": meter.id, "label": meter.label, "window": meter.window, "status": status,
        "used_percent": meter.used_percent, "used": meter.used, "limit": meter.limit,
        "remaining": meter.remaining, "unit": meter.unit, "resets_at": meter.resets_at,
    }))
}

fn without_nulls(mut value: Value) -> Value {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
    value
}

/// The client's user, and what they can be asked.
struct Client {
    way: Way,
    can: ElicitationCapability,
}

/// How a question gets to the user, depending on how the tool runs.
enum Way {
    /// In a background task: the question becomes the task's state.
    Task(TaskContext),
    /// During a normal call: a request to the client (which MCP 2026-07-28 has no more).
    Call(Peer<RoleServer>),
    /// The client can't ask anyone.
    Nobody,
}

impl User for Client {
    async fn ask(&self, agent: &str, question: &Question) -> Option<Value> {
        let can_answer = if question.is_link() {
            self.can.supports_url()
        } else {
            self.can.supports_form()
        };
        if !can_answer {
            return None;
        }
        let params = question.params(agent);
        match &self.way {
            Way::Task(task) => {
                let request = json!({ "method": "elicitation/create", "params": params });
                let request: InputRequest = serde_json::from_value(request).ok()?;
                let key = format!("question-{}", question.id());
                task.request_input(key, request).await.ok()
            }
            Way::Call(peer) => {
                let params: ElicitRequestParams = serde_json::from_value(params).ok()?;
                let result = peer.create_elicitation(params).await.ok()?;
                serde_json::to_value(result).ok()
            }
            Way::Nobody => None,
        }
    }

    fn progress(&self, message: &str) {
        if let Way::Task(task) = &self.way {
            task.set_status_message(message);
        }
    }
}

fn answer_result(answer: Result<Answer>) -> CallToolResult {
    let text = ContentBlock::text;
    match answer {
        Ok(answer) => {
            let mut about = format!("session: {}", answer.session);
            if let Some(reason) = &answer.stop_reason {
                about.push_str(&format!("\nstopped early: {reason}"));
            }
            let content = vec![text(answer.text), text(about)];
            if answer.failed {
                CallToolResult::error(content)
            } else {
                CallToolResult::success(content)
            }
        }
        Err(error) => CallToolResult::error(vec![text(format!("{error:#}"))]),
    }
}

#[derive(Clone)]
pub struct Server {
    agents: Arc<Agents>,
    tasks: TaskManager,
}

impl Server {
    pub fn new(agents: Agents) -> Self {
        Self {
            agents: Arc::new(agents),
            tasks: TaskManager::new(),
        }
    }

    /// Cancel all turns and end all agents.
    pub async fn shut_down(&self) {
        self.tasks.shutdown();
        self.agents.shut_down().await;
    }
}

fn arguments<T: serde::de::DeserializeOwned>(
    arguments: Option<JsonObject>,
) -> Result<T, ErrorData> {
    serde_json::from_value(Value::Object(arguments.unwrap_or_default()))
        .map_err(|error| ErrorData::invalid_params(error.to_string(), None))
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tasks()
            .build();
        ServerConfig::new(capabilities)
            .with_server_info(Implementation::new(
                "agentpool-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let list = Tool::new(
            AGENT_INFO,
            "Without `agent`: which agents can be asked. For each the kinds of content it accepts, \
             its session options (models, modes, ...) with the default and possible values, and the \
             account's quota where the agent tells it. Starts agents that are not running yet, so \
             the first call can take a while.",
            schema_for_type::<AgentInfo>(),
        )
        .with_annotations(ToolAnnotations::new().read_only(true));
        let ask = Tool::new(
            ASK_AGENT,
            "Give an agent a prompt and get its answer and session ID. Runs in the background \
             if the client supports tasks. The agent can change files in `cwd` as far as its \
             mode allows; what it needs permission for goes to the user.",
            schema_for_type::<AskAgent>(),
        );
        Ok(ListToolsResult::with_all_items(vec![list, ask]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match request.name.as_ref() {
            AGENT_INFO => {
                let request: AgentInfo = arguments(request.arguments)?;
                let result = match self.agents.list(request).await {
                    Ok(agents) => {
                        CallToolResult::success(vec![ContentBlock::text(agents.to_string())])
                    }
                    Err(error) => {
                        CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))])
                    }
                };
                Ok(result.into())
            }
            ASK_AGENT => {
                let ask: AskAgent = arguments(request.arguments)?;
                let capabilities = context.client_capabilities().unwrap_or_default();
                let supports_tasks = capabilities.supports_tasks();
                let client = move |way: Way| match capabilities.elicitation {
                    Some(can) => Client { way, can },
                    None => Client {
                        way: Way::Nobody,
                        can: ElicitationCapability::default(),
                    },
                };
                if !supports_tasks {
                    let client = client(Way::Call(context.peer.clone()));
                    return tokio::select! {
                        biased;
                        () = context.ct.cancelled() => {
                            Err(ErrorData::internal_error("cancelled", None))
                        }
                        answer = self.agents.ask(ask, &client) => Ok(answer_result(answer).into()),
                    };
                }
                let agents = Arc::clone(&self.agents);
                let mut options = TaskOptions::new().with_ttl_ms(TASK_TTL_MS);
                options.poll_interval_ms = Some(TASK_POLL_MS);
                let task = self.tasks.spawn(options, move |task| {
                    Box::pin(async move {
                        let client = client(Way::Task(task.clone()));
                        // Cancelling also ends the open question, which is no answer to it.
                        tokio::select! {
                            biased;
                            () = task.cancelled() => Err(TaskExit::Cancelled),
                            answer = agents.ask(ask, &client) => Ok(answer_result(answer)),
                        }
                    })
                });
                Ok(CallToolResponse::Task(CreateTaskResult::new(task)))
            }
            other => Err(ErrorData::invalid_params(
                format!("unknown tool: {other}"),
                None,
            )),
        }
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        Ok(GetTaskResult::new(self.tasks.get_task(&request.task_id)?))
    }

    async fn update_task(
        &self,
        request: UpdateTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks
            .update_task(&request.task_id, request.input_responses)
    }

    async fn cancel_task(
        &self,
        request: CancelTaskParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<(), ErrorData> {
        self.tasks.cancel_task(&request.task_id)
    }
}
