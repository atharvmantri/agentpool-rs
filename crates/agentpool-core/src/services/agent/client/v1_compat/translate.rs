//! The shapes in which ACP v1 and v2 differ, as plain JSON: real v1 agents stray from the schema.

use serde_json::{Map, Value, json};

pub(super) type Object = Map<String, Value>;

/// The object of a `json!({ ... })`; anything else is an empty one.
pub(super) fn object(value: Value) -> Object {
    match value {
        Value::Object(object) => object,
        _ => Object::new(),
    }
}

/// A field in v1's camel case, or in the snake case some agents send.
pub(super) fn field<'a>(object: &'a Value, name: &str) -> Option<&'a Value> {
    let found = object.get(name).or_else(|| {
        let mut snake = String::with_capacity(name.len() + 2);
        for letter in name.chars() {
            if letter.is_ascii_uppercase() {
                snake.push('_');
            }
            snake.push(letter.to_ascii_lowercase());
        }
        object.get(snake)
    });
    found.filter(|value| !value.is_null())
}

fn rename(object: &mut Object, from: &str, to: &str) {
    if !object.contains_key(to)
        && let Some(value) = object.remove(from)
    {
        object.insert(to.into(), value);
    }
}

fn set_default(object: &mut Object, name: &str, value: Value) {
    if object.get(name).is_none_or(Value::is_null) {
        object.insert(name.into(), value);
    }
}

/// A capability: v1 says `true` where v2 has an object, and later ones are objects in both.
fn marker(capabilities: Option<&Value>, name: &str) -> Option<Value> {
    match field(capabilities?, name)? {
        Value::Bool(true) => Some(json!({})),
        marker @ Value::Object(_) => Some(marker.clone()),
        _ => None,
    }
}

/// What a v1 agent can do beyond the methods every one of them has.
#[derive(Default)]
pub(super) struct Abilities {
    capabilities: Value,
}

impl Abilities {
    pub(super) fn session(&self, name: &str) -> bool {
        marker(field(&self.capabilities, "sessionCapabilities"), name).is_some()
    }

    pub(super) fn auth(&self, name: &str) -> bool {
        marker(field(&self.capabilities, "auth"), name).is_some()
    }

    pub(super) fn agent(&self, name: &str) -> bool {
        marker(Some(&self.capabilities), name).is_some()
    }

    /// Antigravity takes a system prompt, but through its own `_meta` field.
    fn antigravity_prompt(&self) -> bool {
        self.capabilities
            .pointer("/_meta/antigravity/systemPrompt/append")
            == Some(&Value::Bool(true))
    }
}

/// v2 has no word for an agent that can't open earlier sessions, as all of them have to.
const CANNOT_RESUME: &str = "agentpool-rs/cannotResume";

/// Whether the `_meta` of an agent's session capabilities says that it can't open earlier sessions.
pub(in super::super) fn cannot_resume(meta: Option<&Object>) -> bool {
    meta.is_some_and(|meta| meta.contains_key(CANNOT_RESUME))
}

/// Whether the answer to `initialize` is v1. Some v1 agents repeat the version they were asked for.
pub(super) fn is_v1(result: &Value) -> bool {
    match field(result, "protocolVersion").and_then(Value::as_u64) {
        Some(1) => true,
        Some(2) => {
            field(result, "info").is_none()
                && (field(result, "agentCapabilities").is_some()
                    || field(result, "agentInfo").is_some())
        }
        _ => false,
    }
}

