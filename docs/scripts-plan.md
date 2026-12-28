# Idea: scripts in `agentpool-mcp`

Status: to be built after `past_sessions` (owner, 2026-12-28): step 1 together with the server's own events. MCP events follow later.

An agent writes a small program that runs on the server: it prompts agents, waits, decides, and goes on, without
a model that spends tokens on waiting. A [hook](hooks-plan.md) is "when this happens, run that"; a script is "do
this, wait for that, decide, go on".

```js
const answers = await Promise.all(["codex", "claude"].map(agent => ask({ agent, prompt, schema })))
if (answers.every(it => it.approved)) return "ok"
return await ask({ agent: "codex", prompt: `Settle this: ${JSON.stringify(answers)}`, worktree: true })
```

With events:

```js
const built = await event("turn_ended", it => it.agent === "codex")
const review = await ask({ agent: "claude", prompt: `Review this: ${built.text}`, schema })
if (!review.value.approved) await ask({ agent: "codex", session: built.session, prompt: review.text })
```

## Why

- The plan is written once. Loops, branches and waiting cost nothing then, and intermediate results don't go
  through the context of the agent that asked.
- With the shared server (`agentpool-mcp serve`) it goes on when the client that started it is gone.
- Any vendor's agent can use it.

## Why maybe not

- An agent can already write a shell or Python script, or call `ask_agent` several times. The script has to be
  clearly better than both: that is what the first version has to show.
- Some clients have something like it built in, such as the workflows of Claude Code.
- With tools of other MCP servers in it, this becomes a framework, with their logins, errors and versions.

## Next to MCP

Looked at on 2026-12-28. This needs no [extension](https://modelcontextprotocol.io/extensions/overview) of MCP: an extension is
for what both sides have to understand, and `run_script` is a tool like any other. It uses two that exist: Tasks (beta, to
become part of the core) and Events (beta).

- MCP sees programs that call tools ("code mode") as the
  [client's work](https://modelcontextprotocol.io/docs/2026-07-28/develop/clients/client-best-practices#programmatic-tool-calling-/-code-mode):
  it has the tools of all servers, the logins and the user's permission. Nothing found about scripts on the server. A
  proposal for chains of tool calls ([SEP-1610](https://github.com/modelcontextprotocol/modelcontextprotocol/issues/1610)) was closed
  as dormant.
- So what a client with code mode can do itself (ask several, compare, ask again) is no strong reason for us. What it can't:
  go on for hours without the client, and wait for events. That makes the events the interesting part.
- What helps those clients at once: tools with an `outputSchema`, as their programs get types from it.

## Engine: psychoscript

[psychoscript](https://github.com/anomalyco/psychoscript) is JavaScript (and TypeScript), native in Rust and on crates.io.
We use its JavaScript version in formhouse and formmotion.

- A program can only do what it gets as functions: no files, network, processes or timers of its own.
- A run that waits can be saved to bytes and resumed later. **Only by the same build**: an update of
  `agentpool-mcp` makes saved runs worthless. So either the server waits for them, or they start again.
- Not looked at: size and build time it adds, how a run is cancelled from Rust.

Others: Monty (Python, in agentpool) and bashkit (shell, in agentpool, more for files).

## Step 1 in detail

### The tool

`run_script`: `code`, `args` (any JSON, in the program as `args`), `cwd`. A background task like `ask_agent`. The result is what
the program returns, with its log; an error has the line. The description has all functions in short, so that an
agent writes it right without other docs.

A second tool lists the scripts (ID, who started it, since when, what it waits for, its prompts; the finished ones with their
results for a day) and cancels one. So a client that was gone finds its result. If it reads better as part of
`running_prompts` and `cancel_prompt`, then there.

### What a program can use

| | |
|---|---|
| `ask({…})` | the parameters of `ask_agent`, also `pick`, `schema`, `worktree`. Returns the answer as an object: text, the value after the schema, agent, session, worktree. Throws if it fails |
| `agents({…})`, `sessions({…})` | `agent_info` and `past_sessions`, as objects |
| `event(name, filter, {timeout})` | waits for the next event that fits. `name` can be several; `filter` is a function. After the timeout: `null` |
| `emit(name, data)` | sends an event to all scripts |
| `sleep(ms)`, `console.log` | |

Several at once with `Promise.all`, as usual.

### Events

| Name | Data, next to agent, session, folder |
|---|---|
| `turn_ended` | why, the whole answer |
| `question` | what the agent asks: a permission, a form |
| `tool_call_ended` | the whole call |
| `agent_started`, `agent_ended` | why it ended |
| own names | what the script gave, and which script |

- Chunks of text are not events: the hooks are for that.
- A script gets the events from its start on, in order, also those that came while it did something else. Without that,
  `event` after an `ask` would miss what the `ask` has caused. The queue has a limit; what falls out is said in the log.
- An event says which script caused it, so that a script can leave out its own.
- They come from the agents that `agentpool-mcp` runs, not from those of the app.

### Who answers an agent's questions

In this order: the program, if `ask` has a function `onQuestion` and it gives an answer; a connected client, as with `ask_agent`; else the
question stays open until a client comes back. The server neither allows nor refuses anything by itself.

### What has to change

Looked at in the code (2026-12-28):

- **Fits**: `Agents` is shared by all clients and knows nothing of MCP; its `ask` takes anything that is a `User` (who answers
  questions), so a script can be one; `Prompts` lists and cancels running prompts, the pattern for scripts; all that an agent reports goes
  through `State::apply`, the place to take the events from.
- **Tasks belong to the client**: `Server::leave` ends them all, which is right for prompts. Scripts belong to `Agents` instead; the
  task of the client only waits for them. Cancelling the task cancels the script, a client that is just gone does not.
- **Without the shared server** (`agentpool-mcp serve`) the process ends with its client, and so do its scripts. The description says so.
- **Events**: a small distributor in `Agents`, one queue for each script.
- **Results as objects**: the answers are made into text for MCP in `server.rs`; scripts need what comes before that.
- Give the tools an `outputSchema` in the same go: clients with code mode get types from it.

### Order of work

1. `run_script` with `ask`, `agents`, `sessions`, cancelling, scripts that outlive their client, the list.
2. Events, `onQuestion`.
3. Docs page with tested examples; the comparison below.

### Is it worth it

Three real tasks, each once with a script and once without: several models and a vote; build, review, fix until the review is
clean; wait for something that takes long, then act. Compared: tokens, time, and whether agents write it right at the
first try. A client with code mode of its own can do the first two itself, so the third counts most.

## Later

- **MCP events**, when they are in the MCP libraries: waiting for those of other servers, and the own ones sent out unchanged. If each of
  them should go out is open: `turn_ended` and what scripts emit surely, `tool_call_ended` may be too much. An event that a client
  does not understand wakes nobody, so the result of the task stays the way back.
- A script as what a hook starts. Scripts that are saved while they wait and go on after a restart.
- **Tools of other MCP servers** as functions. This is where it becomes a framework; only with a real need.

## Open

- Size and build time that psychoscript adds; how a run is cancelled from Rust.
- Saved scripts with a name that agents can call again, next to `hooks.json`.
- If the tools of other servers come, the script host could be a crate of its own.
- What a script may do without a question: it can start many prompts. As with `ask_agent`, nothing is limited unless
  the user wants it.
