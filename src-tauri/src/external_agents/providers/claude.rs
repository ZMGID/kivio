use super::super::types::{AccountProbe, AccountProtocol, CapabilitySupport, RewindStrategy};
use super::super::types::{
    ModelProbeStrategy, PromptInputFormat, RuntimeAgentDef, RuntimeBuildOptions, RuntimeContext,
    StreamFormat,
};

/// First entry is the default chat tier. Auto is added by the catalog adapter.
pub(crate) const CLAUDE_BUILTIN_TIERS: &[(&str, &str)] = &[
    ("claude-opus-5-5", "Opus 5.5"),
    ("claude-sonnet-5-5", "Sonnet 5.5"),
    ("claude-fable-5-2", "Fable 5.2"),
    ("claude-haiku-5-5", "Haiku 5.5"),
];

/// Claude Code 的思考档位。大部分走 `--effort <level>`，两个例外见 `claude_thinking_args`。
///
/// 取值在 claude 2.1.220 核实，并在 2.1.276 重新做过启动参数探针：
/// - `--effort` 公开选项是 `low|medium|high|xhigh|max|ultracode`；
/// - `off` 走 `--thinking disabled`（**隐藏 flag**，官方文档表已不列，见
///   `claude_thinking_args`）；
/// - `ultracode` 是 `--effort` 的取值，不是独立 flag。
const REASONING: &[(&str, &str)] = &[
    ("default", "Default"),
    ("off", "Off (no thinking)"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "Extra high"),
    ("max", "Max"),
    ("ultracode", "Ultracode"),
];

/// 一个思考档位对应的启动参数。纯函数，便于单测拼装结果。
///
/// 三条分支（spec 第 12 条：传 flag 前先核实）：
///
/// 1. **`default` / 空 ⇒ 不传任何东西**，让 CLI 用它自己的默认档（每个模型的
///    `default_effort` 不同，我们不该替它决定）。
///
/// 2. **`off` ⇒ `--thinking disabled`**。`--thinking <mode>` 是**隐藏 flag**：
///    `--help` 和官方 CLI 文档表（至少到 2.1.276）都不列它，靠 commander
///    `.hideHelp()`。零副作用探针：不给值报 `error: option '--thinking <mode>'
///    argument missing`，胡编 flag 报 `error: unknown option '…'`。
///    二进制定义是
///    `new id("--thinking <mode>", "Thinking mode: enabled (equivalent to adaptive), disabled")
///     .choices(["enabled","adaptive","disabled"]).hideHelp()`，
///    官方 Agent SDK 也是 `{type:"disabled"}` → `--thinking disabled`。
///    真机验收（2.1.220，同一 prompt、同一模型）：`--thinking enabled` 得到 2 个
///    thinking 块 / 3 条 thinking delta，`--thinking disabled` 得到 **0 / 0**。
///    **这一档不传 `--effort`**：语义是「不要思考」，再叠一个思考强度自相矛盾。
///
/// 3. **其余 ⇒ `--effort <值>`**，含 `ultracode`。
///    `ultracode` 不是独立 flag（`--ultracode` 实测不存在），而是 `--effort` 的一个取值：
///    二进制里 `cUc={ultracode:"xhigh"}` 把它映射成 xhigh 强度，同时
///    `ultracode:_Jn(cli.effort)` 用同一个字符串把会话的 ultracode 状态
///    （xhigh + 常驻 dynamic-workflow 编排）置位。
///    真机验收：`--effort totallybogus` 会在 stderr 打
///    `Warning: Unknown --effort value 'totallybogus' — ignoring it…`，
///    而 `--effort ultracode` / `xhigh` / `max` **一句警告都没有**。
///    **所以不需要 `--settings`**：官方文档式的做法是往 `--settings` 传 `{"ultracode":true}`，
///    但那要落一个临时配置文件、还要论证它不会盖掉用户 `~/.claude/settings.json`；
///    `--effort ultracode` 是 CLI 自己认的同义写法，零额外文件、零配置污染面。
pub fn claude_thinking_args(reasoning: &str) -> Vec<String> {
    let value = reasoning.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "default" => Vec::new(),
        "off" => vec!["--thinking".to_string(), "disabled".to_string()],
        _ => vec!["--effort".to_string(), value],
    }
}

/// 归一化 Claude 思考强度指纹：未显式指定（空 / `default`）时对齐 `claude_config_effort()`，
/// 避免首轮启动后模型目录把 `settings.json` 里的 `effortLevel` 回填进会话导致第 2 轮误判重启。
pub fn claude_effective_reasoning(reasoning: Option<&str>) -> String {
    match reasoning.map(str::trim).unwrap_or_default() {
        "" => {
            crate::external_agents::session::claude_init::claude_config_effort().unwrap_or_default()
        }
        value if value.eq_ignore_ascii_case("default") => {
            crate::external_agents::session::claude_init::claude_config_effort().unwrap_or_default()
        }
        value => value.to_ascii_lowercase(),
    }
}

/// 仅将进程级思考总开关（`--thinking disabled` 与 `--thinking-display summarized`）纳入启动指纹；
/// 非关闭态下的 `low`/`medium`/`high`/`xhigh`/`max`/`ultracode` 走常驻会话内 `apply_flag_settings`。
pub fn claude_launch_thinking_flag(reasoning: Option<&str>) -> &'static str {
    if reasoning.is_some_and(|r| r.trim().eq_ignore_ascii_case("off")) {
        "thinking:off"
    } else {
        ""
    }
}

pub fn claude_effort_from_args(args: &[String]) -> String {
    if args
        .windows(2)
        .any(|pair| pair == ["--thinking", "disabled"])
    {
        return "off".to_string();
    }
    args.windows(2)
        .find(|pair| pair[0] == "--effort")
        .map(|pair| pair[1].trim().to_ascii_lowercase())
        .filter(|effort| !effort.is_empty())
        .unwrap_or_else(|| claude_effective_reasoning(None))
}

pub fn normalize_claude_permission_mode(sandbox: Option<&str>) -> &str {
    sandbox
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PERMISSION_MODE)
}