/// v1's half of `initialize`. We offer no files and no terminals: agents have their own.
pub(super) fn add_v1_client_info(params: &mut Object) {
    let capabilities = params.get("capabilities").cloned().unwrap_or_default();
    let mut v1 = object(json!({
        "fs": { "readTextFile": false, "writeTextFile": false },
        "terminal": false,
        "auth": { "terminal": capabilities.pointer("/auth/terminal").is_some_and(Value::is_object) },
        "session": {
            "compaction": {},
            "configOptions": { "boolean": {} },
            "notices": {},
            "promptSuggestions": {},
            "tokenUsage": {},
        },
        "subagents": {},
        "plan": {},
    }));
    if let Some(elicitation) = capabilities.get("elicitation") {
        v1.insert("elicitation".into(), elicitation.clone());
    }
    if let Some(info) = params.get("info").cloned() {
        params.insert("clientInfo".into(), info);
    }
    params.insert("clientCapabilities".into(), Value::Object(v1));
}

/// A v1 agent's answer to `initialize` as a v2 agent would have given it.
pub(super) fn initialize_result(result: &Value) -> (Abilities, Value) {
    let abilities = Abilities {
        capabilities: field(result, "agentCapabilities")
            .cloned()
            .unwrap_or_default(),
    };
    let capabilities = &abilities.capabilities;
    let of_session = field(capabilities, "sessionCapabilities");

    let mut session = Object::new();
    let mut prompt = Object::new();
    for name in ["image", "audio", "embeddedContext"] {
        if let Some(marker) = marker(field(capabilities, "promptCapabilities"), name) {
            prompt.insert(name.into(), marker);
        }
    }
    session.insert("prompt".into(), Value::Object(prompt));
    // Every v1 agent has to take stdio servers, so none says that it does.
    let mut mcp = object(json!({ "stdio": {} }));
    for name in ["http", "acp"] {
        if let Some(marker) = marker(field(capabilities, "mcpCapabilities"), name) {
            mcp.insert(name.into(), marker);
        }
    }
    session.insert("mcp".into(), Value::Object(mcp));
    for name in [
        "additionalDirectories",
        "archive",
        "delete",
        "fork",
        "status",
        "systemPrompt",
        "title",
    ] {
        if let Some(marker) = marker(of_session, name) {
            session.insert(name.into(), marker);
        }
    }
    if abilities.antigravity_prompt() {
        set_default(&mut session, "systemPrompt", json!({}));
    }
    if !abilities.session("resume") && !abilities.agent("loadSession") {
        session.insert("_meta".into(), json!({ CANNOT_RESUME: true }));
    }
    // Without the method, the adapter asks a session of its own.
    session.insert("options".into(), json!({}));

    let mut v2 = object(json!({ "session": session }));
    if let Some(status) = marker(field(capabilities, "auth"), "status") {
        v2.insert("auth".into(), json!({ "status": status }));
    }
    for name in ["providers", "quota"] {
        if let Some(marker) = marker(Some(capabilities), name) {
            v2.insert(name.into(), marker);
        }
    }
    if let Some(meta) = capabilities.get("_meta") {
        v2.insert("_meta".into(), meta.clone());
    }

    let mut info = object(field(result, "agentInfo").cloned().unwrap_or_default());
    set_default(&mut info, "name", json!("agent"));
    set_default(&mut info, "version", json!(""));
    let methods = field(result, "authMethods").and_then(Value::as_array);
    let methods: Vec<_> = methods.into_iter().flatten().map(auth_method).collect();
    let mut answer = object(json!({
        "protocolVersion": 2, "info": info, "capabilities": v2, "authMethods": methods,
    }));
    // A prompt during a turn waits in v1: without the extension there is no steering.
    let mut meta = object(result.get("_meta").cloned().unwrap_or_default());
    set_default(&mut meta, "steering", json!({ "supported": false }));
    answer.insert("_meta".into(), Value::Object(meta));
    (abilities, Value::Object(answer))
}

fn auth_method(method: &Value) -> Value {
    let mut method = object(method.clone());
    rename(&mut method, "id", "methodId");
    set_default(&mut method, "type", json!("agent"));
    if let Some(Value::Object(env)) = method.get("env") {
        let env: Vec<_> = env
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        method.insert("env".into(), json!(env));
    }
    Value::Object(method)
}

