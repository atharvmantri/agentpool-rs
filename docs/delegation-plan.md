# Plan: more for `ask_agent`, and past sessions

Status: planned (2026-12-28), nothing built yet. One after the other, each on its own: first the shared
server, then 1. to 3., then the [hooks](hooks-plan.md), then 4., which uses their jq. The users are agents: one general mechanism with a powerful query
is better than many options.

## 1. A worktree per prompt

`ask_agent` gets a switch to work in a new git worktree of the repository of `cwd`, so that several agents
can change the same repository at once.

- It starts at the caller's `HEAD`; uncommitted changes are not in it, and the answer says so if there are any.
- The answer has, besides the text, the folder, the commits and the diff (a long one as its statistics only).
- A follow-up in the same `session` goes on in the same worktree.
- Without changes it is removed at the end, otherwise it stays: merging or removing it is the caller's.
- The caller's stashes and branches are never touched.

## 2. Answers after a schema

`ask_agent` takes a JSON Schema and returns data that was checked against it, as `structuredContent`.

- The agent gets a small MCP tool to hand in its answer; its input schema is the wanted one. An answer that
  does not match goes back to the agent as the tool's error.
- To find out first: which agents take MCP servers over ACP, and which need a process for it (then
  `agentpool-mcp` itself, with a subcommand).
- If the turn ends without a valid answer, that is an error with the text in it.

## 3. One prompt for several

`pick` in `ask_agent` gets a `count`: the prompt goes to the best models at the same time, and all answers
come back in one result, each with its agent, model and session. One that fails does not hide the others.
By default one model per vendor, since more of the same adds little. With 1., each has its own worktree.

## 4. Past sessions, with jq

A tool to query the conversations the agents keep on disk, with the jq of the hooks.

- Reading: [tracestore](https://github.com/phil65/tracestore) (Rust, ours) has it all: Claude Code, Codex,
  Antigravity, OpenCode and Zed in one model (`Session`, `Message`, parts), filters by text, role and time,
  token usage by hour and model. It keeps no index and only reads.
- Two steps, because there can be gigabytes: first tracestore's own filters narrow the sessions down (agent,
  folder, time, text), then the jq filter runs on each that is left. Without a time, only the latest.
- Without a filter: a list (agent, title, folder, time, messages, tokens). Results have a limit and pages.
- A found session can be continued with `ask_agent`, if its key is what the agent takes as `session`: to check
  per agent.
- Also a fast answer to "what did it cost": the token usage by agent, model and time.
- Needed in tracestore: its types as JSON (`Serialize`), in the same shape as in Python. To check: its bundled
  SQLite next to what the app links.

## Left out for now

- `pick` from own experience (which model did well here): needs use first.
- MCP events as a second source for hooks: comes when they are merged. The hooks' trigger should not assume
  that a message is from ACP.
