//! The user's hooks (`hooks.json`) in the agents dialog. Others change the file too, so it is read again
//! and again while the tab is shown, and before each change.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use agentpool_core::hooks::{self, FILE_NAME, Run};
use serde_json::Value;

use super::{ActiveModal, AgentsTab, AppState};

/// What was found.
#[derive(Debug, Clone, Default)]
pub enum HooksView {
    #[default]
    Loading,
    /// None if there is no file.
    Hooks(Vec<HookView>),
    /// The file can't be read. The hooks from before stay in use.
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct HookView {
    pub place: HookPlace,
    /// As it is in the file, also if it can't be used.
    pub written: Value,
    /// Why it is not used.
    pub problem: Option<String>,
    /// The last times it fired in this app, latest first.
    pub runs: Vec<Run>,
}

/// Which entry of the file, see [`hooks::Entry`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookPlace {
    pub id: String,
    pub nth: usize,
}

#[derive(Debug, Clone)]
pub enum HookAction {
    TurnOn(HookPlace),
    TurnOff(HookPlace),
    Delete(HookPlace),
}

#[derive(Default)]
pub struct HooksState {
    pub view: HooksView,
    /// Why the last change failed.
    pub error: Option<String>,
    /// A change is being written.
    pub busy: bool,
    /// The worker looks again and again as long as this is there.
    watch: Option<Arc<()>>,
}

pub fn look_at_hooks(file: &Path) -> HooksView {
    let entries = match hooks::read(file) {
        Ok(entries) => entries,
        Err(error) => return HooksView::Failed(format!("{error:#}")),
    };
    let view = |entry: hooks::Entry| {
        // They are kept by ID, and only the first one with an ID can run.
        let mut runs = match entry.nth {
            0 => hooks::runs(file, &entry.id),
            _ => Vec::new(),
        };
        runs.reverse();
        HookView {
            place: HookPlace {
                id: entry.id,
                nth: entry.nth,
            },
            written: entry.written,
            problem: entry.hook.err(),
            runs,
        }
    };
    HooksView::Hooks(entries.into_iter().map(view).collect())
}

pub fn act_on_hook(file: &Path, action: HookAction) -> Result<(), String> {
    let done = match action {
        HookAction::TurnOn(it) => hooks::set_disabled(file, &it.id, it.nth, false),
        HookAction::TurnOff(it) => hooks::set_disabled(file, &it.id, it.nth, true),
        HookAction::Delete(it) => hooks::remove_nth(file, &it.id, it.nth),
    };
    done.map_err(|error| format!("{error:#}"))
}

impl AppState {
    pub fn hooks_file(&self) -> PathBuf {
        self.agent_profiles.path().with_file_name(FILE_NAME)
    }

    fn shows_hooks(&self) -> bool {
        self.active_modal == Some(ActiveModal::AgentsManager)
            && self.agents_modal.tab == AgentsTab::Hooks
    }

    /// Look at the hooks as long as their tab is shown.
    pub fn watch_hooks(&mut self) {
        if !self.shows_hooks() || self.agents_modal.hooks.watch.is_some() {
            return;
        }
        if let Some(runtime) = &self.runtime {
            let watch = Arc::new(());
            runtime.watch_hooks(self.hooks_file(), Arc::downgrade(&watch));
            self.agents_modal.hooks.watch = Some(watch);
        }
    }

    pub fn hooks_seen(&mut self, view: HooksView) {
        let is_shown = self.shows_hooks();
        let hooks = &mut self.agents_modal.hooks;
        hooks.view = view;
        if !is_shown {
            hooks.watch = None;
        }
    }

    pub fn act_on_hook(&mut self, action: HookAction) {
        // Pressed twice: the second one would be about another entry by then.
        if self.agents_modal.hooks.busy {
            return;
        }
        if let Some(runtime) = &self.runtime {
            runtime.act_on_hook(self.hooks_file(), action);
            self.agents_modal.hooks.busy = true;
            self.agents_modal.hooks.error = None;
        }
    }

    pub fn hook_changed(&mut self, result: Result<(), String>, view: HooksView) {
        let hooks = &mut self.agents_modal.hooks;
        hooks.busy = false;
        hooks.error = result.err();
        hooks.view = view;
    }
}