/// 把探测用的启动参数改成「不落盘会话」：追加 `--no-session-persistence`。
///
/// **为什么必须有**：查模型列表 / 斜杠命令时我们会起一个一次性 claude 子进程，只为读它的
/// `system/init`。claude 会把这次启动当成一个真实会话记到
/// `~/.claude/projects/<cwd 编码>/<session-id>.jsonl` 里，于是用户自己的 claude 会话列表被
/// 一堆只含一条 `"."` 的空壳会话污染（kimi 侧实测某目录下 53 个会话有 52 个是这种残渣，
/// 见 spec 第 11b / 14f 条）。
///
/// **真机核实**（claude 2.1.220，探测 cwd = `chat-workspaces/__global__`，
/// 数 `~/.claude/projects/C--…-chat-workspaces---global--/` 下的文件数）：
/// 不带这个 flag、探测存活到 init 之后 5s 再收尾 ⇒ 目录里**多出一个**以我们的 session id
/// 命名的 `.jsonl`；带上它 ⇒ **一个都不多**，而 `system/init` 照样按时到达（两次都是 ~3.3s）
/// 且 `slash_commands` 字段完整（斜杠命令探测不受影响）。
/// （`--help` 标注「only works with --print」，我们的探测本来就带 `-p`。）
///
/// **绝不能加到真实回复的路径上**：那会让用户的对话不落盘、`--resume` 直接失效。
/// 所以做成一个只在探测入口调用的独立函数，而不是塞进 `build_claude_args`。
pub fn ephemeral_probe_args(args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    if !out.iter().any(|arg| arg == NO_SESSION_PERSISTENCE) {
        out.push(NO_SESSION_PERSISTENCE.to_string());
    }
    out
}

const NO_SESSION_PERSISTENCE: &str = "--no-session-persistence";

pub(crate) fn append_chat_mcp_args(
    args: &mut Vec<String>,
    url: &str,
    authorization: &str,
) -> Result<tempfile::NamedTempFile, String> {
    let config = serde_json::json!({
        "mcpServers": {
            (crate::app_mcp::SERVER_NAME): {
                "type": "http",
                "alwaysLoad": true,
                "url": url,
                "headers": { "Authorization": authorization }
            }
        }
    });
    use std::io::Write;
    // NamedTempFile is created owner-only (0600 on Unix) and unlinked on drop.
    let mut file = tempfile::Builder::new()
        .prefix("kivio-claude-mcp-")
        .suffix(".json")
        .tempfile()
        .map_err(|error| format!("Cannot create Claude MCP config: {error}"))?;
    serde_json::to_writer(&mut file, &config)
        .map_err(|error| format!("Cannot write Claude MCP config: {error}"))?;
    file.flush()
        .map_err(|error| format!("Cannot flush Claude MCP config: {error}"))?;
    let path = file
        .path()
        .to_str()
        .ok_or_else(|| "Claude MCP config path is not valid UTF-8".to_string())?;
    args.extend([
        "--mcp-config".to_string(),
        path.to_string(),
        "--allowedTools".to_string(),
        format!("mcp__{}__*", crate::app_mcp::SERVER_NAME),
    ]);
    Ok(file)
}

pub fn build_claude_args(
    ctx: &RuntimeContext,
    options: &RuntimeBuildOptions,
    _prompt: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--replay-user-messages".to_string(),
        "--input-format".to_string(),
        "stream-json".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        // 2.1.211：把子代理的 text / thinking 放进 stream-json；2.1.219 起深度 ≥2
        // 的嵌套子代理也走同一条通道，帧顶层 `parent_tool_use_id` 是派出它的
        // Agent/Task `tool_use` id。不传的话子代理只有 tool_use / tool_result，
        // 卡片上看不到过程。官方文档表有这一项（与隐藏的 `--thinking` 不同）。
        "--forward-subagent-text".to_string(),
    ];
    if ctx.include_partial_messages {
        args.push("--include-partial-messages".to_string());
    }
    // 第三方供应商：光注入环境变量不够 —— 用户 `~/.claude/settings.json` 的 `env` 段会被
    // Claude Code 注入自己进程、盖掉继承来的同名变量（那份文件通常已被 cc-switch 写满）。
    // 这份只含 `{"env": …}` 的覆盖文件才是压得住的一层，见 `provider_profile` 模块头。
    args.extend(crate::external_agents::provider_profile::claude_overlay_args());
    if let Some(model) = options
        .model
        .as_ref()
        .filter(|m| *m != "default" && !m.is_empty())
    {
        // catalog id（claude-sonnet-5）→ settings/env 映射后的 runtime id（cc-gui 同款）。
        let runtime = crate::external_agents::session::claude_init::resolve_claude_cli_model(model);
        if !runtime.is_empty() && runtime != "default" {
            args.push("--model".to_string());
            args.push(runtime);
        }
    }
    // 档位 → flag 的映射交给 `claude_thinking_args`：并非每一档都是 `--effort`
    // （「关闭思考」走 `--thinking disabled`）。
    if let Some(reasoning) = options
        .reasoning
        .as_ref()
        .filter(|r| *r != "default" && !r.is_empty())
    {
        args.extend(claude_thinking_args(reasoning));
    }
    for dir in &ctx.extra_allowed_dirs {
        if !dir.is_empty() {
            args.push("--add-dir".to_string());
            args.push(dir.clone());
        }
    }
    if let Some(session_id) = ctx.resume_session_id.as_ref().filter(|s| !s.is_empty()) {
        args.push("--resume".to_string());
        args.push(session_id.clone());
    } else if let Some(session_id) = ctx.new_session_id.as_ref().filter(|s| !s.is_empty()) {
        args.push("--session-id".to_string());
        args.push(session_id.clone());
    }
    let permission_mode = options
        .sandbox
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_PERMISSION_MODE)
        .to_string();
    args.push("--permission-mode".to_string());
    args.push(permission_mode.clone());
    // 追加在**档位值之后**：`--permission-mode` 与它的值必须相邻，中间插一个 flag 会让
    // 档位变成 `--permission-prompt-tool` 而真正的档位沦为裸位置参数。
    args.extend(claude_permission_prompt_args());
    args
}