/// The parameters with which a session is made or opened. Takes out the initial options.
pub(super) fn session_params(params: &mut Object, abilities: &Abilities) -> Vec<Value> {
    let servers = match params.remove("mcpServers") {
        Some(Value::Array(servers)) => servers,
        _ => Vec::new(),
    };
    let servers: Vec<_> = servers.into_iter().map(mcp_server).collect();
    params.insert("mcpServers".into(), json!(servers));

    if !abilities.session("systemPrompt")
        && let Some(prompt) = params.remove("systemPrompt")
        && abilities.antigravity_prompt()
    {
        let blocks = prompt["content"].as_array();
        let text: Vec<_> = blocks
            .into_iter()
            .flatten()
            .filter_map(|block| block["text"].as_str())
            .collect();
        let meta = params.entry("_meta").or_insert_with(|| json!({}));
        meta["antigravity"]["systemPrompt"] = json!({ "append": text.join("\n\n") });
    }

    let initial = match params.remove("configOptions") {
        Some(Value::Array(initial)) => initial,
        _ => Vec::new(),
    };
    if abilities.session("options") && !initial.is_empty() {
        let initial: Vec<_> = initial.iter().map(option_value).collect();
        params.insert("configOptions".into(), json!(initial));
    }
    initial
}

fn mcp_server(server: Value) -> Value {
    let mut server = object(server);
    match server.get("type").and_then(Value::as_str) {
        // v1 knows them by having no type, and has no optional lists.
        Some("stdio") | None => {
            server.remove("type");
            set_default(&mut server, "args", json!([]));
            set_default(&mut server, "env", json!([]));
        }
        Some("http") => set_default(&mut server, "headers", json!([])),
        Some(_) => {}
    }
    Value::Object(server)
}

/// An option to set: v1 has no type for the value of a select.
pub(super) fn option_value(entry: &Value) -> Value {
    let mut entry = object(entry.clone());
    if entry.get("type").and_then(Value::as_str) == Some("id") {
        entry.remove("type");
    }
    Value::Object(entry)
}

/// v1's older way to choose a model or mode: a list beside the options, and a method for each.
pub(super) struct Picker {
    /// The ID and category of the option made from it.
    pub(super) id: &'static str,
    pub(super) method: &'static str,
    /// The value's name in the parameters of `method`.
    pub(super) param: &'static str,
    list: [&'static str; 4],
}

const PICKERS: [Picker; 2] = [
    Picker {
        id: "model",
        method: "session/set_model",
        param: "modelId",
        list: ["models", "availableModels", "modelId", "currentModelId"],
    },
    Picker {
        id: "mode",
        method: "session/set_mode",
        param: "modeId",
        list: ["modes", "availableModes", "id", "currentModeId"],
    },
];

/// A session's options as v2 lists them.
#[derive(Default)]
pub(super) struct Options {
    listed: Vec<Value>,
    pickers: Vec<&'static Picker>,
}

impl Options {
    /// From the answer that opened the session.
    pub(super) fn read(result: &Value) -> Self {
        let mut options = Self::default();
        options.replace(field(result, "configOptions"));
        for picker in &PICKERS {
            let [list, values, value, current] = picker.list;
            let Some(list) = field(result, list) else {
                continue;
            };
            let values = field(list, values).and_then(Value::as_array);
            let values: Vec<_> = values
                .into_iter()
                .flatten()
                .filter_map(|entry| {
                    let id = field(entry, value)?;
                    let mut made = object(json!({
                        "value": id, "name": field(entry, "name").unwrap_or(id),
                    }));
                    if let Some(description) = field(entry, "description") {
                        made.insert("description".into(), description.clone());
                    }
                    Some(Value::Object(made))
                })
                .collect();
            let Some(current) = field(list, current).filter(|_| !values.is_empty()) else {
                continue;
            };
            if options.of_category(picker.id).is_none() {
                options.pickers.push(picker);
                options.listed.push(json!({
                    "configId": picker.id,
                    "name": if picker.id == "model" { "Model" } else { "Mode" },
                    "category": picker.id,
                    "type": "select",
                    "currentValue": current,
                    "options": values,
                }));
            }
        }
        options
    }