/// With real commands of `sh` as hooks and a process as the agent.
#[cfg(all(test, unix))]
pub(super) mod tests {
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    use agentpool_core::services::agent::{AgentProfile, AgentProfileStore};
    use agentpool_core::settings::AppSettingsStore;
    use agentpool_core::thread::{AssistantChunk, ThreadEntry};
    use rune::{Env, Runtime};
    use serde_json::json;

    use super::*;

    const PATIENCE: Duration = Duration::from_secs(30);

    /// The whole app without a window, in a folder of its own.
    pub(in crate::state) struct App {
        pub rt: Runtime<AppState>,
        pub folder: PathBuf,
    }

    /// `cargo test` builds the examples too, somewhere above the program of the tests.
    fn agent() -> PathBuf {
        let tests = std::env::current_exe().unwrap();
        let mut programs = tests
            .ancestors()
            .map(|it| it.join("examples/app_fake_agent"));
        programs.find(|it| it.is_file()).expect("the fake agent")
    }

    /// A profile of it. It keeps files in its home folder.
    fn fake(id: &str, folder: &Path) -> AgentProfile {
        let home = folder.display().to_string();
        let env = BTreeMap::from([("HOME".to_owned(), home)]);
        AgentProfile::custom(id, id.to_uppercase(), agent(), vec![], env)
    }

