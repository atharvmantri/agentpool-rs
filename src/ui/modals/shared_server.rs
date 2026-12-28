//! The agents dialog's tab about the shared `agentpool-mcp serve`: what runs there, and for whom.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};

use agentpool_core::activity::format_duration;
use agentpool_core::shared_server::{Overview, RunningAgent, RunningPrompt};
use rune::{El, col, row, spacer, text};
use rune_kit::{Badge, BadgeVariant, Button, ButtonVariant, ControlSize, Kit};

use crate::state::{AppState, SharedServerAction, SharedServerView};

pub(super) fn render(s: &AppState, k: &Kit) -> El {
    let shared = &s.agents_modal.shared_server;
    let mut body = col().key("shared-server").w_full().gap(8.0);
    if let Some(error) = &shared.error {
        body = body.child(
            text(error.clone())
                .key("shared-server-error")
                .font(k.ty.small)
                .color(k.c.danger.fg)
                .w_full()
                .px(8.0)
                .wrap(),
        );
    }
    let action = |label: &str, action: SharedServerAction| {
        Button::new(label)
            .control_size(ControlSize::Regular)
            .disabled(shared.busy)
            .on_press(move |app: &mut AppState| app.act_on_shared_server(action.clone()))
    };
    let stop = || {
        action("Stop server", SharedServerAction::Stop)
            .variant(ButtonVariant::GhostMuted)
            .help("End the server and its agents, for all clients")
            .build(k)
    };
    match &shared.view {
        SharedServerView::Loading => body.child(note("Looking for the shared server…", k)),
        SharedServerView::Failed(error) => body
            .child(head(&format!("The shared server does not answer: {error}"), k).child(stop())),
        SharedServerView::OtherVersion(version) => body
            .child(head(&format!("A shared server of version {version} runs."), k).child(stop()))
            .child(note(
                "Programs that use this version of agentpool-mcp work without it.",
                k,
            )),
        SharedServerView::None(program) => {
            let start = match program {
                Some(program) => action("Start", SharedServerAction::Start(program.clone()))
                    .variant(ButtonVariant::Contrast)
                    .help("It goes on when the app is closed")
                    .build(k),
                None => text("agentpool-mcp serve")
                    .font(k.ty.mono)
                    .color(k.c.text_base),
            };
            body.child(head("No shared server runs.", k).child(start))
                .child(note(
                    "With one, all programs that use agentpool-mcp share the same agent processes, \
                     and you see here what they do. Without it, each starts its own.",
                    k,
                ))
        }
        SharedServerView::Running(Overview { prompts, agents }) => {
            let count = match prompts.len() {
                0 => "Nothing runs right now.".to_owned(),
                1 => "1 running prompt".to_owned(),
                many => format!("{many} running prompts"),
            };
            body = body.child(head(&count, k).child(stop()));
            for (ix, prompt) in prompts.iter().enumerate() {
                let mut card = card(k)
                    .key(format!("shared-prompt-{ix}"))
                    .child(about_prompt(s, prompt, k));
                if let Some(session) = &prompt.session {
                    let cancel = SharedServerAction::Cancel {
                        agent: prompt.agent.clone(),
                        session: session.clone(),
                    };
                    card = card.child(
                        action("Cancel", cancel)
                            .variant(ButtonVariant::GhostMuted)
                            .help("Cancel this prompt. Its session stays.")
                            .build(k),
                    );
                }
                body = body.child(card);
            }
            if !agents.is_empty() {
                body = body.child(
                    text("Agent processes")
                        .key("shared-agents-label")
                        .font(k.ty.small_medium)
                        .color(k.c.text_muted)
                        .px(8.0)
                        .pt(8.0),
                );
            }
            for agent in agents {
                body = body.child(about_agent(s, agent, k));
            }
            body
        }
    }
}

/// The first line, with room for a button at its end.
fn head(title: &str, k: &Kit) -> El {
    row()
        .key("shared-server-head")
        .w_full()
        .px(8.0)
        .min_w(0.0)
        .center_y()
        .gap(8.0)
        .child(
            text(title.to_owned())
                .font(k.ty.small_medium)
                .color(k.c.text_base)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(spacer())
}

fn note(note: &str, k: &Kit) -> El {
    text(note.to_owned())
        .key("shared-server-note")
        .font(k.ty.small)
        .color(k.c.text_muted)
        .w_full()
        .px(8.0)
        .wrap()
}

fn card(k: &Kit) -> El {
    row()
        .w_full()
        .min_w(0.0)
        .padding(8.0)
        .center_y()
        .gap(8.0)
        .radius(k.radius.md)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
}

fn about_prompt(s: &AppState, prompt: &RunningPrompt, k: &Kit) -> El {
    let small = |content: String| {
        text(content)
            .font(k.ty.small)
            .color(k.c.text_muted)
            .min_w(0.0)
            .truncate()
    };
    let client = prompt.client.as_deref().unwrap_or("unknown client");
    let since = duration(prompt.seconds);
    let mut title = row()
        .w_full()
        .min_w(0.0)
        .center_y()
        .gap(6.0)
        .child(name(s, &prompt.agent, k))
        .child(small(format!("for {client}, {since}")).shrink());
    if prompt.waits_for_answer {
        title = title.child(
            Badge::new("Waits for an answer")
                .variant(BadgeVariant::Warning)
                .build(k),
        );
    }
    let session = prompt.session.as_deref().unwrap_or("starting…");
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(title)
        .child(small(prompt.prompt.clone()).w_full())
        .child(
            text(format!("{} · {session}", folder(&prompt.cwd)))
                .font(k.ty.mono)
                .color(k.c.text_faint)
                .w_full()
                .min_w(0.0)
                .truncate(),
        )
}

fn about_agent(s: &AppState, agent: &RunningAgent, k: &Kit) -> El {
    let state = match agent.idle_seconds {
        Some(seconds) => format!("unused for {}", duration(seconds)),
        None => "working".to_owned(),
    };
    card(k)
        .key(format!("shared-agent-{}", agent.id))
        .child(name(s, &agent.id, k))
        .child(spacer())
        .child(text(state).font(k.ty.small).color(k.c.text_muted))
}

fn duration(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else {
        format_duration(seconds * 1000)
    }
}

/// The agent's name in the app, if it still has it.
fn name(s: &AppState, id: &str, k: &Kit) -> El {
    let profile = s.agent_profiles.find(id);
    text(profile.map_or_else(|| id.to_owned(), |profile| profile.name.clone()))
        .font(k.ty.small_medium)
        .color(k.c.text_base)
        .shrink()
        .min_w(0.0)
        .truncate()
}

/// Its end says most, and there is little room.
fn folder(cwd: &Path) -> String {
    let parts: Vec<_> = cwd.iter().collect();
    if parts.len() <= 3 {
        return cwd.display().to_string();
    }
    let end: PathBuf = parts[parts.len() - 2..].iter().collect();
    format!("…{MAIN_SEPARATOR}{}", end.display())
}
