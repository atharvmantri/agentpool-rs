//! The sessions of the shared server's agents (`docs/shared-sessions.md`). They are listed as the server
//! tells them, and loaded over a connection to their agent there when one is opened. From then on that is
//! a connection like others, except that only its sessions are of interest.

use agentpool_core::delegation::ConnectionId;
use agentpool_core::notifications::{NotificationEventKind, should_notify};
use agentpool_core::services::agent::{
    AgentLaunchTarget, AgentRequest, ConnectionStatus, SessionSetupOptions, SessionSummary,
};
use agentpool_core::shared_server::{SharedSession, SharedState};
use async_channel::unbounded;

use super::{AppState, ConnectionState, WorkspaceTab};

/// Where to show a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Instead of the one in the focused pane.
    Here,
    Split,
    Tab,
}

fn summary(session: &SharedSession) -> SessionSummary {
    SessionSummary {
        session_id: session.session.clone(),
        cwd: session.cwd.clone(),
        additional_directories: Vec::new(),
        title: Some(session.title.clone()),
        updated_at: Some(session.updated_at.to_rfc3339()),
        archived: false,
    }
}

impl AppState {
    pub fn shared_sessions_seen(&mut self, sessions: Vec<SharedSession>) {
        let before = std::mem::replace(&mut self.shared_sessions, sessions);
        for conn in &mut self.connections {
            if let Some(agent) = &conn.shared {
                let sessions = self.shared_sessions.iter();
                let own = sessions.filter(|session| session.agent == *agent);
                let own = own.map(summary).collect();
                conn.session_list.apply_listed(own, None, false);
            }
        }
        // An open one tells itself what it asks.
        let is_news = |session: &&SharedSession| {
            session.state == SharedState::Waiting
                && self.open_shared(session).is_none()
                && !before.iter().any(|old| {
                    (&old.agent, &old.session, old.state)
                        == (&session.agent, &session.session, session.state)
                })
        };
        let news: Vec<_> = self.shared_sessions.iter().filter(is_news).collect();
        let is_wanted = should_notify(
            self.settings_store.settings().desktop_notifications,
            false,
            self.window_focused,
            NotificationEventKind::AttentionRequired,
        );
        for session in news.into_iter().filter(|_| is_wanted) {
            let body = format!("Answer needed in {}", session.title);
            #[cfg(test)]
            self.notified.push(body.clone());
            if let Some(runtime) = &self.runtime {
                runtime.notify_desktop(session.agent_name.clone(), body);
            }
        }
    }

    /// The connection where a session of the server is open.
    pub fn open_shared(&self, session: &SharedSession) -> Option<&ConnectionState> {
        self.connections.iter().find(|conn| {
            conn.shared.as_ref() == Some(&session.agent)
                && conn.open_sessions.contains_key(&session.session)
        })
    }

    /// Show a session of the server, and load it if it is not open yet.
    pub fn open_shared_session(&mut self, agent: &str, session: &str, place: Place) {
        let mut sessions = self.shared_sessions.iter();
        let Some(found) = sessions.find(|it| it.agent == agent && it.session == session) else {
            return;
        };
        let found = found.clone();
        let conn = self
            .connections
            .iter()
            .find(|conn| conn.shared.as_deref() == Some(agent));
        let conn_id = match conn {
            Some(conn) => conn.id,
            None => self.add_shared_connection(&found),
        };
        match place {
            Place::Here => {
                self.active_connection_id = conn_id;
                self.resume_or_switch_session(session);
            }
            Place::Split => {
                self.open_session_in_split(conn_id, session.to_owned());
            }
            Place::Tab => self.open_session_in_new_tab(conn_id, session.to_owned()),
        }
        self.start_connection(conn_id);
    }

    fn add_shared_connection(&mut self, session: &SharedSession) -> ConnectionId {
        let id = self.next_connection_id;
        self.next_connection_id += 1;
        let request_tx = match &self.runtime {
            Some(runtime) => runtime.spawn_connection(id, None),
            None => unbounded().0,
        };
        let label = format!("{} on the shared server", session.agent_name);
        let mut conn = ConnectionState::new(id, label, session.cwd.clone(), request_tx);
        conn.shared = Some(session.agent.clone());
        conn.delegated = true;
        let sessions = self.shared_sessions.iter();
        let own = sessions.filter(|it| it.agent == session.agent);
        let own = own.map(summary).collect();
        conn.session_list.apply_listed(own, None, false);
        self.connections.push(conn);
        id
    }