/// claude 的默认权限档位。**故意仍是 `bypassPermissions`（全自动放行）**：接上审批之后
/// 把它改成 `default` 会让所有既有用户的对话突然开始弹卡片，那是行为回退而非功能。
/// 想要审批的用户在权限胶囊里选「每次确认」（= `default` 档，见
/// `CLAUDE_AGENT_DEF.sandbox_options`）。
pub const DEFAULT_PERMISSION_MODE: &str = "bypassPermissions";

/// `--permission-prompt-tool stdio`：**每一档都带**（paseo 同款 —— 它的 `canUseTool` 回调
/// 也是无条件挂上，档位交给 CLI 自己判断该不该来问）。
///
/// **这个 flag 不只是「要不要弹审批卡」，它同时是 `AskUserQuestion` / `EnterPlanMode` /
/// `ExitPlanMode` 三个交互工具的总开关。** 本机实测（claude 2.1.207，`system/init` 的
/// `tools[]`，2026-08-04）—— 六个档位全测，结论完全一致：
///
/// | argv | Ask | ExitPlan | EnterPlan |
/// |---|---|---|---|
/// | `--permission-mode {bypassPermissions,plan,acceptEdits,auto}`（不带 flag） | 无 | 无 | 无 |
/// | 同上 **+ `--permission-prompt-tool stdio`** | **有** | **有** | **有** |
///
/// 与档位无关、与 `CLAUDE_CODE_ENABLE_ASK_USER_QUESTION_TOOL` 无关，**只跟这个 flag 绑定**
/// （连 `plan` 档不带 flag 都没有 `ExitPlanMode`）。此前只有 `default` 档带 ⇒ 其余档位下
/// claude 手里根本没有「反问用户」这个工具 ⇒ 这个功能对 99% 的用户等于不存在。
///
/// **各档位的既有行为不变**，差异全部落在收到询问之后怎么处理，而不是带不带 flag：
/// - `bypassPermissions`（默认档）：普通工具由 `claude_mode_auto_allows_tools` 就地放行、
///   不弹卡（用户已经选了「全自动放行」），弹出来的只有问用户卡；
/// - 其余档位：普通工具照常走审批卡。对 `auto` / `dontAsk` 来说这正是那两档的语义
///   （分类器 / 白名单挡下来的那些，本来就该问人，此前是被 CLI 直接拒）；对
///   `acceptEdits` / `plan` 还顺手补上了官方 headless 文档点名的那个坑 ——
///   「Other shell commands and network requests still need an `--allowedTools` entry or a
///   `permissions.allow` rule, otherwise **the run aborts** when one is attempted」，
///   越权操作此前不是「那一次被拒」而是**整轮崩掉**（选了「接受编辑」、claude 跑一句
///   `npm test` 就没了）。
///
/// 值就是字面量 `stdio`（不是某个 MCP 工具名）。两条独立证据：
/// 1. 二进制里 `ekm(mode, …)`：`if(mode==="stdio") return t.createCanUseTool(n)`，
///    否则才去 MCP 工具表里查名字（查不到报
///    `Error: MCP tool … (passed via --permission-prompt-tool) not found. Available MCP tools: …`）；
/// 2. 官方 Agent SDK 在用户提供 `canUseTool` 回调时 push 的正是
///    `["--permission-prompt-tool","stdio"]`（同一处还会拒绝同时传 `permissionPromptToolName`）。
///
/// 真机核实（claude 2.1.220，2026-07-29）：带 flag + `--permission-mode default` 让它写文件
/// ⇒ stdout 收到 `control_request` / `can_use_tool`，回 `{behavior:"allow"}` 文件真的建了、
/// 回 `{behavior:"deny",message}` 文件没建且 message 原样成为 `tool_result`；**不带 flag 的
/// 对照组一条 `control_request` 都没有**，权限被 CLI 直接拒（"…but you haven't granted it yet"）。
pub fn claude_permission_prompt_args() -> Vec<String> {
    vec![
        "--permission-prompt-tool".to_string(),
        "stdio".to_string(),
        // 允许**之后**用 `set_permission_mode` 切到 `bypassPermissions`。
        //
        // 不带它的话那条控制请求会被就地拒掉，回执原文（本机 2.1.207 实测）：
        // `Cannot set permission mode to bypassPermissions because the session was not launched
        //  with --dangerously-skip-permissions`
        // —— 于是「批准计划 + 自动放行」永远切不过去。paseo 靠的是同一个开关
        // （SDK 的 `allowDangerouslySkipPermissions: true`，注释写的就是「保住之后
        // setPermissionMode("bypassPermissions") 的能力」）。
        //
        // **它本身不放松任何权限**：实测带上它启动，`system/init` 的 `permissionMode` 仍是
        // 我们传的那一档（`default` 还是 `default`、`plan` 还是 `plan`），只是解开了「以后
        // 能不能切到 bypass」这把锁。切到 `acceptEdits` / `default` 不需要它。
        "--allow-dangerously-skip-permissions".to_string(),
    ]
}

/// 这一档收到普通工具的 `can_use_tool` 时，是不是**就地放行、不打扰用户**。
///
/// 只有 `bypassPermissions` 是 true：那一档的语义本来就是「全自动放行」，此前连询问通道
/// 都没有。现在为了 `AskUserQuestion` 把通道接上，普通工具必须原地放行 —— 否则「完全」档
/// 会突然开始弹审批卡，那是行为回退。
///
/// `AskUserQuestion` 不受这里管（它不是「要不要放行这个工具」，见 `ApprovalHost::ask`）。
pub fn claude_mode_auto_allows_tools(permission_mode: &str) -> bool {
    permission_mode == DEFAULT_PERMISSION_MODE
}