    /// Take the agent's own options, which it always sends as a whole; ours stay.
    pub(super) fn replace(&mut self, listed: Option<&Value>) {
        let Some(listed) = listed.and_then(Value::as_array) else {
            return;
        };
        let pickers = std::mem::take(&mut self.pickers);
        let old = std::mem::replace(&mut self.listed, listed.iter().map(option).collect());
        for picker in pickers {
            if self.of_category(picker.id).is_none() {
                let made = old.iter().find(|option| option["configId"] == picker.id);
                self.listed.extend(made.cloned());
                self.pickers.push(picker);
            }
        }
    }

    fn of_category(&self, name: &str) -> Option<&Value> {
        let options = &self.listed;
        options
            .iter()
            .find(|option| option["configId"] == name || option["category"] == name)
    }

    /// The older method for this option, unless the agent has it as an option itself.
    pub(super) fn picker(&self, id: &str) -> Option<&'static Picker> {
        self.pickers.iter().copied().find(|picker| picker.id == id)
    }

    /// Whether setting the option to this value is possible and changes something.
    pub(super) fn would_change(&self, id: &str, value: &Value) -> bool {
        let Some(option) = self.listed.iter().find(|option| option["configId"] == id) else {
            return false;
        };
        let known = match option["type"].as_str() {
            Some("boolean") => value.is_boolean(),
            Some("select") => option["options"].as_array().is_some_and(|options| {
                options.iter().any(|entry| {
                    let group = entry["options"].as_array().map(Vec::as_slice);
                    let entries = group.unwrap_or(std::slice::from_ref(entry));
                    entries.iter().any(|entry| entry["value"] == *value)
                })
            }),
            _ => true,
        };
        known && option["currentValue"] != *value
    }

    pub(super) fn set(&mut self, id: &str, value: &Value) {
        for option in &mut self.listed {
            if option["configId"] == id {
                option["currentValue"] = value.clone();
            }
        }
    }

    /// The agent switched its mode by itself. False if the mode is not among the options.
    pub(super) fn set_mode(&mut self, mode: &Value) -> bool {
        let id = self
            .of_category("mode")
            .map(|mode| mode["configId"].clone());
        let Some(id) = id.as_ref().and_then(Value::as_str) else {
            return false;
        };
        self.set(id, mode);
        true
    }

    pub(super) fn to_value(&self) -> Value {
        json!(self.listed)
    }
}

fn option(option: &Value) -> Value {
    let mut option = object(option.clone());
    rename(&mut option, "id", "configId");
    if let Some(Value::Array(entries)) = option.get_mut("options") {
        for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
            if entry.contains_key("options") {
                rename(entry, "group", "groupId");
            }
        }
    }
    Value::Object(option)
}

pub(super) fn commands(commands: Option<&Value>) -> Value {
    let commands = commands.and_then(Value::as_array);
    let commands: Vec<_> = commands
        .into_iter()
        .flatten()
        .map(|command| {
            let mut command = object(command.clone());
            set_default(&mut command, "type", json!("command"));
            if let Some(Value::Object(input)) = command.get_mut("input") {
                set_default(input, "type", json!("text"));
            }
            Value::Object(command)
        })
        .collect();
    json!(commands)
}

/// A tool call or an update of one. v1's `null` is a field left out, v2's clears the field.
pub(super) fn tool_call(call: &mut Object) {
    call.retain(|_, value| !value.is_null());
    if let Some(Value::Array(content)) = call.get_mut("content") {
        for item in content.iter_mut().filter(|item| item["type"] == "diff") {
            if let Some(diff) = diff(item) {
                *item = diff;
            }
        }
    }
}