    /// Connect to the server again. Sessions that it does not have any more, as it is another one now,
    /// can't be loaded.
    pub(super) fn connect_shared(&mut self, id: ConnectionId) {
        let agents = self.agent_profiles.path().to_owned();
        let sessions = &self.shared_sessions;
        let Some(conn) = self.connections.iter_mut().find(|conn| conn.id == id) else {
            return;
        };
        let Some(agent) = conn.shared.clone() else {
            return;
        };
        let is_known = |id: &String| {
            let mut sessions = sessions.iter();
            sessions.any(|it| it.agent == agent && it.session == *id)
        };
        let open = conn.open_sessions.keys();
        let gone: Vec<String> = open.filter(|id| !is_known(id)).cloned().collect();
        for session in &gone {
            conn.remove_open_session(session);
        }
        let target = AgentLaunchTarget::Shared {
            name: conn.label.clone(),
            agents,
            agent,
        };
        conn.status = ConnectionStatus::Connecting(conn.label.clone());
        conn.last_connect_target = Some(target.clone());
        conn.last_error = None;
        let cwd = conn.cwd.clone();
        conn.record_outgoing("connect", conn.label.clone());
        // The user's hooks and MCP servers are applied by the server.
        let setup = SessionSetupOptions::default();
        conn.send(AgentRequest::Connect { target, cwd, setup });
        for session in gone {
            self.on_session_removed_in_workspace(id, &session);
        }
    }

    /// Nothing new begins on the shared server: go to the user's own connection to the same agent, or
    /// else to another one of theirs.
    pub(super) fn leave_shared_connection(&mut self) {
        let Some(agent) = &self.active_connection().shared else {
            return;
        };
        let own = |conn: &&ConnectionState| !conn.delegated;
        let same = |conn: &&ConnectionState| {
            conn.active_profile_id.as_ref() == Some(agent) && conn.is_connected()
        };
        let connections = || self.connections.iter().filter(own);
        let found = connections().find(same);
        let found = found.or_else(|| connections().find(|conn| conn.is_connected()));
        match found.or_else(|| connections().next()).map(|conn| conn.id) {
            Some(id) => self.active_connection_id = id,
            None => {
                self.add_connection();
            }
        }
    }

    /// As [`Self::leave_shared_connection`], for another agent than those that are connected: the user's
    /// connections with something on them stay as they are.
    pub(super) fn leave_shared_for_another_agent(&mut self) {
        if self.active_connection().shared.is_none() {
            return;
        }
        let is_unused = |conn: &&ConnectionState| {
            !conn.delegated
                && conn.status == ConnectionStatus::Disconnected
                && conn.active_profile_id.is_none()
                && conn.open_sessions.is_empty()
        };
        match self.connections.iter().find(is_unused).map(|conn| conn.id) {
            Some(id) => {
                self.active_connection_id = id;
                self.sync_focused_pane_from_active();
            }
            None => {
                self.add_connection();
            }
        }
    }