/// `--append-system-prompt-file <path>`：把 Kivio 的会话级系统指令**追加**到 claude 原生
/// 系统提示之后（不替换）。
///
/// **隐藏 flag**（`--help` 里没有），claude 2.1.220 本机零副作用探针确认存在：
/// 不给值时报 `error: option '--append-system-prompt-file <file>' argument missing`，
/// 而对照的胡编 flag 报 `error: unknown option '--totally-bogus-flag-xyz'`。
///
/// **为什么用 file 形式而不是内联字符串**：Windows 命令行有 32767 字符上限，含 Memory 块的
/// instructions 可能超；npm 安装的用户拿到的是 `claude.cmd`，长参数在批处理转义那层还有风险。
///
/// 独立成函数（而不是给 `RuntimeContext` 加字段）：那是所有 CLI 共用的结构，为一个 claude
/// 专属 flag 加字段要牵动全部 def 的构造点与单测；`build_args` 的签名也一样共用。
pub fn append_system_prompt_file_args(path: &std::path::Path) -> Vec<String> {
    vec![
        "--append-system-prompt-file".to_string(),
        path.to_string_lossy().to_string(),
    ]
}

/// `--system-prompt-snapshot off`（2.1.267+）：续接时让**新的**系统提示生效。
///
/// 默认（on）CLI 在会话首个请求把系统提示连同 `--append-system-prompt-file` 录下来，之后
/// 每次请求和 resume 都原样发录下的那份，直到压缩 ——`--help` 原文 "even when a later launch
/// passes different text"。于是用户改了系统提示 / Memory 后，Kivio 换进程带新文件 `--resume`，
/// CLI 仍发旧的。只在这种「续接且指令变了」的启动加它：平时保留快照，不白丢提示缓存。
///
/// 版本门控：旧 CLI 不认这个 flag 会直接拒绝启动，所以版本未知或低于 2.1.267 都不加。
pub fn system_prompt_snapshot_off_args(cli_version: Option<&str>) -> Vec<String> {
    if claude_version_at_least(cli_version, (2, 1, 267)) {
        vec!["--system-prompt-snapshot".to_string(), "off".to_string()]
    } else {
        Vec::new()
    }
}

/// `--thinking-display summarized`（T3 Code 同款）：`-p` + stream-json 下 CLI 不指定展示方式，
/// 交给 API 默认 —— 新模型默认 `omitted`，思考块只剩签名，思考栏一片空白。显式要摘要。
/// 「关闭思考」档不加（与 `--thinking disabled` 矛盾）。隐藏 flag：SDK 0.2.90 尚无、0.2.100 已有，
/// 旧 CLI 不认会拒绝启动，所以版本未知或低于 2.1.100 都不加。
pub fn thinking_display_args(reasoning: Option<&str>, cli_version: Option<&str>) -> Vec<String> {
    let off = reasoning.is_some_and(|r| r.trim().eq_ignore_ascii_case("off"));
    if off || !claude_version_at_least(cli_version, (2, 1, 100)) {
        return Vec::new();
    }
    vec!["--thinking-display".to_string(), "summarized".to_string()]
}

fn claude_version_at_least(cli_version: Option<&str>, min: (u64, u64, u64)) -> bool {
    cli_version
        .and_then(crate::external_agents::installer::extract_semver)
        .and_then(|v| {
            let mut parts = v.split(['.', '-']).map(|p| p.parse::<u64>().ok());
            Some((parts.next()??, parts.next()??, parts.next()??))
        })
        .is_some_and(|v| v >= min)
}

/// 把 claude 的启动参数改写成「续接 `session_id` 这个原生会话」：先摘掉已有的
/// `--session-id <x>` / `--resume <x>`，再追加 `--resume <session_id>`。
///
/// **为什么需要**：claude 的会话 id 走**启动 flag**（不像 codex/ACP 在握手 RPC 里传），
/// 所以常驻会话的重连必须改参数。而且**只能在首次创建时用 `--session-id`**：同一个 id
/// 再 `--session-id` 一次会被 claude 以「id 已存在」拒绝启动，`--resume` 才是「接着聊」。
/// 常驻改造前每轮都新起进程、每轮都由 `resolve_agent_resume_context` 决定用哪个 flag，
/// 所以这个改写点此前不存在。
pub fn claude_args_resuming(args: &[String], session_id: &str) -> Vec<String> {
    claude_args_with_session_flag(args, "--resume", session_id)
}

/// 把启动参数改写成「开一个**全新**会话」：摘掉已有的 `--session-id <x>` / `--resume <x>`，
/// 换成 `--session-id <session_id>`。
///
/// **用途只有一个**：`--resume` 的目标会话在 claude 那边已经不存在了
/// （`No conversation found with session ID`，见 `stream::claude::is_missing_session_error`）。
/// 这时拿同一份参数重连是必然再失败一次，正确处置是换个新 id 从空上下文继续，
/// 并告诉用户上下文已重置。
///
/// 新 id 必须是**没用过的**（调用方给一个新 UUID）：claude 对 `--session-id` 的要求是
/// 「这个 id 还不存在」，把那个刚刚被判定为「找不到」的 id 再拿来用属于赌它的失败原因
/// 一定是「文件真的没了」而不是「文件在但读不了」——不值得赌。
pub fn claude_args_fresh_session(args: &[String], session_id: &str) -> Vec<String> {
    claude_args_with_session_flag(args, "--session-id", session_id)
}

/// 摘掉全部会话 flag（连值一起）再追加 `flag value`。
///
/// 两个改写口（续接 / 开新）共用这一份：值本身可能长得像别的东西，只摘 flag 会把裸 id
/// 留成非法位置参数，这个坑不该有第二份实现（spec 第 2 条）。
fn claude_args_with_session_flag(args: &[String], flag: &str, session_id: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(args.len() + 2);
    let mut skip_next = false;
    for arg in args {
        if skip_next {
            skip_next = false;
            continue;
        }
        if arg == "--session-id" || arg == "--resume" || arg == "--resume-session-at" {
            // 成对出现，值一起摘掉（值本身可能长得像别的东西，绝不能只摘 flag）。
            skip_next = true;
            continue;
        }
        // 回退分叉（`claude_args_rewound_fork`）的开关只对 `--resume` 有意义，随它一起摘。
        if arg == "--fork-session" {
            continue;
        }
        out.push(arg.clone());
    }
    out.push(flag.to_string());
    out.push(session_id.to_string());
    out
}

