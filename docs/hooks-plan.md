# Plan: hooks on ACP messages

Status: planned (2026-12-28), nothing built yet. Follows the shared `agentpool-mcp` server and
1. to 3. of the [delegation plan](delegation-plan.md).

A hook has one trigger: a jq filter that sees every ACP message, in both directions. No list of event
names, no condition classes. The people who write hooks here are mostly agents, so the filters may be
powerful and ACP itself is the vocabulary: a new kind of message works without new code.

agentpool (Python) has four events (`pre_run`, `post_run`, `pre_tool_use`, `post_tool_use`) and a class
per kind of condition. There, the hooks do not see the own tools of ACP agents.

## Where

A transport wrapper in agentpool-core like `V1Compat`, around it on the client's side. So the hooks see
raw JSON-RPC messages, always in the form of ACP v2, also of v1 agents, and work the same in the app, in
`agentpool-mcp` and in its shared server. An agent process has one connection, so a hook runs once.

## A hook

`hooks.json` next to `agents.json`:

```json
[
  {
    "id": "no-rm",
    "when": ".message.method == \"session/request_permission\" and (.tool.rawInput.command | tostring | test(\"rm -rf\"))",
    "run": "check.sh",
    "wait": true
  },
  {
    "id": "done",
    "when": ".agent.id == \"codex\" and (.message.params.update | .sessionUpdate == \"state_update\" and .state == \"idle\")",
    "run": "notify-send done"
  }
]
```

| Field | |
|---|---|
| `id` | name in logs and tools |
| `when` | jq filter. The hook fires if its first output is neither `false` nor `null`; that output is passed on as `match` |
| `run` | command, gets the input below on stdin |
| `wait` | hold the message until the command is done. Without: it runs beside |
| `set` | step 2: a jq filter whose output replaces the message, without a command |
| `timeout` | seconds, 60 without |
| `disabled` | off, but kept |

A filter that does not compile is reported and left out; the others work.

## What the filter sees

One message is often not enough: an update of a tool call can have only its ID and status, text comes in
chunks, a response does not name its method. So the input is the message and what is known around it:

```json
{
  "from": "agent",
  "agent": { "id": "codex", "name": "Codex" },
  "session": { "id": "…", "cwd": "/home/me/project" },
  "message": { "jsonrpc": "2.0", "method": "session/update", "params": {} },
  "request": null,
  "tool": null,
  "text": null
}
```

- `request`: with a response, the request it answers.
- `tool`: with anything about a tool call, the whole call as known so far, all updates merged.
- `text`: at the end of a turn, the whole answer.

The past that an agent repeats when a session is opened again fires nothing.

## What a hook can do

| Message | hold, change, answer |
|---|---|
| requests to the agent (`session/prompt`, `session/new`, …) | yes |
| requests of the agent (`session/request_permission`, `elicitation/create`, MCP over ACP) | yes |
| notifications (tool calls, text, state) | no, only react or cancel the turn |

**Limit:** the own tools of an agent can only be stopped if the agent asks for permission first. With
auto-approve they show up when they already run. The agent's own hooks are the place for that.

The command says what it wants with its exit code or with JSON on stdout:

- Exit code 0 without output: go on. Exit code 2: deny, stderr is the reason. Others: logged, go on.
- `{"decision": "allow" | "deny", "reason": "…"}`: for a permission, the matching option is chosen (once,
  not always). For other requests, `deny` answers with an error that has the reason.
- `{"message": {…}}`: the message to pass on in place of the old one.
- `{"result": {…}}`: the answer to the request, which is not passed on.
- `{"cancel": true}`: cancel the turn. Also for notifications.

## Rules

- Holding a message holds only its session, in order. `session/cancel` always passes, and ends the hooks
  that hold that session.
- A hook that fails or takes too long does not stop anything: it is logged and the message goes on.
- Several hooks for one message run in the order of the file; the first that denies or answers ends it.
- What runs ends with the connection.
- Changes of the file count from the next message on.
- Messages can have secrets (headers, environment). Hooks get them, logs don't.

## Steps

1. The wrapper with `when`, `run`, `wait` and the state behind `request`, `tool`, `text`, the answers above.
2. `set`, and trying a filter: against a message given with it, and against the last messages of a session.
3. Tools in `agentpool-mcp` with which an agent lists, sets, removes and tries hooks. A list of examples in
   the docs, which are the reference an agent reads.

## Open

- MCP events are to be a second source later: the engine (filter, command, answer) stays apart from the ACP
  wrapper that feeds it.
- `jaq` can be stopped, tracestore 0.4.0 does it (`crates/tracestore/src/jq/`): its data type checks a deadline,
  a cancel flag and the depth of the stack at every step and leaves by unwinding, so the program can't have
  `panic = "abort"`; jaq's own `range` had to be replaced. Not stoppable, and the end of the process: one step
  that needs huge memory (`"x" * 1e13`) and values nested a million levels deep. Fine for the user's own
  filters. Compile a filter once, share it between threads, give it a deadline. To decide: use tracestore's
  `Jq` or a small copy.
- Not measured yet: the filters on every chunk of text. The state is only worth keeping while there are hooks.
- Filters can be tried on real history: tracestore turns past sessions into ACP v2 messages (`acp::replay`).
  Permission questions are not in it.
- Whether a hook can also prompt an agent directly instead of a command. A command can do it already.