    /// Leave the sessions of the server that no tab shows any more. They go on there.
    pub(super) fn leave_unseen_shared_sessions(&mut self) {
        let tabs = self.workspace.panes.values().flat_map(|group| &group.tabs);
        let seen: Vec<(ConnectionId, String)> = tabs
            .filter_map(|tab| match tab {
                WorkspaceTab::Session {
                    connection_id,
                    session_id: Some(session),
                    ..
                } => Some((*connection_id, session.clone())),
                _ => None,
            })
            .collect();
        let mut unused = Vec::new();
        for conn in self.connections.iter_mut().filter(|c| c.shared.is_some()) {
            let open = conn.open_sessions.iter();
            let unseen = open.filter(|(id, session)| {
                !seen.contains(&(conn.id, (*id).clone())) && !session.has_draft()
            });
            for session_id in unseen.map(|(id, _)| id.clone()).collect::<Vec<_>>() {
                conn.remove_open_session(&session_id);
                conn.record_outgoing("session/close", &session_id);
                conn.send(AgentRequest::CloseSession { session_id });
            }
            if conn.open_sessions.is_empty() && conn.id != self.active_connection_id {
                unused.push(conn.id);
            }
        }
        for id in unused {
            self.close_connection(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use agentpool_core::shared_server::SharedState;
    use async_channel::Receiver;
    use rune::{Env, Runtime};

    use super::*;
    use crate::demo;

    const ENV: Env = Env {
        system_dark: true,
        scale: 1.0,
    };

    /// The demo with one of the server's sessions open, and what is sent on its connection.
    fn open() -> (AppState, ConnectionId, Receiver<AgentRequest>) {
        let mut s = AppState::init();
        demo::scene_shared_sessions(&mut s);
        let id = s.active_connection_id;
        let (tx, sent) = unbounded();
        s.connection_mut(id).unwrap().request_tx = tx;
        (s, id, sent)
    }

    #[test]
    fn the_sidebar_lists_them_and_opens_one() {
        let mut s = AppState::init();
        demo::scene_shared_sessions_list(&mut s);
        let mut rt = Runtime::new(s, crate::ui::view, (1320.0, 1400.0), ENV);
        let shows = |rt: &mut Runtime<AppState>, key: &str| {
            for _ in 0..30 {
                rt.frame(1.0 / 30.0);
            }
            rt.presented(key).is_some()
        };
        assert!(shows(&mut rt, "shared-codex-s1"));
        assert!(shows(&mut rt, "shared-gemini-s2"));
        assert!(!shows(&mut rt, "shared-codex-s9"));
        rt.update(|s, _| s.shared_sessions_expanded = true);
        assert!(shows(&mut rt, "shared-codex-s9"));

        rt.update(|s, _| s.open_shared_session("gemini", "s2", Place::Here));
        let conn = rt.state.active_connection();
        assert_eq!(conn.shared.as_deref(), Some("gemini"));
        assert_eq!(conn.active_session_id.as_deref(), Some("s2"));
        let Some(AgentLaunchTarget::Shared { agent, .. }) = &conn.last_connect_target else {
            panic!("{:?}", conn.last_connect_target);
        };
        assert_eq!(agent, "gemini");
        // One connection for each agent.
        rt.update(|s, _| s.open_shared_session("gemini", "s4", Place::Here));
        assert_eq!(rt.state.connections.len(), 3);

        // The server is gone, or there never was one.
        rt.update(|s, _| s.shared_sessions_seen(Vec::new()));
        assert!(!shows(&mut rt, "shared-codex-s1"));
    }

    #[test]
    fn what_is_new_begins_with_the_apps_own_agent() {
        let (mut s, id, sent) = open();
        let (tx, own) = unbounded();
        s.connection_mut(1).unwrap().request_tx = tx;
        s.create_new_session();
        assert_eq!(s.active_connection_id, 1);
        assert!(sent.is_empty());
        assert!(matches!(
            own.try_recv(),
            Ok(AgentRequest::NewSession { .. })
        ));
        // Nor is the server's session saved with the layout.
        s.open_shared_session("codex", "s1", Place::Here);
        assert_eq!(s.active_connection_id, id);
        assert_eq!(s.snapshot_workspace_layout(), None);
        // The hooks are the server's.
        s.reconnect_connection(id);
        let Ok(AgentRequest::Connect { target, setup, .. }) = sent.try_recv() else {
            panic!("no connect");
        };
        assert!(matches!(target, AgentLaunchTarget::Shared { .. }));
        assert_eq!(setup, SessionSetupOptions::default());
    }

    #[test]
    fn another_agent_takes_no_connection_that_is_used() {
        let connect: [fn(&mut AppState); 2] = [
            |s| s.connect_quick_command("other-agent"),
            |s| {
                let ids = s.agent_profiles.enabled().map(|it| it.id.clone());
                let has_none = |id: &String| {
                    let mut own = s.connections.iter();
                    !own.any(|it| it.active_profile_id.as_ref() == Some(id))
                };
                let id = ids.into_iter().find(has_none).unwrap();
                s.connect_profile_by_id(&id);
            },
        ];
        for connect in connect {
            let (mut s, shared, _sent) = open();
            // Also when the server is gone, and the connect bar is there.
            s.shared_sessions_seen(Vec::new());
            s.connection_mut(shared).unwrap().status = ConnectionStatus::Disconnected;
            let own = s.connection_mut(1).unwrap();
            assert!(own.is_connected());
            let open: Vec<_> = own.open_sessions.keys().cloned().collect();
            assert!(!open.is_empty());
            connect(&mut s);
            let own = s.connection_mut(1).unwrap();
            assert!(own.is_connected());
            assert_eq!(own.open_sessions.keys().cloned().collect::<Vec<_>>(), open);
            let new = s.active_connection();
            assert!(![1, shared].contains(&new.id));
            assert!(matches!(new.status, ConnectionStatus::Connecting(_)));
        }
    }

    #[test]
    fn closing_its_tab_leaves_a_session() {
        let (mut s, id, sent) = open();
        s.set_active_session_tab(1, Some("sess-arch".into()), None);
        s.sync_active_from_focused_pane();
        s.open_shared_session("codex", "s1", Place::Tab);
        assert_eq!(s.active_connection_id, id);
        assert!(s.close_active_tab_in_focused_pane());
        let sent: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok()).collect();
        assert!(
            matches!(&sent[..], [AgentRequest::CloseSession { session_id }, AgentRequest::Disconnect]
                if session_id == "s1"),
            "{sent:?}"
        );
        assert_eq!(s.connections.len(), 2);
        assert_eq!(s.active_connection_id, 1);
    }

    #[test]
    fn a_session_that_begins_to_wait_notifies_once() {
        let mut s = AppState::init();
        demo::scene_shared_sessions_list(&mut s);
        s.settings_store.settings_mut().desktop_notifications = true;
        s.notified.clear();
        let mut sessions = s.shared_sessions.clone();
        s.shared_sessions_seen(sessions.clone());
        assert!(s.notified.is_empty());
        sessions[1].state = SharedState::Waiting;
        s.shared_sessions_seen(sessions.clone());
        s.shared_sessions_seen(sessions);
        let told = ["Answer needed in Review the last commit. Look for races"];
        assert_eq!(s.notified, told);
    }
}

/// With the real server.
#[cfg(all(test, unix))]
mod server_tests {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::path::PathBuf;
    use std::process::{Child, Command, Stdio};

    use agentpool_core::services::agent::PermissionDecision;
    use agentpool_core::shared_server::{SharedServer, Wants};
    use serde_json::json;

    use super::super::hooks::tests::App;
    use super::*;

    /// One with the profiles of an [`App`].
    struct Server(Child, PathBuf);

    impl Server {
        /// `None` if only the app was built.
        fn start(agents: PathBuf) -> Option<Self> {
            let tests = std::env::current_exe().unwrap();
            let mut programs = tests.ancestors().map(|it| it.join("agentpool-mcp"));
            let program = programs.find(|program| program.is_file())?;
            let mut server = Command::new(program)
                .arg("serve")
                .arg("--agents")
                .arg(&agents)
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            let mut line = String::new();
            let stderr = server.stderr.take().unwrap();
            BufReader::new(stderr).read_line(&mut line).unwrap();
            assert!(line.starts_with("Serving"), "{line}");
            Some(Self(server, agents))
        }

        /// Have the agent asked by a client whose user can't be asked. Returns the answer once it is there.
        fn ask(&self, prompt: &str) -> std::thread::JoinHandle<String> {
            let agents = self.1.clone();
            let folder = agents.parent().unwrap().to_owned();
            let request = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {
                "name": "ask_agent",
                "arguments": { "agent": "fake", "prompt": prompt, "cwd": folder },
                "_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": { "name": "somebody", "version": "1" },
                    "io.modelcontextprotocol/clientCapabilities": {},
                },
            } });
            std::thread::spawn(move || {
                let server = SharedServer::find(&agents).unwrap();
                let mut stream = server.connect_for(Wants::Tools).unwrap();
                writeln!(stream, "{request}").unwrap();
                let mut answer = String::new();
                BufReader::new(stream).read_line(&mut answer).unwrap();
                answer
            })
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
            if let Ok(file) = SharedServer::file(&self.1) {
                let _ = std::fs::remove_file(file.with_extension("lock"));
                let _ = std::fs::remove_file(file);
            }
        }
    }

    #[test]
    fn a_session_is_watched_answered_and_prompted() {
        let mut app = App::start("shared", json!([]));
        app.rt.state.agent_profiles.save().unwrap();
        let agents = app.rt.state.agent_profiles.path().to_owned();
        let Some(server) = Server::start(agents) else {
            eprintln!("skipped: agentpool-mcp was not built");
            return;
        };
        // It shows by itself.
        server.ask("hello").join().unwrap();
        app.until("the session", |s| s.shared_sessions.len() == 1);
        // From now on somebody can be asked.
        let asked = server.ask("permission");
        app.until("a session that waits", |s| {
            let first = s.shared_sessions.first();
            first.is_some_and(|session| session.state == SharedState::Waiting)
        });
        let session = app.rt.state.shared_sessions[0].clone();
        assert_eq!(session.client.as_deref(), Some("somebody"));
        app.rt.update(|s, _| {
            s.open_shared_session("fake", &session.session, Place::Here);
        });
        app.until("the question", |s| {
            s.active_session().thread.pending_permissions().len() == 1
        });
        assert_eq!(app.talk()[0], "user: permission");
        let target = app.rt.state.focused_pane_target();
        app.rt.update(|s, _| {
            let id = s.active_session().thread.pending_permissions()[0].request_id;
            s.respond_permission_for(&target, id, PermissionDecision::Selected("yes".into()));
        });
        let answer = asked.join().unwrap();
        assert!(answer.contains("permission: yes"), "{answer}");
        app.until("the end", |s| !s.active_session().thread.is_running());
        assert_eq!(app.talk().last().unwrap(), "agent: permission: yes");

        // A prompt from here is seen once.
        let said = app.prompt("hello");
        assert_eq!(said[0], "user: hello");
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[1].starts_with("agent: hello (prompt 2"), "{said:?}");

        // What was shown stays when the server ends.
        let shown = app.talk();
        drop(server);
        app.until("the server's end", |s| {
            s.shared_sessions.is_empty() && !s.active_connection().is_connected()
        });
        assert_eq!(app.talk()[..shown.len()], shown);
    }
}