/// 从启动参数里读回 claude 的原生 session id（`--session-id <id>` 或 `--resume <id>`）。
///
/// codex / ACP 的 native id 是握手响应给的；claude 的是我们自己在参数里放进去的，
/// 所以重连时只能从参数读回来（`system/init` / `result` 的 `session_id` 会在第一轮覆盖它）。
pub fn claude_session_id_from_args(args: &[String]) -> Option<String> {
    // `--resume <old> --fork-session --session-id <new>` runs as <new>, so `--session-id` wins.
    let value_of = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
            .filter(|id| !id.is_empty())
    };
    value_of("--session-id").or_else(|| value_of("--resume"))
}

/// Resume a fork of the session that ends at `entry_id` (a transcript chain-entry UUID), running
/// as `fork_id`. Claude copies the kept prefix into the new session and leaves the original
/// transcript untouched (checked with claude 2.1.282: `system/init` reports `fork_id`).
pub fn claude_args_rewound_fork(args: &[String], entry_id: &str, fork_id: &str) -> Vec<String> {
    let mut out = args.to_vec();
    out.extend([
        "--resume-session-at".to_string(),
        entry_id.to_string(),
        "--fork-session".to_string(),
        "--session-id".to_string(),
        fork_id.to_string(),
    ]);
    out
}

/// 从启动参数读回 `--model` 的值。
///
/// 常驻会话要知道「这个进程现在跑的是哪个模型」才能判断本轮要不要发 `set_model`；
/// 和 session id 一样，这个事实只存在于我们自己拼的 argv 里。
pub fn claude_model_from_args(args: &[String]) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == "--model")
        .map(|pair| pair[1].clone())
        .filter(|model| !model.is_empty())
}

pub fn claude_permission_mode_from_args(args: &[String]) -> String {
    args.windows(2)
        .find(|pair| pair[0] == "--permission-mode")
        .map(|pair| pair[1].as_str())
        .filter(|mode| !mode.is_empty())
        .unwrap_or(DEFAULT_PERMISSION_MODE)
        .to_string()
}