    impl App {
        /// With a session of the fake agent.
        pub fn start(name: &str, hooks: Value) -> Self {
            let folder = format!("agentpool-hooks-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            let folder = folder.canonicalize().unwrap();

            let mut s = AppState::init();
            s.settings_store = AppSettingsStore::empty(folder.join("settings.json"));
            s.session_setup.mcp_servers.clear();
            s.session_setup.workspace_mcp = None;
            s.connections[0].cwd = folder.clone();
            s.closed_own_cwd = folder.clone();
            s.agent_profiles = AgentProfileStore::empty(folder.join("agents.json"));
            s.agent_profiles.upsert(fake("fake", &folder));
            let env = Env {
                system_dark: true,
                scale: 1.0,
            };
            let rt = Runtime::new(s, crate::ui::view, (1320.0, 860.0), env);
            let mut app = Self { rt, folder };
            app.write(&hooks);
            app.rt.update(|s, _| AppState::setup(s, Arc::new(|| {})));
            app.until("the agent", |s| s.active_connection().is_connected());
            app.rt.update(|s, _| s.connect_profile_by_id("fake"));
            app.until("a session", |s| {
                s.active_connection().active_session_id.is_some()
            });
            app
        }

        /// The last things in the conversation, as they were said.
        pub fn talk(&self) -> Vec<String> {
            let thread = &self.rt.state.active_session().thread;
            let text = |entry: &ThreadEntry| match entry {
                ThreadEntry::User(message) => format!("user: {}", message.content),
                ThreadEntry::Assistant(message) => {
                    let chunks = message.chunks.iter();
                    let texts = chunks.filter_map(|chunk| match chunk {
                        AssistantChunk::Text { content, .. } => Some(content.to_string()),
                        _ => None,
                    });
                    format!("agent: {}", texts.collect::<String>())
                }
                ThreadEntry::Error(error) => format!("error: {}", error.content),
                other => format!("{other:?}"),
            };
            thread.entries().iter().map(text).collect()
        }

        fn write(&self, hooks: &Value) {
            let new = self.folder.join("new");
            std::fs::write(&new, hooks.to_string()).unwrap();
            std::fs::rename(new, self.folder.join(FILE_NAME)).unwrap();
        }

        fn written(&self) -> Value {
            let text = std::fs::read_to_string(self.folder.join(FILE_NAME)).unwrap();
            serde_json::from_str(&text).unwrap()
        }

        fn frame(&mut self) {
            self.rt.update(|s, tx| {
                AppState::poll(s, 0.0, tx);
            });
            self.rt.frame(1.0 / 60.0);
        }

        pub fn until(&mut self, what: &str, is_so: impl Fn(&AppState) -> bool) {
            let start = Instant::now();
            loop {
                self.frame();
                if is_so(&self.rt.state) {
                    return;
                }
                let error = &self.rt.state.active_connection().last_error;
                let talk = self.talk();
                assert!(start.elapsed() < PATIENCE, "{what}: {talk:?} {error:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        /// Prompt the agent and wait until its turn is over. Returns what was new.
        pub fn prompt(&mut self, text: &str) -> Vec<String> {
            let before = self.talk().len();
            let target = self.rt.state.focused_pane_target();
            self.rt.update(|s, _| {
                s.dispatch_prompt_for(&target, text.into(), vec![], vec![]);
            });
            self.until(text, |s| !s.active_session().thread.is_running());
            self.talk().split_off(before)
        }

        fn hooks(&self) -> &[HookView] {
            match &self.rt.state.agents_modal.hooks.view {
                HooksView::Hooks(hooks) => hooks,
                other => panic!("{other:?}"),
            }
        }

        /// What came of a hook, as the tab has it.
        fn outcomes(&self, hook: usize) -> Vec<&str> {
            let runs = self.hooks()[hook].runs.iter();
            runs.map(|run| &*run.outcome).collect()
        }

        fn press(&mut self, key: &str) {
            let ([x, y, w, h], _) = self.rt.presented(key).expect(key);
            let (x, y) = (x + w / 2.0, y + h / 2.0);
            self.rt.pointer_move(x, y);
            self.rt.pointer_down(x, y);
            self.rt.pointer_up(x, y);
        }
    }

    impl Drop for App {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn hooks_work_on_the_agents_of_the_app_and_the_tab_shows_it() {
        let deny = json!({
            "id": "no-rm",
            "when": ".message.method == \"session/request_permission\" and (.tool.rawInput | tostring | test(\"rm\"))",
            "run": "echo no >&2; exit 2",
            "wait": true,
        });
        let short = json!({
            "id": "short",
            "when": ".message.method == \"session/prompt\"",
            "set": ".message | .params.prompt[0].text += \", in short\"",
        });
        let done = json!({
            "id": "done",
            "when": ".text",
            "run": "jq -r '.agent.name + \": \" + .text' >> done",
        });
        let mut app = App::start("work", json!([deny, done]));

        // Refused, and the user is not asked.
        let said = app.prompt("permission");
        assert!(
            said.contains(&"agent: permission: no".to_owned()),
            "{said:?}"
        );
        assert!(
            app.rt
                .state
                .active_session()
                .thread
                .pending_permissions()
                .is_empty()
        );

        // A changed file counts from the next message on.
        let said = app.prompt("Hello");
        assert!(!format!("{said:?}").contains("in short"), "{said:?}");
        app.write(&json!([deny, done, short]));
        let said = app.prompt("Hello");
        assert!(
            format!("{said:?}").contains("agent: Hello, in short"),
            "{said:?}"
        );

        // At the end of each turn, in the folder of the session.
        let log = app.folder.join("done");
        let lines = || std::fs::read_to_string(&log).unwrap_or_default();
        app.until("three turns", |_| lines().lines().count() == 3);
        assert!(lines().starts_with("FAKE: permission: no\n"), "{}", lines());

        app.rt.update(|s, _| {
            s.agents_modal.tab = AgentsTab::Hooks;
            s.open_agents_modal();
        });
        app.until("the hooks", |s| {
            matches!(s.agents_modal.hooks.view, HooksView::Hooks(_))
        });
        assert_eq!(app.outcomes(0), ["denied it"]);
        assert_eq!(app.outcomes(1), ["ran"; 3]);
        assert_eq!(app.outcomes(2), ["changed the message"]);
        let agent = app.hooks()[0].runs[0].agent.as_deref();
        assert_eq!(agent, Some("fake"));
        for key in ["hook-no-rm-0", "hook-done-0", "hook-short-0"] {
            assert!(app.rt.presented(key).is_some(), "{key}");
        }
    }

    #[test]
    fn a_prompt_that_a_hook_refuses_says_why() {
        let hook = json!({
            "id": "no-keys",
            "when": ".message.method == \"session/prompt\" and (.message.params.prompt | tostring | test(\"key\"))",
            "run": "echo 'There is a key in it.' >&2; exit 2",
            "wait": true,
        });
        let mut app = App::start("refuse", json!([hook]));
        let said = app.prompt("my key");
        assert!(
            format!("{said:?}").contains("There is a key in it."),
            "{said:?}"
        );
        let said = app.prompt("Hello");
        assert!(format!("{said:?}").contains("agent: Hello"), "{said:?}");
    }

    #[test]
    fn agents_without_a_profile_or_asked_by_another_one_have_hooks_too() {
        let deny = json!({
            "id": "deny",
            "when": ".message.method == \"session/request_permission\" and (.agent.id == null or .agent.id == \"helper\")",
            "run": "exit 2",
            "wait": true,
        });
        let mut app = App::start("others", json!([deny]));
        let helper = fake("helper", &app.folder);
        let (tx, answer) = async_channel::bounded(1);
        app.rt.update(|s, _| {
            s.agent_profiles.upsert(helper);
            let settings = s.settings_store.settings_mut();
            settings.workspace_mcp_allow_delegation = true;
            let (agent, prompt) = ("HELPER".into(), "permission".into());
            s.handle_mcp_ask_agent(1, agent, prompt, None, None, false, tx);
        });
        app.until("the helper's answer", |_| !answer.is_empty());
        let answer = format!("{:?}", answer.try_recv().unwrap());
        assert!(answer.contains("permission: no"), "{answer}");

        let home = app.folder.display();
        let command = format!("env HOME={home} {}", agent().display());
        app.rt.update(|s, _| s.connect_quick_command(&command));
        app.until("no session", |s| {
            s.active_connection().active_session_id.is_none()
        });
        app.until("another session", |s| {
            s.active_connection().active_session_id.is_some()
        });
        let said = app.prompt("permission");
        assert_eq!(said.last().unwrap(), "agent: permission: no");
        let runs = hooks::runs(&app.folder.join(FILE_NAME), "deny");
        let agents: Vec<_> = runs.iter().map(|run| run.agent.as_deref()).collect();
        assert_eq!(agents, [Some("helper"), None]);
    }

    #[test]
    fn the_tab_changes_one_hook_and_keeps_what_others_have_written() {
        let hook = |id: &str| json!({ "id": id, "when": "false", "run": "true" });
        let mut app = App::start(
            "change",
            json!([hook("a"), hook("b"), { "id": "a", "x": 1 }]),
        );
        app.rt.update(|s, _| {
            s.agents_modal.tab = AgentsTab::Hooks;
            s.open_agents_modal();
        });
        app.until(
            "the hooks",
            |s| matches!(&s.agents_modal.hooks.view, HooksView::Hooks(hooks) if hooks.len() == 3),
        );
        assert!(app.hooks()[2].problem.is_some());

        // The tab has not seen this yet.
        let mut changed = hook("b");
        changed["when"] = json!("true");
        app.write(&json!([hook("c"), changed, hook("a"), { "id": "a", "x": 1 }]));
        app.press("hook-b-0-switch");
        app.until("off", |s| !s.agents_modal.hooks.busy);
        changed["disabled"] = json!(true);
        let expected = json!([hook("c"), changed, hook("a"), { "id": "a", "x": 1 }]);
        assert_eq!(app.written(), expected);
        app.until("the change", |s| {
            matches!(&s.agents_modal.hooks.view, HooksView::Hooks(hooks)
                if hooks.len() == 4 && hooks[1].written["disabled"] == true)
        });
        app.frame();
        app.press("hook-a-1-delete");
        app.until("deleted", |s| !s.agents_modal.hooks.busy);
        app.frame();
        app.press("hook-b-0-switch");
        app.until("on", |s| !s.agents_modal.hooks.busy);
        changed = hook("b");
        changed["when"] = json!("true");
        assert_eq!(app.written(), json!([hook("c"), changed, hook("a")]));

        // What others do shows by itself, also that it went wrong.
        std::fs::write(app.folder.join(FILE_NAME), "[{").unwrap();
        app.until("the problem", |s| {
            matches!(s.agents_modal.hooks.view, HooksView::Failed(_))
        });
        app.frame();
        assert!(app.rt.presented("hooks-problem").is_some());
        app.write(&json!([]));
        app.until(
            "none",
            |s| matches!(&s.agents_modal.hooks.view, HooksView::Hooks(hooks) if hooks.is_empty()),
        );
        assert!(app.rt.presented("hooks-where").is_some());
    }
}
