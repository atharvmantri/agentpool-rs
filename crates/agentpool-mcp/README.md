# agentpool-mcp

An MCP server that lets one coding agent ask others: Claude Code asks Codex for a review, or the
other way round. The others run over [ACP](https://agentclientprotocol.com) (v2 or v1), in the
profiles of the agentpool-rs app.

| Tool | |
|---|---|
| `agent_info` | the agents, with their models, modes and other session options, the kinds of content they take, and the remaining quota where an agent tells it |
| `ask_agent` | gives an agent a prompt in a folder, returns its answer and session ID |

There are no roles and no built-in prompts: the caller writes the prompt.

- **In the background.** For clients with MCP tasks (Claude Code 2.1.304 or later) `ask_agent`
  returns at once, and the client gets the answer when it is there. Other clients wait for it.
- **Files.** `files` attaches images, audio and short texts as the agent accepts them (up to 10 MB,
  20 MB and 256 KB), and everything else as a link, which a remote agent can't open.
- **Follow-ups.** Pass the `session` of an answer back to go on in the same context, also after a
  restart if the agent stores its sessions.
- **Permissions and questions** of the agent go to the client's user as elicitations, one per
  request. A client that can't ask anyone refuses them. In Claude Code, an `Elicitation` hook can
  answer instead of the user.
- **Everything about one agent.** `agent_info` with an `agent` adds that agent's whole answer to
  ACP's `initialize`: version, logins, capabilities and `_meta`. An ACP v1 agent's is shown in the
  form of v2.
- **Models.** With an `agent` or a `search`, each model has the content it accepts, its context, API
  prices, knowledge cutoff and release date, its benchmark scores and how fast it is. Up to 10
  models of an agent are shown with all their scores, more only with the main ones. `search` also finds the
  content: "gemini video".
- **Long lists** come in pages of 50 values (`page`), and `search` finds values by words of their
  ID, name or description, in one agent or in all: opencode alone has more than a thousand models.
- **Options** (`{"model": "...", "mode": "..."}`) are set before the prompt. If one can't be set,
  the prompt isn't sent.

## Install

Take `agentpool-mcp` for your system from the
[latest release](https://github.com/phil65/agentpool-rs/releases/latest) and put it on your `PATH`, or
build it:

```bash
cargo install --git https://github.com/phil65/agentpool-rs agentpool-mcp
```

Then tell your client, here Claude Code:

```bash
claude mcp add --scope user agentpool -- agentpool-mcp
```

Or as a Claude Code plugin, which only registers the server (the binary has to be on `PATH`):

```bash
claude plugin marketplace add phil65/agentpool-rs
claude plugin install agentpool-mcp@agentpool-rs
```

## Agents

They come from the app's `agents.json` (on Linux `~/.config/agentpool-rs/agents.json`), or from the
file given with `--agents`:

```json
{
  "agents": [
    {"id": "codex", "name": "Codex", "source": {"type": "registry", "registry_id": "codex-acp"}},
    {"id": "claude", "name": "Claude", "source": {"type": "custom", "command": "claude-agent-acp"}},
    {"id": "gemini", "name": "Gemini", "source": {"type": "custom", "command": "agy", "args": ["acp"]}}
  ]
}
```

An agent starts when it is first needed and runs until the client ends the server. A turn that is
still running then ends too.

## Limits

- ACP v1 lists models and modes only for a session, so `agent_info` opens one in an agent that
  speaks v1 and closes and deletes it again. If the agent can't delete, it may stay in its list.
- On MCP 2026-07-28, only clients with tasks can be asked. Without them the agent's permission
  requests are refused.
- An agent's `accepts` is what it says of itself. A model's is what the model can do: the agent may
  still not pass it on, and ACP has no content type for video. A video is
  attached as a link to the file.
- Agents say little about their models. The rest comes from [models.dev](https://models.dev), asked
  for at most once a day (without a network it is missing), and is not known for every model. Its
  prices are those of the API, not of a subscription.
- Scores and speed come from [OpenRouter](https://openrouter.ai)'s list, asked for at most once a day
  too, and most models lack some or all of them:
  - `scores` are the indexes of [Artificial Analysis](https://artificialanalysis.ai), the best a model
    reached with any reasoning effort. Small differences mean little.
  - `design_arena_elo` is from [Design Arena](https://www.designarena.ai), where people choose the
    better of two results. It is only comparable within a category.
  - `faster_than_percent` compares the tokens per second of the models on OpenRouter. In your
    subscription a model can be faster or slower.
- `claude -p` cancels a background task that asks something.
- `claude-agent-acp` uses `ANTHROPIC_API_KEY` if it is set. To use the subscription, give the
  profile's `source` an `"env": {"ANTHROPIC_API_KEY": ""}`.
- An agent that needs a login can't be logged in from here: use its own command or the app.
- Remote agents don't get the app's local tools; they work on their own machine.