/// v1 has the texts of a file before and after, v2 the changed paths and a patch.
fn diff(item: &Value) -> Option<Value> {
    let path = field(item, "path")?.as_str()?;
    let new = field(item, "newText")?.as_str()?;
    let old = field(item, "oldText").and_then(Value::as_str);
    let mut diff = object(json!({
        "type": "diff",
        "changes": [{ "operation": if old.is_some() { "modify" } else { "add" }, "path": path }],
    }));
    if let Some(patch) = git_patch(path, old, new) {
        diff.insert(
            "patch".into(),
            json!({ "format": "git_patch", "text": patch }),
        );
    }
    if let Some(meta) = item.get("_meta") {
        diff.insert("_meta".into(), meta.clone());
    }
    Some(Value::Object(diff))
}

/// One hunk from the first to the last changed line. The texts are mostly excerpts already.
fn git_patch(path: &str, old: Option<&str>, new: &str) -> Option<String> {
    const CONTEXT: usize = 3;
    let before: Vec<_> = old.unwrap_or_default().split_inclusive('\n').collect();
    let after: Vec<_> = new.split_inclusive('\n').collect();
    let same = |(a, b): &(&&str, &&str)| a == b;
    let start = before.iter().zip(&after).take_while(same).count();
    let end = before[start..]
        .iter()
        .rev()
        .zip(after[start..].iter().rev())
        .take_while(same)
        .count();
    let changed = (start..before.len() - end, start..after.len() - end);
    if changed.0.is_empty() && changed.1.is_empty() && old.is_some() {
        return None;
    }

    let from = start.saturating_sub(CONTEXT);
    let tail = end.min(CONTEXT);
    let range = |end: usize| {
        let count = end + tail - from;
        // A side without lines names the line before it.
        let first = from + usize::from(count > 0);
        format!("{first},{count}")
    };
    let mut patch = format!("diff --git {path} {path}\n");
    if old.is_none() {
        patch += &format!("new file mode 100644\n--- /dev/null\n+++ {path}\n");
    } else {
        patch += &format!("--- {path}\n+++ {path}\n");
    }
    if changed.0.is_empty() && changed.1.is_empty() {
        return Some(patch); // A new, empty file.
    }
    patch += &format!(
        "@@ -{} +{} @@\n",
        range(changed.0.end),
        range(changed.1.end)
    );
    let mut add = |sign: char, lines: &[&str]| {
        for line in lines {
            patch.push(sign);
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push_str("\n\\ No newline at end of file\n");
            }
        }
    };
    add(' ', &before[from..start]);
    add('-', &before[changed.0.clone()]);
    add('+', &after[changed.1]);
    add(' ', &before[changed.0.end..changed.0.end + tail]);
    Some(patch)
}

/// What a failed turn says. Agents often put what really happened into the error's data.
pub(super) fn error_message(message: &str, data: Option<&Value>) -> String {
    let details = data.and_then(|data| {
        let text = |name| field(data, name).and_then(Value::as_str);
        data.as_str()
            .or_else(|| text("details"))
            .or_else(|| text("message"))
    });
    match details {
        Some(details) if !message.contains(details) => format!("{message}: {details}"),
        _ => message.to_owned(),
    }
}

/// The usage v1 agents add to the end of a turn, if it has the total v2 requires.
pub(super) fn usage(result: &Value) -> Option<Value> {
    let usage = field(result, "usage")?;
    let mut usage = object(usage.clone());
    usage.retain(|_, value| !value.is_null());
    if !usage.contains_key("totalTokens") {
        let count = |name| usage.get(name).and_then(Value::as_u64);
        let total = count("inputTokens")? + count("outputTokens")?;
        usage.insert("totalTokens".into(), json!(total));
    }
    Some(Value::Object(usage))
}
