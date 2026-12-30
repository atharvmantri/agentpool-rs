//! The sidebar's section with the sessions of the shared server, whoever has begun them.

use agentpool_core::shared_server::{SharedSession, SharedState};
use agentpool_core::thread::{format_relative_time, normalize_dir_key};
use rune::{El, col};
use rune_kit::shell::{RowStatus, Sidebar, SidebarRow, SidebarSection};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use rune_theme_opencode::icons;

use crate::state::{AppState, Place};

/// So many that have ended are shown at first.
const FEW: usize = 5;

/// What the section depends on, besides the connections.
pub fn version(s: &AppState) -> u64 {
    use std::hash::{DefaultHasher, Hash as _, Hasher as _};
    let mut hasher = DefaultHasher::new();
    s.shared_sessions_expanded.hash(&mut hasher);
    for session in &s.shared_sessions {
        (&session.agent, &session.session, &session.title).hash(&mut hasher);
        (session.updated_at, session.state as u8).hash(&mut hasher);
    }
    hasher.finish()
}

/// Whether the search, the agent and the folder that the sidebar is limited to leave it.
fn is_wanted(s: &AppState, session: &SharedSession) -> bool {
    if let Some(id) = s.sidebar_connection_filter_id {
        let mut connections = s.connections.iter();
        let only = connections.find(|conn| conn.id == id);
        if only.is_some_and(|conn| conn.active_profile_id.as_ref() != Some(&session.agent)) {
            return false;
        }
    }
    let only_here = s.settings_store.settings().filter_sessions_by_cwd;
    let here = &s.active_connection().cwd;
    if only_here && normalize_dir_key(&session.cwd) != normalize_dir_key(here) {
        return false;
    }
    let query = s.sidebar_search.text.trim().to_lowercase();
    let cwd = session.cwd.display().to_string();
    let client = session.client.as_deref().unwrap_or_default();
    let texts = [&session.title, &session.agent_name, &cwd, client];
    query.is_empty()
        || texts
            .iter()
            .any(|text| text.to_lowercase().contains(&query))
}

/// Add the section to the sidebar, and say whether it has anything.
pub fn add(sidebar: Sidebar, s: &AppState, k: &Kit) -> (Sidebar, bool) {
    let sessions = s.shared_sessions.iter().filter(|it| is_wanted(s, it));
    let (idle, busy): (Vec<_>, Vec<_>) = sessions.partition(|it| it.state == SharedState::Idle);
    if idle.is_empty() && busy.is_empty() {
        return (sidebar, false);
    }
    let shown = if s.shared_sessions_expanded {
        idle.len()
    } else {
        FEW
    };
    let mut section = SidebarSection::new("Shared server")
        .key("sec-shared")
        .count(idle.len() + busy.len());
    for session in busy.into_iter().chain(idle.iter().take(shown).copied()) {
        section = section.row(row(s, session, k));
    }
    let mut sidebar = sidebar.section(section);
    if idle.len() > FEW {
        let label = match s.shared_sessions_expanded {
            true => "Show fewer".to_owned(),
            false => format!("Show {} more", idle.len() - FEW),
        };
        sidebar = sidebar.child(
            Button::new(label)
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .on_press(|app: &mut AppState| {
                    app.shared_sessions_expanded = !app.shared_sessions_expanded;
                })
                .build(k)
                .key("shared-more"),
        );
    }
    (sidebar, true)
}

fn row(s: &AppState, session: &SharedSession, k: &Kit) -> El {
    let SharedSession {
        agent,
        session: id,
        title,
        ..
    } = session;
    let key = format!("shared-{agent}-{id}");
    let open = s.open_shared(session);
    let is_selected = open.is_some_and(|conn| {
        conn.id == s.active_connection_id && conn.active_session_id.as_ref() == Some(id)
    });
    let is_unread = open.is_some_and(|conn| conn.open_sessions[id].has_unread);
    let who = match (&session.script, &session.client) {
        (Some(_), Some(client)) => format!(" for a script of {client}"),
        (Some(_), None) => " for a script".to_owned(),
        (None, Some(client)) => format!(" for {client}"),
        (None, None) => String::new(),
    };
    let (what, status) = match session.state {
        SharedState::Waiting => ("Needs an answer".to_owned(), Some(RowStatus::Attention)),
        SharedState::Running => ("Running".to_owned(), Some(RowStatus::Busy)),
        SharedState::Idle => {
            let updated = session.updated_at.to_rfc3339();
            let when = format_relative_time(Some(&updated)).unwrap_or_default();
            (when, is_unread.then_some(RowStatus::Unread))
        }
    };
    let menu_key = format!("{key}-menu");
    let (menu_to_toggle, for_select) = (menu_key.clone(), (agent.clone(), id.clone()));
    let mut row = SidebarRow::new(title.clone())
        .subtitle(format!("{what} · {}{who}", session.agent_name))
        .icon(&icons::SERVER)
        .selected(is_selected)
        .on_select(move |app: &mut AppState, _| {
            app.open_select = None;
            app.open_shared_session(&for_select.0, &for_select.1, Place::Here);
        })
        .trailing(
            IconButton::new(&icons::OUTLINE_DOTS)
                .variant(IconButtonVariant::GhostMuted)
                .help(format!("Actions for {title}"))
                .on_press(move |app: &mut AppState| {
                    let is_open = app.open_select.as_ref() == Some(&menu_to_toggle);
                    app.open_select = (!is_open).then(|| menu_to_toggle.clone());
                })
                .build(k)
                .key(format!("{key}-actions")),
        );
    if session.state == SharedState::Waiting {
        row = row.subtitle_color(k.c.warning.fg);
    }
    if let Some(status) = status {
        row = row.status(status);
    }
    let mut whole = col().key(key.clone()).w_full().child(row.build(k));
    if s.open_select.as_ref() == Some(&menu_key) {
        let action = |label: &str, icon, place| {
            let (agent, id) = (agent.clone(), id.clone());
            Button::new(label)
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Regular)
                .icon(icon)
                .on_press(move |app: &mut AppState| {
                    app.open_select = None;
                    app.open_shared_session(&agent, &id, place);
                })
                .build(k)
                .key(format!("{key}-{label}"))
        };
        whole = whole.child(
            col()
                .key(menu_key)
                .w_full()
                .pl(32.0)
                .gap(2.0)
                .child(action("Open in split", &icons::LAYOUT_RIGHT, Place::Split))
                .child(action("Open in new tab", &icons::PLUS_SMALL, Place::Tab)),
        );
    }
    whole
}
