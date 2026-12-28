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

With MCP events (step 2):

```js
const failed = await event("github", it => it.type === "ci_failed")
const fix = await ask({ agent: "codex", prompt: `Fix this: ${failed.log}`, worktree: true })
emit("fix_ready", { fix })
```

## Why

- The plan is written once. Loops, branches and waiting cost nothing then, and intermediate results don't go
  through the context of the agent that asked.
- With the shared server (`agentpool-mcp serve`) it goes on when the client that started it is gone.
- Any vendor's agent can use it.

## Why maybe not

- An agent can already write a shell or Python script, or call `ask_agent` several times. The script has to be
  clearly better than both: that is what step 1 has to show.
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
  go on for hours without the client, and wait for events. That makes step 2 the interesting one.
- What helps those clients at once: tools with an `outputSchema`, as their programs get types from it.

## Engine: psychoscript

[psychoscript](https://github.com/anomalyco/psychoscript) is JavaScript (and TypeScript), native in Rust and on crates.io.
We use its JavaScript version in formhouse and formmotion.

- A program can only do what it gets as functions: no files, network, processes or timers of its own.
- A run that waits can be saved to bytes and resumed later. **Only by the same build**: an update of
  `agentpool-mcp` makes saved runs worthless. So either the server waits for them, or they start again.
- Not looked at: size and build time it adds, how a run is cancelled from Rust.

Others: Monty (Python, in agentpool) and bashkit (shell, in agentpool, more for files).

## Steps

Each one only if the one before has proved useful.

1. **One tool `run_script`**, a background task like `ask_agent`: it runs a program whose functions are the tools
   of `agentpool-mcp`, with the same parameters (`ask`, `agents`, `sessions`), and returns its value and its log.
   Cancelling the task cancels what the script has started. Nothing is saved. To find out if it is worth it: three real tasks
   (several models and a vote; build, review, fix until the review is clean; the same prompt over many folders),
   each once with a script and once without: tokens, time, and whether agents write it right at the first try.
   With it come the **server's own events**: `event(name, filter)` waits for one, `emit(name, data)` sends one to other
   scripts. A short list of names for what somebody would wait for: a turn has ended, an agent asks something, a tool
   call is over, an agent has started or ended, and what scripts emit. No chunks of streamed text: whoever wants every message has
   the hooks. The names and data are made so that they can go out as MCP events unchanged; if each of them should, is open.
2. **MCP events**, when they are in the MCP libraries: `event(source, filter)` waits for one, `emit(name, data)` sends one. An
   event that a client does not understand wakes nobody, so the result of the task stays the way back. A script can
   then also be what a hook starts, and be saved while it waits.
3. **Tools of other MCP servers** as functions. This is where it becomes a framework; only with a real need.

## Open

- Where it belongs: here at first, as `ask` is what makes it interesting. If step 3 comes, the script host could be a crate of
  its own.
- What a script may do without a question: it can start many prompts. As with `ask_agent`, nothing is limited unless
  the user wants it.
- Saved scripts with a name that agents can call again, next to `hooks.json`.
