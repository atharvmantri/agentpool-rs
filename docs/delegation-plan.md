# Plan: more for `ask_agent`, and past sessions

Status (2026-12-28): all four and the [hooks](hooks-plan.md) are done. The users are agents: one general mechanism with a powerful query
is better than many options.

## 1. A worktree per prompt

Done: `worktree` in `ask_agent`, see [its README](../crates/agentpool-mcp/README.md#worktrees).

## 2. Answers after a schema

Done: `schema` in `ask_agent`, see [its README](../crates/agentpool-mcp/README.md#answers-after-a-schema).

## 3. One prompt for several

Done: `count` in the `pick`, see [its README](../crates/agentpool-mcp/README.md#several-at-once).

## 4. Past sessions, with jq

Done: `past_sessions`, see [its README](../crates/agentpool-mcp/README.md#past-sessions).

- One tool for the list, the jq filter and the token usage. All reading is
  [tracestore](https://github.com/phil65/tracestore)'s, only in `agentpool-mcp`.
- Each call is a process of its own (`agentpool-mcp past`): cancelling ends it at once, the memory (up to 1 GB
  for all sessions) is given back, and a filter that wants more than there is ends only that.
- Tried live with `ask_agent`: sessions of Claude Code and Codex. By their docs and source only: Antigravity
  and OpenCode.

## Left out for now

- `pick` from own experience (which model did well here): needs use first.
- MCP events as a second source for hooks: comes when they are merged. The hooks' trigger should not assume
  that a message is from ACP.