pub const CLAUDE_AGENT_DEF: RuntimeAgentDef = RuntimeAgentDef {
    id: "claude",
    name: "Claude Code",
    bin: "claude",
    fallback_bins: &["openclaude"],
    version_args: &["--version"],
    auth_probe_args: Some(&["auth", "status"]),
    fallback_models: CLAUDE_BUILTIN_TIERS,
    reasoning_options: REASONING,
    // `default` asks through the stdio control channel. `auto` uses Claude's classifier and
    // falls back to asking; `dontAsk` only permits allow-rules/read-only commands.
    delegation: crate::external_agents::delegation::CLAUDE,
    sandbox_options: &[
        ("plan", "计划 (只读)"),
        ("default", "每次确认"),
        ("acceptEdits", "接受编辑"),
        ("auto", "自动"),
        ("dontAsk", "不打扰 (只放行安全操作)"),
        ("bypassPermissions", "完全 (默认)"),
    ],
    list_models_args: None,
    list_models_timeout_secs: Some(10),
    models_from_stderr: false,
    model_probe: Some(ModelProbeStrategy::ClaudeInit),
    model_probe_args: None,
    current_config: super::super::types::CurrentConfigStrategy::Claude,
    provider_profile: super::super::types::ProviderProfileStrategy::Claude,
    native_providers: super::super::types::NativeProviderStrategy::None,
    context_window: super::super::types::ContextWindowStrategy::Claude,
    usage_fallback: super::super::types::UsageFallbackStrategy::None,
    error_policy: super::super::types::AgentErrorPolicy::login("claude /login"),
    launch: super::super::types::AgentLaunchPolicy::DEFAULT,
    instructions_via_launch_flag: true,
    compact_prompt: Some("/compact"),
    install: super::super::types::AgentInstallSpec {
        npm_package: Some("@anthropic-ai/claude-code"),
        npm_install_args: &["--allow-scripts=@anthropic-ai/claude-code"],
        pypi_package: None,
        script_unix: Some("curl -fsSL https://claude.ai/install.sh | bash"),
        script_windows: Some("irm https://claude.ai/install.ps1 | iex"),
        update: super::super::types::UpdateStrategy::Command(&["update"]),
        latest_version: super::super::types::LatestVersionStrategy::Registry,
        docs: "https://code.claude.com/docs/en/setup",
        config_dir: Some(".claude"),
        config_dir_env: None,
        requires_pnpm: false,
        post_install: super::super::types::PostInstallStrategy::None,
    },
    import: super::super::types::AgentImportPolicy {
        discovery: super::super::types::ImportDiscoveryStrategy::FileHistory,
        history_source: super::super::types::HistorySourceStrategy::ClaudeJsonl,
        history_title: super::super::types::HistoryTitleStrategy::Claude,
    },
    run: super::super::types::AgentRunPolicy {
        additional_dirs: super::super::types::AdditionalDirsStrategy::Effective,
        model_selection: super::super::types::ModelSelectionStrategy::ClaudeWire,
        ..super::super::types::AgentRunPolicy::STANDARD
    },
    slash_strategy: super::super::types::SlashStrategy::ClaudeInit,
    // 2.1.233：Sonnet 5 / Fable 5 / Mythos 5 / Opus 4.8 及更新模型默认拆掉
    // TaskCreate/Get/Update/List 和 TodoWrite。Kivio 对话 Todo 条靠这些工具
    // 驱动，必须显式要回来。用户覆盖 `env_for("claude")` 可以关掉。
    env: &[("CLAUDE_CODE_ENABLE_TODO_TOOLS", "1")],
    max_prompt_arg_bytes: None,
    prompt_via_stdin: true,
    prompt_input_format: PromptInputFormat::StreamJson,
    stream_format: StreamFormat::ClaudeStreamJson,
    resumes_session_via_cli: true,
    image_input: CapabilitySupport::Native,
    steering: CapabilitySupport::Native,
    follow_up: CapabilitySupport::Fallback,
    rewind: RewindStrategy::ClaudeTranscript,
    account: Some(AccountProbe {
        args: &[
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--replay-user-messages",
        ],
        protocol: AccountProtocol::ClaudeControl,
    }),
    image_mime_whitelist: &["image/jpeg", "image/png", "image/gif", "image/webp"],
    build_args: build_claude_args,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_mcp_args_preserve_other_servers_and_allow_direct_chat_tools() {
        let mut args = vec!["--permission-mode".to_string(), "plan".to_string()];
        let file =
            append_chat_mcp_args(&mut args, "http://127.0.0.1:1234/mcp", "Bearer secret").unwrap();
        assert!(args.iter().all(|arg| !arg.contains("Bearer secret")));
        let config = args.iter().position(|arg| arg == "--mcp-config").unwrap();
        let path = std::path::PathBuf::from(&args[config + 1]);
        assert_eq!(path.as_path(), file.path());
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "mcpServers": {"Kivio-server": {
                    "type": "http", "alwaysLoad": true, "url": "http://127.0.0.1:1234/mcp",
                    "headers": {"Authorization": "Bearer secret"}
                }}
            })
        );
        let allowed = args.iter().position(|arg| arg == "--allowedTools").unwrap();
        assert_eq!(args[allowed + 1], "mcp__Kivio-server__*");
        assert!(!args.iter().any(|arg| arg == "--strict-mcp-config"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(file);
        assert!(!path.exists());
    }

    #[test]
    fn claude_build_args_includes_resume_and_add_dir() {
        let args = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec!["/skills".to_string()],
                resume_session_id: Some("sess-1".to_string()),
                new_session_id: None,
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: Some("sonnet".to_string()),
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert!(args.contains(&"--resume".to_string()));
        assert!(args.contains(&"sess-1".to_string()));
        assert!(args.contains(&"--add-dir".to_string()));
        assert!(args.contains(&"/skills".to_string()));
        assert!(args.contains(&"--model".to_string()));
    }

    #[test]
    fn claude_build_args_passes_effort_when_set() {
        let mk = |reasoning: Option<&str>| {
            build_claude_args(
                &RuntimeContext {
                    extra_allowed_dirs: vec![],
                    resume_session_id: None,
                    new_session_id: None,
                    include_partial_messages: false,
                },
                &RuntimeBuildOptions {
                    model: None,
                    reasoning: reasoning.map(str::to_string),
                    sandbox: None,
                },
                None,
            )
        };
        let high = mk(Some("high"));
        assert!(high.windows(2).any(|w| w == ["--effort", "high"]));
        // "default" / none → no --effort (Claude uses its own default).
        assert!(!mk(Some("default")).contains(&"--effort".to_string()));
        assert!(!mk(None).contains(&"--effort".to_string()));
    }

    /// 「关闭思考」这一档必须走 `--thinking disabled`，而**不是** `--effort off`
    /// （`off` 不是 `--effort` 的合法取值，CLI 会打一句 warning 后按默认档跑 —— 也就是
    /// 用户点了「关闭思考」却照样在思考，且没有任何可见信号）。
    #[test]
    fn thinking_off_uses_the_thinking_flag_not_effort() {
        let args = claude_thinking_args("off");
        assert_eq!(args, vec!["--thinking".to_string(), "disabled".to_string()]);
        // 这一档绝不能同时带 `--effort`：「不要思考」再叠思考强度自相矛盾。
        assert!(!args.contains(&"--effort".to_string()));

        let full = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: Some("off".to_string()),
                sandbox: None,
            },
            None,
        );
        assert!(full.windows(2).any(|w| w == ["--thinking", "disabled"]));
        assert!(!full.contains(&"--effort".to_string()));
    }

    /// `ultracode` 是 `--effort` 的取值（CLI 自己的 `/effort` 用法串里就有它），
    /// 不是独立 flag、也不需要 `--settings` 传配置键。
    #[test]
    fn ultracode_is_an_effort_value() {
        assert_eq!(
            claude_thinking_args("ultracode"),
            vec!["--effort".to_string(), "ultracode".to_string()]
        );
        // 不得凭空引入 `--ultracode`（实测不存在）或 `--settings`（会牵扯用户配置层）。
        let args = claude_thinking_args("ultracode");
        assert!(!args.iter().any(|a| a == "--ultracode" || a == "--settings"));
    }

    /// 档位表里每一项都必须能拼出合法参数，且 REASONING 的 id 与拼装分支不会分叉。
    #[test]
    fn every_reasoning_option_maps_to_flags() {
        for (id, label) in REASONING {
            assert!(!label.is_empty(), "{id} 缺 label");
            let args = claude_thinking_args(id);
            match *id {
                "default" => assert!(args.is_empty(), "default 不该传 flag：{args:?}"),
                "off" => assert_eq!(args[0], "--thinking"),
                _ => {
                    assert_eq!(args[0], "--effort");
                    assert_eq!(args[1], *id);
                }
            }
            // flag 与值必须成对，不能出现落单的 flag。
            assert!(args.len() % 2 == 0, "{id} 参数不成对：{args:?}");
        }
    }

    /// 大小写 / 空白不该让档位掉进「未知取值」——CLI 对未知 `--effort` 只打一句 warning，
    /// 静默降级成默认档。
    #[test]
    fn reasoning_values_are_normalized() {
        assert_eq!(
            claude_thinking_args("  Off  "),
            vec!["--thinking".to_string(), "disabled".to_string()]
        );
        assert_eq!(
            claude_thinking_args("XHigh"),
            vec!["--effort".to_string(), "xhigh".to_string()]
        );
        assert!(claude_thinking_args("   ").is_empty());
    }

    /// 探测参数必须带 `--no-session-persistence`（否则每次探测都在用户的 claude
    /// 会话列表里留一个空壳会话），且**只有探测**带 —— `build_claude_args` 自身绝不能带，
    /// 那会让真实对话不落盘、`--resume` 直接失效。
    #[test]
    fn probe_args_disable_session_persistence_but_reply_args_do_not() {
        let reply = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: Some("sess-1".to_string()),
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert!(
            !reply.contains(&"--no-session-persistence".to_string()),
            "回复路径带上了不落盘 flag —— 用户的对话会消失、--resume 失效：{reply:?}"
        );

        let probe = ephemeral_probe_args(&reply);
        assert!(probe.contains(&"--no-session-persistence".to_string()));
        // 其余参数原样保留（探测靠 `-p` + stream-json 才能读到 system/init）。
        for expected in &reply {
            assert!(probe.contains(expected), "探测参数丢了 {expected}");
        }
        // 幂等：重复套用不得出现两份。
        let twice = ephemeral_probe_args(&probe);
        assert_eq!(
            twice
                .iter()
                .filter(|a| *a == "--no-session-persistence")
                .count(),
            1,
            "{twice:?}"
        );
    }

    /// 子代理正文靠 `--forward-subagent-text` 才会进 stream-json（否则只有
    /// tool_use / tool_result）。探测路径经由 `ephemeral_probe_args` 套在同一份
    /// argv 上，也会带上——探测只读 init，多这一个 boolean flag 无副作用。
    #[test]
    fn build_args_forwards_subagent_text() {
        let args = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: Some("sess-1".to_string()),
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert!(
            args.contains(&"--forward-subagent-text".to_string()),
            "缺了子代理转发 flag，Task 卡上看不到过程：{args:?}"
        );
        assert_eq!(
            args.iter()
                .filter(|a| *a == "--forward-subagent-text")
                .count(),
            1,
            "{args:?}"
        );
    }

    /// 2.1.233 起新模型默认没有 Todo 工具。这一项必须在 `def.env` 里，探测和
    /// 真回复都走 `agent_cli_command`，只写进某一条 spawn 路径会漏。
    #[test]
    fn spawn_env_reenables_todo_tools() {
        assert!(
            CLAUDE_AGENT_DEF
                .env
                .iter()
                .any(|(key, value)| *key == "CLAUDE_CODE_ENABLE_TODO_TOOLS" && *value == "1"),
            "缺 CLAUDE_CODE_ENABLE_TODO_TOOLS=1：{env:?}",
            env = CLAUDE_AGENT_DEF.env
        );
    }

    #[test]
    fn system_prompt_snapshot_off_is_version_gated() {
        let off = vec!["--system-prompt-snapshot".to_string(), "off".to_string()];
        assert_eq!(
            system_prompt_snapshot_off_args(Some("2.1.287 (Claude Code)")),
            off
        );
        assert_eq!(system_prompt_snapshot_off_args(Some("2.1.267")), off);
        assert!(system_prompt_snapshot_off_args(Some("2.1.266 (Claude Code)")).is_empty());
        assert!(system_prompt_snapshot_off_args(None).is_empty());
    }

    #[test]
    fn thinking_display_summarized_is_version_gated_and_skipped_when_off() {
        let summarized = vec!["--thinking-display".to_string(), "summarized".to_string()];
        assert_eq!(
            thinking_display_args(Some("high"), Some("2.1.316 (Claude Code)")),
            summarized
        );
        assert_eq!(thinking_display_args(None, Some("2.1.100")), summarized);
        assert!(thinking_display_args(Some(" Off "), Some("2.1.316")).is_empty());
        assert!(thinking_display_args(None, Some("2.1.99")).is_empty());
        assert!(thinking_display_args(None, None).is_empty());
    }

    /// `--append-system-prompt-file` 必须是「flag 后紧跟路径」的成对形式，
    /// 且是 append 语义（不替换 claude 原生系统提示）。
    #[test]
    fn append_system_prompt_file_args_pair_the_flag_with_the_path() {
        let args = append_system_prompt_file_args(std::path::Path::new("/tmp/kivio-extsys-c1.md"));
        assert_eq!(
            args,
            vec![
                "--append-system-prompt-file".to_string(),
                "/tmp/kivio-extsys-c1.md".to_string(),
            ]
        );
        // 拼到 build_args 之后仍是相邻的一对（顺序无关，但成对不可拆）。
        let mut full = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        full.extend(append_system_prompt_file_args(std::path::Path::new(
            "/tmp/x.md",
        )));
        assert!(full
            .windows(2)
            .any(|w| w == ["--append-system-prompt-file", "/tmp/x.md"]));
    }

    /// Windows 路径（含反斜杠与空格）必须原样传，不做任何转义/引号包裹——
    /// 它是 argv 里的一个独立元素，加引号反而会让 CLI 找不到文件。
    #[test]
    fn append_system_prompt_file_keeps_windows_paths_verbatim() {
        let args = append_system_prompt_file_args(std::path::Path::new(
            r"C:\Users\a b\AppData\Local\Temp\kivio-extsys-c1.md",
        ));
        assert_eq!(
            args[1],
            r"C:\Users\a b\AppData\Local\Temp\kivio-extsys-c1.md"
        );
    }

    // ---- 工具审批：--permission-prompt-tool stdio 的门控 ----

    /// **默认档接上通道之后，用户可感知的行为必须一字不变**：默认档仍是
    /// `bypassPermissions`，而它带 flag 只是为了 `AskUserQuestion`（那是这个工具唯一的
    /// 开关，见 `claude_permission_prompt_args` 的实测矩阵）——普通工具就地放行、不弹卡。
    #[test]
    fn the_default_permission_mode_still_asks_for_nothing() {
        assert_eq!(DEFAULT_PERMISSION_MODE, "bypassPermissions");
        assert!(
            claude_mode_auto_allows_tools("bypassPermissions"),
            "「完全」档的普通工具必须就地放行，否则既有用户会突然开始弹卡片"
        );
        for mode in ["default", "acceptEdits", "plan", "auto", "dontAsk", ""] {
            assert!(
                !claude_mode_auto_allows_tools(mode),
                "{mode} 档不该被就地放行（那是偷偷降级成 bypassPermissions）"
            );
        }
    }

    /// argv 层面：每一档都带 flag（否则那一档的 claude 手里没有问用户这个工具），
    /// 而档位值本身照原样传给 CLI。
    #[test]
    fn build_args_carries_the_prompt_tool_only_for_the_ask_mode() {
        let mk = |sandbox: Option<&str>| {
            build_claude_args(
                &RuntimeContext {
                    extra_allowed_dirs: vec![],
                    resume_session_id: None,
                    new_session_id: None,
                    include_partial_messages: false,
                },
                &RuntimeBuildOptions {
                    model: None,
                    reasoning: None,
                    sandbox: sandbox.map(str::to_string),
                },
                None,
            )
        };
        for (mode, expected_mode) in [
            (Some("default"), "default"),
            (Some("bypassPermissions"), "bypassPermissions"),
            (Some("plan"), "plan"),
            (Some("acceptEdits"), "acceptEdits"),
            (Some("auto"), "auto"),
            (Some("dontAsk"), "dontAsk"),
            (None, DEFAULT_PERMISSION_MODE),
        ] {
            let args = mk(mode);
            assert!(
                args.windows(2)
                    .any(|w| w == ["--permission-prompt-tool", "stdio"]),
                "{mode:?} 该带审批 flag —— 它是问用户工具的总开关"
            );
            // 少了这个，「批准计划 + 自动放行」切档会被 CLI 拒（实测回执见
            // `claude_permission_prompt_args`）。
            assert!(
                args.contains(&"--allow-dangerously-skip-permissions".to_string()),
                "{mode:?} 该带解锁 bypass 切档的 flag"
            );
            // 档位与它的值仍然相邻（中间插 flag 会让档位沦为裸位置参数）。
            assert!(args
                .windows(2)
                .any(|w| w == ["--permission-mode", expected_mode]));
        }
    }

    // ---- B1：常驻会话的重连参数改写 ----

    fn args_with(session_flag: &str, id: &str) -> Vec<String> {
        build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec!["/skills".to_string()],
                resume_session_id: (session_flag == "--resume").then(|| id.to_string()),
                new_session_id: (session_flag == "--session-id").then(|| id.to_string()),
                include_partial_messages: true,
            },
            &RuntimeBuildOptions {
                model: Some("opus".to_string()),
                reasoning: None,
                sandbox: None,
            },
            None,
        )
    }

    /// 首次是 `--session-id <new>`；重连必须改成 `--resume <同一个 id>`——
    /// 同一个 id 再 `--session-id` 一次会被 claude 以「id 已存在」拒绝启动。
    #[test]
    fn reconnect_args_turn_session_id_into_resume() {
        let first = args_with("--session-id", "sess-1");
        let again = claude_args_resuming(&first, "sess-1");
        assert!(
            !again.contains(&"--session-id".to_string()),
            "重连仍带 --session-id，claude 会拒绝启动：{again:?}"
        );
        assert!(again.windows(2).any(|w| w == ["--resume", "sess-1"]));
        // 其余参数必须原样保留（模型 / allowed dir / partial messages / permission mode）。
        for expected in [
            "--include-partial-messages",
            "--model",
            "opus",
            "--add-dir",
            "/skills",
            "--permission-mode",
        ] {
            assert!(again.contains(&expected.to_string()), "丢了 {expected}");
        }
    }

    /// 已经是 `--resume` 时不得出现两份（第二次重连也走同一个函数）。
    #[test]
    fn reconnect_args_do_not_duplicate_resume() {
        let again = claude_args_resuming(&args_with("--resume", "sess-1"), "sess-1");
        assert_eq!(
            again.iter().filter(|a| *a == "--resume").count(),
            1,
            "{again:?}"
        );
        assert!(again.windows(2).any(|w| w == ["--resume", "sess-1"]));
    }

    /// 值必须跟着 flag 一起摘掉：只摘 flag 会把裸 id 留成一个非法位置参数。
    #[test]
    fn reconnect_args_drop_the_old_id_value_too() {
        let again = claude_args_resuming(&args_with("--session-id", "old-id"), "new-id");
        assert!(!again.contains(&"old-id".to_string()), "{again:?}");
        assert!(again.windows(2).any(|w| w == ["--resume", "new-id"]));
    }

    #[test]
    fn session_id_is_read_back_from_args() {
        assert_eq!(
            claude_session_id_from_args(&args_with("--session-id", "sess-a")).as_deref(),
            Some("sess-a")
        );
        assert_eq!(
            claude_session_id_from_args(&args_with("--resume", "sess-b")).as_deref(),
            Some("sess-b")
        );
        // 没有任何会话 flag（探测路径可能这样）时不得编一个出来。
        let bare = build_claude_args(
            &RuntimeContext {
                extra_allowed_dirs: vec![],
                resume_session_id: None,
                new_session_id: None,
                include_partial_messages: false,
            },
            &RuntimeBuildOptions {
                model: None,
                reasoning: None,
                sandbox: None,
            },
            None,
        );
        assert_eq!(claude_session_id_from_args(&bare), None);
    }

    #[test]
    fn rewound_fork_runs_under_the_fork_id() {
        let args = claude_args_rewound_fork(&args_with("--resume", "old"), "entry-9", "fork-1");
        assert!(args.windows(2).any(|w| w == ["--resume", "old"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["--resume-session-at", "entry-9"]));
        assert!(args.contains(&"--fork-session".to_string()));
        // The live handle and stored binding must follow the fork, not the original session.
        assert_eq!(
            claude_session_id_from_args(&args).as_deref(),
            Some("fork-1")
        );
        // Losing the original session drops the whole fork request, not just `--resume`.
        let fresh = claude_args_fresh_session(&args, "fresh");
        assert!(
            !fresh.iter().any(|arg| arg.starts_with("--resume")
                || arg == "--fork-session"
                || arg == "entry-9"),
            "{fresh:?}"
        );
        assert_eq!(
            claude_session_id_from_args(&fresh).as_deref(),
            Some("fresh")
        );
    }
}
