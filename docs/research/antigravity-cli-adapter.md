# Antigravity CLI adapter

The external agent id is `antigravity`; the executable is Google's official `agy`.
This integration does not use the similarly named third-party IDE bridge.

## Protocol and lifecycle

- Launch with `--input-format stream-json --output-format stream-json`.
- Read `init.conversation_id` before registering a live session. Persist the actual
  native id and resume only with `--conversation <id>`. Reject a mismatched id.
- Send each prompt as a `user` event. One `result` finishes a turn, not the process.
- Changes to model, effort, permissions, attached directories or managed environment
  variables restart the process while retaining the native conversation binding.
- Cancel terminates the process tree. The next turn resumes the persisted id.
- A failed in-flight turn is not automatically replayed: agy has no request-id based
  acknowledgement/deduplication to prevent repeating tool side effects.
- Native session loss is surfaced as an error rather than silently starting over.

## Observations from agy 1.1.26 on Windows

- `init` arrives before any prompt is sent.
- Response chunks use `text_delta`; the final response repeats the text.
- Tool transitions include `ACTIVE`, `DONE` and `ERROR`. Tool errors must close cards.
- A denied tool can end in `SUCCESS` with an empty response and `denied_actions`.
  The adapter surfaces this as an actionable permission error.
- Per-step usage is local to that step; `result.usage` is cumulative across the
  conversation. Use per-step totals for the first resumed turn as well.
- Observed usage: input 5969, output 554, cache read 8132, native total 6523.
  Cache is separate from input, and thinking is already included in output.
  Kivio's context total therefore includes cache without adding thinking twice.
- `agy models` returns tab-separated model ids and labels.

## Supported boundary

Includes native installation/update discovery, model and effort selection,
permission modes, streaming text, tool cards, usage, multi-turn sessions and resume.
Permissions inherit the CLI configuration unless the user explicitly selects another
mode. Sign-in happens through an interactive `agy` terminal session.

The input stream supports text only; image attachments use the existing file-path
fallback. Runtime steering, native follow-up injection, approval RPCs
and native-history import are not advertised by this adapter.

## Slash commands

The composer merges Kivio's local reports and terminal actions with the slash commands and skills
advertised by `agy acp`. Before the first turn it queries the workspace catalog with a bounded
`initialize` and `session/new` probe. Concurrent requests share the probe. A live session's
`available_commands_update` replaces its own native list, including when the agent sends an empty
list. Opening the picker reads that session's snapshot first. The help report uses the same catalog.
If discovery fails the reports and terminal actions remain available.

Native commands such as `/swarm <task>`, `/teamwork`, `/plan`, and `/compact` go to the chat's
ACP session. The context panel uses the same native compaction command. Read-only queries such as
`/usage`, `/config`, and `/agents` remain standalone reports. `/plugin` and `/plugins list`
query installed plugins. The agents report links to the current conversation's subagents in the
Tasks panel. Interactive operations such as `/swarm board`, `/codesearch`, and plugin installation
show the launch command and original input separately, with a link to the project terminal.
A bound conversation includes its native UUID in the launch command. Native task prompts
accept the same images and file references as ordinary Antigravity turns.

T3 Code consumes command updates by working directory and checks whether the runtime
advertises compaction. [Antigravity driver](https://github.com/pingdotgg/t3code/blob/dfba2c3b056816d0817fc9bfa2203689fa6b4469/apps/server/src/provider/Drivers/AntigravityDriver.ts#L843)
and [ACP compaction check](https://github.com/pingdotgg/t3code/blob/dfba2c3b056816d0817fc9bfa2203689fa6b4469/packages/provider-acp/src/server/adapter.ts#L11114).

Kivio applies the same scope distinction to every registered external CLI. The picker resolves the selected thread or draft project's working directory. Fresh probes are shared only by CLI ID, launch configuration revision, and directory; live reports are authoritative only for the currently registered actor. In external CLI conversations, `/kivio:reload` reloads Kivio skills while unqualified `/reload` is left to the selected CLI. See T3 Code's [workspace command projection](https://github.com/pingdotgg/t3code/blob/3b08d975ab58ed19ff7c61b077f69c4bd818989f/packages/client-runtime/src/providerSkills.ts#L129) and [ACP session command tracking](https://github.com/pingdotgg/t3code/blob/3b08d975ab58ed19ff7c61b077f69c4bd818989f/packages/provider-acp/src/server/adapter.ts#L7153).

Orca applies a command update to the matching native session. Its picker can mark
interactive commands for terminal use. [Session event routing](https://github.com/stablyai/orca/blob/dceb60f51d2f798555bb7889ce85a1d962607d87/src/main/acp/timeline/acp-session-event-routing.ts#L27)
and [native command suggestions](https://github.com/stablyai/orca/blob/dceb60f51d2f798555bb7889ce85a1d962607d87/src/shared/native-chat/input/commands/native-chat-slash-commands.ts#L25).

Reports persist as versioned `kivio-cli-report` JSON fences, rendered by the shared
Markdown pipeline as command panels. Quota reports show remaining bars and local
reset times; help/skills/agents have search and copy controls. Configuration reports
use key/value rows. Raw output remains available in a collapsed disclosure. Exact
legacy quota reports are also rendered as panels without rewriting stored history.
Unknown quota formats fall back to preserved text instead of guessed percentages.

## Verification

Verified on Windows with agy 1.1.26: 697 external-agent unit/regression tests,
56 relevant frontend tests, TypeScript checking, and the live multi-turn/tool/cancel/
resume test all passed. Rust and final frontend checks ran in an isolated worktree
containing this adapter only, because unrelated plugin changes were being edited
concurrently in the original working directory.

Unit tests cover stream parsing, tool errors, soft denials, usage accounting, model
catalog parsing, launch flags, installer routing and reconnect/retry policy.

Desktop follow-up: the first in-app `agy models` probe hit its 30-second timeout;
a forced retry through the same Tauri command returned all 14 models. The probe now
allows 60 seconds and drops/kills its child on timeout. The picker displays the
backend error instead of only a generic fallback notice. This mitigates slow probes;
the CLI's intermittent delay has not been traced to an internal cause.

For debug builds, write a request with `prompt: ""`, `probeModels: true`,
`externalAgentId: "antigravity"`, and an optional `conversationId` to
`<app_data>/chat_probe/request.json`. The watcher runs the exact model-picker command
with cache bypass and writes `models-result.json`, without creating a chat turn.

The opt-in `live_antigravity_multiturn_tools_cancel_and_resume` Rust test uses an
isolated temporary workspace and a signed-in `agy`. It checks multi-turn recall,
file-tool events, cancellation, process replacement and native conversation recovery:

```powershell
cargo test --manifest-path src-tauri/Cargo.toml --lib antigravity
cargo test --manifest-path src-tauri/Cargo.toml --lib live_antigravity_multiturn_tools_cancel_and_resume -- --ignored --nocapture
```

References: [official headless protocol](https://antigravity.google/docs/cli/headless/),
[installation](https://antigravity.google/docs/cli/install/),
[official releases](https://github.com/google-antigravity/antigravity-cli/releases).
