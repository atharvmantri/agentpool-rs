# The server's sessions in the app

`agentpool-mcp serve` has agents work for Claude Code, Codex and scripts. The app shows these sessions, live, and
its user can take part: answer, prompt, steer, cancel. The rules are those of agentpool's `MULTI_CLIENT.md`
(equal clients, first answer wins, failing to answer is no answer); this page has what is different here, and why.

```
Claude Code ── MCP ──► server ── ACP ──► Codex, Gemini …
                         ▲
app ─────── ACP ─────────┘
```

## The hub

`Hub` (`agentpool-core`, `services/agent/client/hub`) is one more layer around the transport, outside of the hooks
and the v1 translation, so both are applied once: `Hub(Hooked(V1Compat(transport)))`. On one side is the agent, on
the other the server's own `HeadlessConnection`, the **host**, whose messages pass unchanged. **Viewers** join
beside it over any `Channel`. The server gives each agent a hub that outlives its processes.

- **One connection for each agent**, not one for the server: capabilities and session IDs are the agent's, and to
  the app such a connection is an agent like any other. The greeting of the shared server says what a client wants
  (`Wants`): MCP, the list of sessions, or an agent by its ID. Nothing new listens.
- **The list** is a connection of its own (`Lobby`), a small ACP agent that only knows `initialize` and
  `session/list`. Whenever a session begins, runs, waits, ends or gets a title, it sends a `session_info_update`, and
  the app asks for the list again. What ACP has no field for (agent, who has asked, state) is in `_meta.agentpool`.
  Sessions without a prompt, such as those opened to learn the quota, are not in it.
- **A replay** is what the hub has kept of the updates: chunks joined to their message, updates merged into their
  tool call, at most 8 MB for a session and 64 MB or 100 sessions for an agent. The oldest go first, and are in the
  list again with their next prompt. Everything is done under one lock and only queued, so a viewer gets each update once:
  in the replay or live. When the server opens a session again in a new process, the agent repeats its past only to the
  host; what follows is for all.
- **A viewer is told only what it can do**: prompt, steer, cancel, options, close. New sessions, forks, deleting,
  logins and quota are refused; the app has its own connection to the agent for those.

## Choices

- **A viewer's prompt, option or cancel goes to the server, not to the agent** (`Demand`). The server knows whether
  the process has ended, which worktree and options the session has and who waits for it. So the prompt is one like
  that of `ask_agent`: it is in `running_prompts`, and scripts get its events.
- **A prompt during a turn** steers it if the agent can be steered then, and waits for its end otherwise. The caller of
  `ask_agent` gets what the agent has said in its turn, and is told what the user has added (`user_added`). After the turn it
  is one of its own, and the caller has its answer already. The app itself queues what is written during a turn, as with
  its own agents, and sends it at the end or on *Steer*.
- **Cancel** ends the prompt of the caller with an error that says that the user did it, so that no other agent is asked instead. It
  also takes back what the same client has waiting for the session, and so does closing it. What others have waiting stays, and
  after a lost connection everything does.
- **A prompt sent again** with the same `idempotencyKey`, as after a lost connection, is answered here. The agent would only repeat its
  answer, and the server wait for a turn that never begins.
- **Questions** go to the host and all viewers of the session. If the MCP client can't ask its user, the host answers with an error, and
  the question stays open as long as somebody could answer: a viewer of the session, or an app that has the list, as
  its user sees there that the session waits. With nobody, it is refused at once, as before. There is no time limit: whoever
  has asked can cancel. An elicitation that belongs to a request of the host gets the session's ID for viewers, who don't know the request.
- **What the user has allowed** with `"permissions": "allow"` is answered below the hub, after the hooks: neither the host nor a viewer
  sees a question, only the tool call. What is asked is what is left. Such a connection of the app has no setting of its own, or
  it would answer what a prompt with `permissions: "ask"` has left to the user.
- **An agent's idle time** counts as before: viewers hold the hub, not the process. What was shown stays, and the next
  prompt or option starts the agent and opens the session again.
- **MCP servers** are the host's: `mcp/message` goes only there, and those a viewer offers are ignored. So a session with a
  `schema` works, and permission to use the answer tool is given by the host as before.
- **Subagents** belong to their session: their updates and questions go where it goes.
- **A viewer that takes nothing for 60 seconds**, or for which more than 64 MB wait, is disconnected. Until then its messages
  wait in a queue of its own.

## In the app

The list is in the sidebar under *Shared server*. A click opens a connection to that agent on the server, if there is
none, and loads the session. The transcript, the questions and the composer are the usual ones. Such a connection does
not count as the user's own: it is not saved with the layout, and a new session is opened with the app's own agent. Closing the
tab or the app only leaves the session.

## The agents

Tried on 2026-12-30 with a server of its own: join in the middle of a turn, answer as the second client, cancel and
prompt during a turn, go on after the process has ended. All three pass, and early, late and later clients have the
same conversation. What differs:

| | Codex (`codex-acp` 2.18) | Claude Code (`claude-agent-acp` 0.120) | Antigravity (`agy` 1.6) |
|---|---|---|---|
| A prompt during a turn | steers | steers; answered only when the running command is over | waits, then has a turn of its own |
| So `ask_agent` returns | the answer to both | the answer to both | the answer to the first; the second is only in the session |
| Asks for permission | to leave the sandbox | by its mode and the user's rules | in its default mode for every command tried, even `sleep` |
| Output of commands | as a terminal | as a terminal | as text of the tool call, at the end |
| The user's message | in chunks | whole | whole |

## Left out

- The app's own agents through the server (step 3). It would need `session/new` and `session/list` of the agent for viewers, the
  logins, the client's MCP servers, and hooks and local tools that are the app's.
- Saying who has answered or prompted; ACP has no field for it.
- A mark where a long replay was cut.
