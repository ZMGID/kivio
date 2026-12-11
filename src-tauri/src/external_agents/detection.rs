use crate::external_agents::spawn::{CliProcessOutput, CliSpawnInterrupted};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

use crate::external_agents::providers::dsh::{DEFAULT_MODEL as DSH_DEFAULT_MODEL, OFFICIAL_MODELS};
use crate::external_agents::session::acp::{detect_acp_models, detect_antigravity_acp_models};
use crate::external_agents::session::claude_init::detect_claude_models;
use crate::external_agents::session::codex_app_server::{
    codex_static_fallback_probe, detect_codex_models, merge_codex_model_catalog,
    parse_codex_model_list_result,
};
use crate::external_agents::session::live::ResourceLease;
use crate::external_agents::session::pi_rpc::parse_pi_models;
use crate::external_agents::types::{
    default_model_option, fallback_models_from_pairs, reasoning_options_from_pairs,
    CurrentConfigStrategy, DetectedAgent, ModelProbeStrategy, ModelSource, NativeProviderStrategy,
    NativeProviderSummary, RuntimeAgentDef, RuntimeModelOption,
};
use crate::proc::NoConsoleWindow;

pub const EXTERNAL_AGENT_MODELS_CACHE_TTL: Duration = Duration::from_secs(300);
/// fallback（探测失败降级）结果的短负缓存 TTL：防止用户反复打开下拉连续触发 15s 探测风暴，
/// 又能在登录/网络恢复后较快重探。force 刷新绕过。
pub const EXTERNAL_AGENT_MODELS_FALLBACK_TTL: Duration = Duration::from_secs(30);

/// 可用性缓存与 cwd 无关（binary/version/auth 都不随目录变），用全局常量 key + 长 TTL。
/// 换会话直接命中，不再重测。手动刷新（force）绕过。
pub const AVAILABILITY_CACHE_KEY: &str = "__availability__";
pub const AVAILABILITY_CACHE_TTL: Duration = Duration::from_secs(600);

/// 只探可用性（binary + version + auth），**不跑昂贵的模型探测**（claude 达 25s）。
/// models 回填 `fallback_models`——列表阶段不展示真实模型，选中后由模型层懒查覆盖。
pub(super) async fn detect_availability_single(
    def: &RuntimeAgentDef,
) -> Result<DetectedAgent, CliSpawnInterrupted> {
    let _resource = ResourceLease::pending(def.id).map_err(CliSpawnInterrupted)?;
    let path = super::spawn::try_resolve_binary(def).await?;
    let available = path.is_some();
    let version = if available {
        probe_version(def, path.as_deref()).await?
    } else {
        None
    };
    let auth_status = if available {
        probe_auth(def, path.as_deref()).await?
    } else {
        Some("unavailable".to_string())
    };
    Ok(DetectedAgent {
        id: def.id.to_string(),
        name: def.name.to_string(),
        available,
        path: path.map(|p| p.to_string_lossy().into_owned()),
        version,
        models: fallback_models_from_pairs(def.fallback_models),
        reasoning_options: reasoning_options_from_pairs(def.reasoning_options),
        sandbox_options: sandbox_options_for(def),
        auth_status,
        native_providers: native_provider_summaries(def),
        disabled: false,
        capabilities: def.capabilities(),
    })
}

pub(super) struct AvailabilityScan {
    pub(super) agents: Vec<DetectedAgent>,
    pub(super) complete: bool,
}

/// 并发探测所有 CLI 的可用性（cwd 无关）。
pub(super) async fn scan_availability(
    definitions: &[RuntimeAgentDef],
    previous: &[DetectedAgent],
) -> AvailabilityScan {
    let handles: Vec<_> = definitions
        .iter()
        .cloned()
        .map(|def| {
            (
                def.id,
                tokio::spawn(async move { detect_availability_single(&def).await }),
            )
        })
        .collect();
    let mut scan = AvailabilityScan {
        agents: Vec::with_capacity(handles.len()),
        complete: true,
    };
    for (id, handle) in handles {
        match handle.await {
            Ok(Ok(agent)) => {
                scan.agents.push(agent);
                continue;
            }
            Ok(Err(_)) => {}
            Err(err) => eprintln!("[external-agent] availability probe task join failed: {err}"),
        }
        scan.complete = false;
        if let Some(agent) = previous.iter().find(|agent| agent.id == id) {
            scan.agents.push(agent.clone());
        }
    }
    scan
}

/// 单个 agent 的模型探测结果：模型列表 + reasoning 选项 + 来源 + 失败摘要，以及 CLI 自己当前
/// 配置的模型/推理等级（current_*，用于胶囊回填「同步 CLI 当前配置」）。current_* 拿不到 → None
/// → 前端显示「自动」。
pub struct AgentModelsResult {
    pub models: Vec<RuntimeModelOption>,
    pub reasoning_options: Vec<RuntimeModelOption>,
    pub source: ModelSource,
    pub probe_error: Option<String>,
    pub current_model: Option<String>,
    pub current_reasoning: Option<String>,
    /// 按模型区分的 effort 档位（kimi：K3 有 low/high/max，K2.7 always_thinking 无）。
    /// 空 = 不按模型区分，前端只用 `reasoning_options`。
    pub reasoning_by_model: std::collections::HashMap<String, Vec<RuntimeModelOption>>,
}

/// 只探单个 agent 的模型（cwd-scoped），供懒查命令用。返回模型、reasoning 选项，以及来源
/// （probed=真实探测 / fallback=探测失败降级静态表）、失败摘要与 CLI 当前配置。
pub async fn detect_agent_models(def: &RuntimeAgentDef, cwd: &Path) -> AgentModelsResult {
    let reasoning = reasoning_options_from_pairs(def.reasoning_options);
    let path = super::spawn::resolve_binary(def).await;
    let Some(_) = path.as_ref() else {
        return AgentModelsResult {
            models: fallback_models_from_pairs(def.fallback_models),
            reasoning_options: reasoning,
            source: ModelSource::Fallback,
            probe_error: Some("CLI 未安装或不在 PATH".to_string()),
            current_model: None,
            current_reasoning: None,
            reasoning_by_model: std::collections::HashMap::new(),
        };
    };
    match probe_models(def, path.as_deref(), cwd).await {
        Ok(probe) => {
            let models = probe.models;
            let mut current_model = probe.current_model;
            let mut current_reasoning = probe.current_reasoning;
            let probed_reasoning = probe.reasoning_options;
            let mut reasoning_by_model = probe.reasoning_by_model;
            // codex 的当前模型/推理不来自 model/list，而是读 config.toml 顶层键。
            match def.current_config {
                CurrentConfigStrategy::Codex => {
                    let (cm, cr) = read_codex_current_config();
                    current_model = current_model.or(cm);
                    current_reasoning = current_reasoning.or(cr);
                }
                CurrentConfigStrategy::Pi => {
                    let (cm, cr) = read_pi_current_config();
                    current_model = current_model.or(cm);
                    current_reasoning = current_reasoning.or(cr);
                }
                CurrentConfigStrategy::Kimi => {
                    let (cm, cr) = read_kimi_current_config();
                    current_model = current_model.or(cm);
                    current_reasoning = current_reasoning.or(cr);
                    for (model_id, (opts, default_effort)) in read_kimi_model_efforts() {
                        if current_reasoning.is_none()
                            && current_model.as_deref() == Some(model_id.as_str())
                        {
                            current_reasoning = default_effort;
                        }
                        reasoning_by_model.insert(model_id, opts);
                    }
                }
                CurrentConfigStrategy::Claude => {
                    current_reasoning = current_reasoning.or_else(
                        crate::external_agents::session::claude_init::claude_config_effort,
                    );
                }
                CurrentConfigStrategy::None => {}
            }
            // CLI 自报的多档优先；空（或已被滤掉的 On-only）回落 def 静态表。
            let mut reasoning_options = if probed_reasoning.is_empty() {
                reasoning
            } else {
                probed_reasoning
            };
            // 当前模型若有 per-model effort 表（kimi / codex / grok 等 ACP），
            // 用该表作为全局 reasoning_options（胶囊默认档位列表）。
            if !reasoning_by_model.is_empty() {
                if let Some(model) = current_model.as_deref() {
                    if let Some(opts) = reasoning_by_model.get(model) {
                        reasoning_options = opts.clone();
                    }
                }
            }
            // 当前档位若不在可选列表里（比如残留的 "on"），清掉以免胶囊显示 On。
            if let Some(cur) = current_reasoning.as_deref() {
                let known = reasoning_options.iter().any(|o| o.id == cur)
                    || reasoning_by_model
                        .values()
                        .any(|opts| opts.iter().any(|o| o.id == cur));
                if !known
                    && matches!(
                        cur.to_lowercase().as_str(),
                        "on" | "off" | "true" | "false" | "enabled" | "disabled"
                    )
                {
                    current_reasoning = None;
                }
            }
            AgentModelsResult {
                models,
                reasoning_options,
                source: ModelSource::Probed,
                probe_error: None,
                current_model,
                current_reasoning,
                reasoning_by_model,
            }
        }
        Err(err) => {
            eprintln!("[external-agent] {} model probe failed: {err}", def.id);
            let models = if matches!(def.model_probe, Some(ModelProbeStrategy::CodexAppServer)) {
                let (configured, _) = read_codex_current_config();
                merge_codex_model_catalog(codex_static_fallback_probe(), configured.as_deref())
                    .models
            } else {
                fallback_models_from_pairs(def.fallback_models)
            };
            // codex fallback：给每个真实模型挂上静态 effort，前端换模型时仍有档位可选。
            let reasoning_by_model = if matches!(def.current_config, CurrentConfigStrategy::Codex) {
                models
                    .iter()
                    .filter(|m| m.id != "default")
                    .map(|m| (m.id.clone(), reasoning.clone()))
                    .collect()
            } else {
                HashMap::new()
            };
            AgentModelsResult {
                models,
                reasoning_options: reasoning,
                source: ModelSource::Fallback,
                probe_error: Some(err),
                current_model: None,
                current_reasoning: None,
                reasoning_by_model,
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct DshSettings {
    #[serde(rename = "agent-default-model")]
    agent_default_model: Option<DshDefaultModel>,
    #[serde(rename = "api-gateway")]
    api_gateway: Option<DshDefaultModel>,
    #[serde(rename = "llm-deepseek")]
    llm_deepseek: Option<DshDeepseekSettings>,
    #[serde(rename = "llm-pi-ai")]
    llm_pi_ai: Option<DshPiAiSettings>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshDefaultModel {
    provider: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshDeepseekSettings {
    /// `None` = 适配器默认目录；`Some([])` = 用户明确不公布任何模型。
    models: Option<Vec<DshModelEntry>>,
    thinking: Option<String>,
    reasoning_effort: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DshPiAiSettings {
    #[serde(default)]
    providers: HashMap<String, DshProviderSettings>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshProviderSettings {
    display_name: Option<String>,
    #[serde(alias = "baseURL")]
    base_url: Option<String>,
    api: Option<String>,
    #[serde(default)]
    models: Vec<DshModelEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum DshModelEntry {
    Id(String),
    Detail(DshModelDetail),
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DshModelDetail {
    id: String,
    name: Option<String>,
    context_window: Option<u32>,
    #[serde(alias = "input")]
    input_modalities: Option<Vec<String>>,
    #[serde(default, rename = "reasoningEfforts")]
    reasoning_efforts: Option<serde_yaml::Value>,
}

impl DshModelEntry {
    fn parts(&self) -> Option<(&str, &str, Option<u32>)> {
        match self {
            DshModelEntry::Id(id) => {
                let id = id.trim();
                (!id.is_empty()).then_some((id, id, None))
            }
            DshModelEntry::Detail(detail) => {
                let id = detail.id.trim();
                if id.is_empty() {
                    return None;
                }
                let name = detail
                    .name
                    .as_deref()
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or(id);
                Some((id, name, detail.context_window))
            }
        }
    }

    fn input_modalities(&self) -> Option<&[String]> {
        match self {
            DshModelEntry::Id(_) => None,
            DshModelEntry::Detail(detail) => detail.input_modalities.as_deref(),
        }
    }

    fn reasoning_efforts(&self) -> Option<&serde_yaml::Value> {
        match self {
            DshModelEntry::Id(_) => None,
            DshModelEntry::Detail(detail) => detail.reasoning_efforts.as_ref(),
        }
    }
}

const DSH_OFFICIAL_PROVIDER_ID: &str = "deepseek-official";
const DSH_OFFICIAL_PROVIDER_NAME: &str = "DeepSeek";

/// 设置页「所有供应商」用的摘要。dsh 的官方 DeepSeek 不在 `llm-pi-ai` 里，
/// 但官方 UI 会单独列它；缓存命中时也要重读，所以 `pub(crate)`。
pub(crate) fn native_provider_summaries(def: &RuntimeAgentDef) -> Vec<NativeProviderSummary> {
    match def.native_providers {
        NativeProviderStrategy::None => Vec::new(),
        NativeProviderStrategy::DshSettings => {
            dsh_native_provider_summaries(read_dsh_settings().unwrap_or_default())
        }
    }
}

fn official_deepseek_summary(model_count: usize, is_default: bool) -> NativeProviderSummary {
    NativeProviderSummary {
        id: DSH_OFFICIAL_PROVIDER_ID.to_string(),
        name: DSH_OFFICIAL_PROVIDER_NAME.to_string(),
        base_url: None,
        api: None,
        model_count,
        is_default,
    }
}

fn dsh_native_provider_summaries(settings: DshSettings) -> Vec<NativeProviderSummary> {
    let selected = settings.selection();
    let default_provider = selected
        .and_then(|selection| selection.provider.as_deref())
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
        .unwrap_or(DSH_OFFICIAL_PROVIDER_ID)
        .to_owned();
    let deepseek_model_count = match settings
        .llm_deepseek
        .as_ref()
        .and_then(|section| section.models.as_ref())
    {
        Some(entries) => entries
            .iter()
            .filter(|model| model.parts().is_some())
            .count(),
        None => OFFICIAL_MODELS.len(),
    };
    let mut providers = vec![official_deepseek_summary(
        deepseek_model_count,
        default_provider == DSH_OFFICIAL_PROVIDER_ID,
    )];
    let mut extras: Vec<_> = settings
        .llm_pi_ai
        .map(|section| section.providers.into_iter().collect())
        .unwrap_or_default();
    extras.sort_by(|(a, _), (b, _)| a.cmp(b));
    providers.extend(extras.into_iter().map(|(id, config)| {
        NativeProviderSummary {
            is_default: default_provider == id.as_str(),
            name: config
                .display_name
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| id.clone()),
            base_url: config
                .base_url
                .map(|url| url.trim().to_string())
                .filter(|url| !url.is_empty()),
            api: config
                .api
                .map(|api| api.trim().to_string())
                .filter(|api| !api.is_empty()),
            model_count: config
                .models
                .iter()
                .filter(|model| model.parts().is_some())
                .count(),
            id,
        }
    }));
    providers
}

fn read_dsh_settings() -> Result<DshSettings, String> {
    let home = super::dsh_profile::dsh_home().ok_or("无法定位 DSH 配置目录")?;
    let entries = super::dsh_plugins::read_effective_settings(&home)?;
    serde_yaml::from_value(serde_yaml::Value::Mapping(entries))
        .map_err(|err| format!("解析 DSH 模型配置失败：{err}"))
}

impl DshSettings {
    fn selection(&self) -> Option<&DshDefaultModel> {
        self.agent_default_model
            .as_ref()
            .or(self.api_gateway.as_ref())
    }

    fn selected_model(&self) -> Option<String> {
        let selection = self.selection()?;
        let model = selection.model.as_deref()?.trim();
        if model.is_empty() {
            return None;
        }
        match selection.provider.as_deref().map(str::trim) {
            None | Some("" | DSH_OFFICIAL_PROVIDER_ID) => Some(model.to_owned()),
            Some(provider) => Some(format!("{provider}:{model}")),
        }
    }

    fn default_reasoning_for(&self, current_model: &str) -> Option<String> {
        let thinking_disabled = self
            .llm_deepseek
            .as_ref()
            .and_then(|section| section.thinking.as_deref())
            == Some("disabled");
        let native_model = self.selected_model();
        let selected_effort = self
            .selection()
            .filter(|_| {
                native_model
                    .as_ref()
                    .is_some_and(|model| model == current_model)
            })
            .and_then(|selection| selection.reasoning_effort.clone())
            .filter(|value| !value.trim().is_empty() && value != "default");
        selected_effort.or_else(|| {
            (!current_model.contains(':')).then(|| {
                self.llm_deepseek
                    .as_ref()
                    .and_then(|section| section.reasoning_effort.clone())
                    .unwrap_or_else(|| if thinking_disabled { "off" } else { "high" }.into())
            })
        })
    }
}

pub(crate) fn dsh_configured_selection() -> Result<(Option<String>, Option<String>), String> {
    let settings = read_dsh_settings()?;
    Ok((
        settings.selected_model(),
        settings
            .selection()
            .and_then(|value| value.reasoning_effort.clone()),
    ))
}

pub(crate) fn dsh_default_reasoning_for_model(current_model: &str) -> Option<String> {
    match read_dsh_settings() {
        Ok(settings) => settings.default_reasoning_for(current_model),
        Err(_) => (!current_model.contains(':')).then(|| "high".to_string()),
    }
}

const DSH_PI_EFFORT_ORDER: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn dsh_effort_option(id: &str) -> RuntimeModelOption {
    RuntimeModelOption {
        capabilities: None,
        id: id.to_string(),
        label: match id {
            "default" => "Default",
            "off" => "Off",
            "minimal" => "Minimal",
            "low" => "Low",
            "medium" => "Medium",
            "high" => "High",
            "xhigh" => "XHigh",
            "max" => "Max",
            other => other,
        }
        .to_string(),
        context_window_tokens: None,
    }
}

fn dsh_official_reasoning_options(thinking_disabled: bool) -> Vec<RuntimeModelOption> {
    let efforts: &[&str] = if thinking_disabled {
        &["default", "off"]
    } else {
        &["default", "off", "low", "high", "max"]
    };
    efforts.iter().copied().map(dsh_effort_option).collect()
}

fn dsh_reasoning_options_from_keys<'a>(
    keys: impl IntoIterator<Item = &'a str>,
) -> Vec<RuntimeModelOption> {
    let set: HashSet<&str> = keys
        .into_iter()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .collect();
    let mut options = vec![dsh_effort_option("default")];
    options.extend(
        DSH_PI_EFFORT_ORDER
            .iter()
            .copied()
            .filter(|id| set.contains(id))
            .map(dsh_effort_option),
    );
    if options.len() == 1 {
        Vec::new()
    } else {
        options
    }
}

fn dsh_reasoning_options_from_yaml(
    value: Option<&serde_yaml::Value>,
) -> Option<Vec<RuntimeModelOption>> {
    match value {
        None => None,
        Some(serde_yaml::Value::Bool(false)) => Some(Vec::new()),
        Some(serde_yaml::Value::Mapping(map)) => {
            let keys: Vec<&str> = map.keys().filter_map(serde_yaml::Value::as_str).collect();
            Some(dsh_reasoning_options_from_keys(keys))
        }
        _ => Some(Vec::new()),
    }
}

fn dsh_reasoning_options_from_json(
    value: Option<&serde_json::Value>,
) -> Option<Vec<RuntimeModelOption>> {
    match value {
        None => None,
        Some(serde_json::Value::Bool(false)) => Some(Vec::new()),
        Some(serde_json::Value::Object(map)) => Some(dsh_reasoning_options_from_keys(
            map.keys().map(String::as_str),
        )),
        _ => Some(Vec::new()),
    }
}

fn dsh_settings_models(settings: DshSettings) -> Result<ProbeModelsOutput, String> {
    let mut models = vec![default_model_option()];
    let mut seen = std::collections::HashSet::from(["default".to_string()]);
    let mut reasoning_by_model = HashMap::new();

    let thinking_disabled = settings
        .llm_deepseek
        .as_ref()
        .and_then(|section| section.thinking.as_deref())
        == Some("disabled");
    match settings
        .llm_deepseek
        .as_ref()
        .and_then(|section| section.models.as_ref())
    {
        Some(entries) => {
            for entry in entries {
                if let Some((id, name, window)) = entry.parts() {
                    push_dsh_model(
                        &mut models,
                        &mut seen,
                        id,
                        name,
                        window,
                        Some(
                            entry
                                .input_modalities()
                                .map(<[_]>::to_vec)
                                .unwrap_or_else(|| vec!["text".into()]),
                        ),
                    );
                    reasoning_by_model.insert(
                        id.to_string(),
                        dsh_official_reasoning_options(thinking_disabled),
                    );
                }
            }
        }
        None => {
            for &(id, name) in OFFICIAL_MODELS {
                let input = if id == DSH_DEFAULT_MODEL {
                    vec!["text".into(), "image".into()]
                } else {
                    vec!["text".into()]
                };
                push_dsh_model(
                    &mut models,
                    &mut seen,
                    id,
                    name,
                    Some(1_048_576),
                    Some(input),
                );
                reasoning_by_model.insert(
                    id.to_string(),
                    dsh_official_reasoning_options(thinking_disabled),
                );
            }
        }
    }

    let managed = crate::external_agents::overrides::agent_config("dsh").unwrap_or_default();
    if let Some(pi_ai) = settings.llm_pi_ai.as_ref() {
        let mut providers: Vec<_> = pi_ai.providers.iter().collect();
        providers.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (provider, config) in providers {
            if managed
                .providers
                .iter()
                .any(|item| !item.disabled && item.native_provider_id.trim() == provider)
            {
                continue;
            }
            let provider_label = config
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(provider);
            for entry in &config.models {
                let Some((id, name, window)) = entry.parts() else {
                    continue;
                };
                let wire_id = format!("{provider}:{id}");
                let label = format!("{name} ({provider_label})");
                push_dsh_model(
                    &mut models,
                    &mut seen,
                    &wire_id,
                    &label,
                    window,
                    entry.input_modalities().map(<[_]>::to_vec),
                );
                reasoning_by_model.insert(
                    wire_id,
                    dsh_reasoning_options_from_yaml(entry.reasoning_efforts()).unwrap_or_default(),
                );
            }
        }
    }

    for provider in managed.providers.iter().filter(|item| !item.disabled) {
        merge_kivio_dsh_provider(&mut models, &mut seen, &mut reasoning_by_model, provider)?;
    }

    let native_model = settings.selected_model();
    let current_model = super::overrides::selected_provider(&managed)
        .map(|provider| {
            format!(
                "{}:{}",
                provider.native_provider_id.trim(),
                provider.default_model.trim()
            )
        })
        .or_else(|| native_model.clone())
        .unwrap_or_else(|| DSH_DEFAULT_MODEL.into());
    // Account models come from DSH's signed-in catalog. Its configured selection
    // is available offline even when there is no local list of account models.
    if let Some(model) = current_model.strip_prefix("deepseek-account:") {
        push_dsh_model(
            &mut models,
            &mut seen,
            &current_model,
            &format!("{model} (DeepSeek Account)"),
            None,
            None,
        );
    }
    let current_reasoning = settings.default_reasoning_for(&current_model);
    // Conversations saved with Auto use the same input capabilities as the resolved model.
    models[0].capabilities = models
        .iter()
        .find(|model| model.id == current_model)
        .and_then(|model| model.capabilities.clone());

    Ok(probe_ok(
        models,
        Some(current_model),
        current_reasoning,
        Vec::new(),
        reasoning_by_model,
    ))
}

fn push_dsh_model(
    models: &mut Vec<RuntimeModelOption>,
    seen: &mut std::collections::HashSet<String>,
    id: &str,
    label: &str,
    context_window_tokens: Option<u32>,
    input: Option<Vec<String>>,
) {
    if !seen.insert(id.to_string()) {
        return;
    }
    models.push(RuntimeModelOption {
        capabilities: input.map(|kinds| super::types::ModelCapabilities {
            input_modalities: Some(kinds),
            ..Default::default()
        }),
        id: id.to_string(),
        label: label.to_string(),
        context_window_tokens,
    });
}

fn merge_kivio_dsh_provider(
    models: &mut Vec<RuntimeModelOption>,
    seen: &mut std::collections::HashSet<String>,
    reasoning_by_model: &mut HashMap<String, Vec<RuntimeModelOption>>,
    provider: &crate::settings::ExternalCliProvider,
) -> Result<(), String> {
    let route = provider.native_provider_id.trim();
    if route.is_empty() {
        return Err(format!("dsh 供应商 {} 缺少原生供应商 ID", provider.name));
    }
    let config: serde_json::Value = serde_json::from_str(&provider.config_json)
        .map_err(|err| format!("解析 dsh 供应商 {} 失败：{err}", provider.name))?;
    let display_name = config
        .get("displayName")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(provider.name.as_str());
    let entries = config
        .get("models")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| format!("dsh 供应商 {} 缺少模型列表", provider.name))?;
    for entry in entries {
        let Some(id) = entry
            .get("id")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let name = entry
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(id);
        let window = entry
            .get("contextWindow")
            .and_then(serde_json::Value::as_u64)
            .and_then(|value| u32::try_from(value).ok());
        let wire_id = format!("{route}:{id}");
        let label = format!("{name} ({display_name})");
        let input = entry
            .get("input")
            .and_then(serde_json::Value::as_array)
            .map(|kinds| {
                kinds
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
        push_dsh_model(models, seen, &wire_id, &label, window, input);
        if let Some(options) = dsh_reasoning_options_from_json(entry.get("reasoningEfforts")) {
            reasoning_by_model.insert(wire_id, options);
        } else {
            reasoning_by_model.entry(wire_id).or_default();
        }
    }
    Ok(())
}

/// 读 codex 当前配置：`~/.codex/config.toml` 顶层 `model` 与 `model_reasoning_effort`。手写扫描
/// 顶层 `key = "value"` 行（遇首个 `[section]` 即停），无 toml 依赖。缺文件/键 → None。
///
/// 选了第三方供应商时读的是那份私有 `CODEX_HOME` 里的 config.toml —— 子进程读哪份，这里就
/// 得读哪份，否则胶囊显示的当前模型是用户全局配置里的、和实际跑的对不上。
fn read_codex_current_config() -> (Option<String>, Option<String>) {
    let path =
        match crate::external_agents::provider_profile::provider_env("codex").get("CODEX_HOME") {
            Some(home) => std::path::PathBuf::from(home).join("config.toml"),
            None => {
                let Some(base) = directories::BaseDirs::new() else {
                    return (None, None);
                };
                base.home_dir().join(".codex").join("config.toml")
            }
        };
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_codex_config_toplevel(&text),
        Err(_) => (None, None),
    }
}

/// 从 config.toml 文本抽取顶层 `model` / `model_reasoning_effort`。只认第一个 `[section]` 之前的
/// 顶层键，避免误取某个 profile/section 下的同名键。
fn parse_codex_config_toplevel(text: &str) -> (Option<String>, Option<String>) {
    let mut model = None;
    let mut reasoning = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            break; // 进入 section 表头，顶层键区结束
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "model" if model.is_none() => model = unquote_toml_scalar(value),
            "model_reasoning_effort" if reasoning.is_none() => {
                reasoning = unquote_toml_scalar(value)
            }
            _ => {}
        }
    }
    (model, reasoning)
}

/// 解析一个 TOML 标量右值：去引号（`"..."` / `'...'`），或裸值截到行内 `#` 注释。空 → None。
fn unquote_toml_scalar(value: &str) -> Option<String> {
    let v = value.trim();
    let out = if let Some(rest) = v.strip_prefix('"') {
        rest.split('"').next().unwrap_or("")
    } else if let Some(rest) = v.strip_prefix('\'') {
        rest.split('\'').next().unwrap_or("")
    } else {
        v.split('#').next().unwrap_or("").trim()
    };
    let out = out.trim();
    if out.is_empty() {
        None
    } else {
        Some(out.to_string())
    }
}

/// 读 pi settings.json 的当前模型与默认思考档。缺文件/键 → None。
pub(crate) fn read_pi_current_config() -> (Option<String>, Option<String>) {
    let Some(agent_dir) = super::provider_profile::pi_agent_dir() else {
        return (None, None);
    };
    let path = agent_dir.join("settings.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_pi_config(&text),
        Err(_) => (None, None),
    }
}

/// 从 pi settings.json 抽取 `(当前模型 id, 默认思考档)`。思考档只认 off..max，杂值丢弃。
fn parse_pi_config(text: &str) -> (Option<String>, Option<String>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return (None, None);
    };
    let str_field = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let model = str_field("defaultModel").and_then(|model| match str_field("defaultProvider") {
        Some(provider) => Some(format!("{provider}/{model}")),
        None if model.contains('/') => Some(model.to_string()),
        None => None,
    });
    let reasoning = str_field("defaultThinkingLevel")
        .map(str::to_lowercase)
        .filter(|level| {
            matches!(
                level.as_str(),
                "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
            )
        });
    (model, reasoning)
}

/// 读 kimi 当前配置：`~/.kimi-code/config.toml`。ACP 探测无 currentModelId 时降级用此。
/// 缺文件/键 → None。
fn read_kimi_current_config() -> (Option<String>, Option<String>) {
    let Some(base) = directories::BaseDirs::new() else {
        return (None, None);
    };
    let path = base.home_dir().join(".kimi-code").join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_kimi_config(&text),
        Err(_) => (None, None),
    }
}

/// 从 kimi config.toml 文本抽取 `(default_model, thinking_effort)`。`default_model` 取顶层键；
/// `thinking_effort` 取 `[thinking]` section 内 `effort`，且仅当同 section `enabled = true` 时给出。
/// 手写 section-aware 扫描（无 toml 依赖）——codex 顶层扫描器遇 section 即停，无法读进 section。
fn parse_kimi_config(text: &str) -> (Option<String>, Option<String>) {
    let mut default_model = None;
    let mut section: Option<String> = None; // None = 顶层
    let mut thinking_enabled = false;
    let mut thinking_effort: Option<String> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            section = Some(rest.split(']').next().unwrap_or("").trim().to_string());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        match section.as_deref() {
            None if key == "default_model" && default_model.is_none() => {
                default_model = unquote_toml_scalar(value);
            }
            Some("thinking") => match key {
                "enabled" => {
                    thinking_enabled = unquote_toml_scalar(value).as_deref() == Some("true")
                }
                "effort" if thinking_effort.is_none() => {
                    thinking_effort = unquote_toml_scalar(value)
                }
                _ => {}
            },
            _ => {}
        }
    }
    let reasoning = if thinking_enabled {
        thinking_effort
    } else {
        None
    };
    (default_model, reasoning)
}

/// 解析 kimi config 里每个模型的 `support_efforts` / `default_effort`。
/// always_thinking 模型（K2.7）没有 support_efforts → 不进 map → 前端不显示 effort 胶囊。
/// K3 有 `support_efforts = ["low","high","max"]` → 按模型给出真实档位。
fn parse_kimi_model_efforts(
    text: &str,
) -> std::collections::HashMap<String, (Vec<RuntimeModelOption>, Option<String>)> {
    let mut out: std::collections::HashMap<String, (Vec<RuntimeModelOption>, Option<String>)> =
        std::collections::HashMap::new();
    let mut section: Option<String> = None;
    let mut efforts: Vec<String> = Vec::new();
    let mut default_effort: Option<String> = None;

    let flush = |section: &Option<String>,
                 efforts: &mut Vec<String>,
                 default_effort: &mut Option<String>,
                 out: &mut std::collections::HashMap<
        String,
        (Vec<RuntimeModelOption>, Option<String>),
    >| {
        let Some(sec) = section.as_deref() else {
            return;
        };
        // [models."kimi-code/k3"] 或 [models.kimi-code/k3]
        let Some(model_id) = sec
            .strip_prefix("models.")
            .map(|s| s.trim().trim_matches('"').to_string())
        else {
            return;
        };
        if efforts.is_empty() {
            // always_thinking 模型（K2.7 Coding）在 config 里就没有 support_efforts —— 这不是
            // 「没读到」，是「明确没有档位」。必须落一个空条目：前端 activeReasoningOptions 靠
            // **键是否存在**区分二者，键缺失会退回 agent 级列表，把 K3 的 low/high/max 显示
            // 在 K2.7 上（用户实测到的就是这个）。
            *default_effort = None;
            out.insert(model_id, (Vec::new(), None));
            return;
        }
        let opts: Vec<RuntimeModelOption> = efforts
            .iter()
            .map(|id| {
                let label = match id.as_str() {
                    "low" => "Low",
                    "medium" | "med" => "Medium",
                    "high" => "High",
                    "max" | "xhigh" => "Max",
                    other => other,
                };
                RuntimeModelOption {
                    capabilities: None,
                    id: id.clone(),
                    label: label.to_string(),
                    context_window_tokens: None,
                }
            })
            .collect();
        out.insert(model_id, (opts, default_effort.take()));
        efforts.clear();
    };

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            flush(&section, &mut efforts, &mut default_effort, &mut out);
            section = Some(rest.split(']').next().unwrap_or("").trim().to_string());
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !section.as_deref().is_some_and(|s| s.starts_with("models.")) {
            continue;
        }
        match key {
            "support_efforts" => {
                // support_efforts = [ "low", "high", "max" ]
                let body = value.trim().trim_start_matches('[').trim_end_matches(']');
                for part in body.split(',') {
                    if let Some(id) = unquote_toml_scalar(part) {
                        if !id.is_empty() {
                            efforts.push(id);
                        }
                    }
                }
            }
            "default_effort" if default_effort.is_none() => {
                default_effort = unquote_toml_scalar(value);
            }
            _ => {}
        }
    }
    flush(&section, &mut efforts, &mut default_effort, &mut out);
    out
}

fn read_kimi_model_efforts(
) -> std::collections::HashMap<String, (Vec<RuntimeModelOption>, Option<String>)> {
    let Some(base) = directories::BaseDirs::new() else {
        return std::collections::HashMap::new();
    };
    let path = base.home_dir().join(".kimi-code").join("config.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_kimi_model_efforts(&text),
        Err(_) => std::collections::HashMap::new(),
    }
}

pub async fn detect_single_agent(def: &RuntimeAgentDef, cwd: &Path) -> DetectedAgent {
    let path = super::spawn::resolve_binary(def).await;
    let available = path.is_some();
    let version = if available {
        probe_version(def, path.as_deref()).await.ok().flatten()
    } else {
        None
    };
    let auth_status = if available {
        probe_auth(def, path.as_deref()).await.ok().flatten()
    } else {
        Some("unavailable".to_string())
    };
    let models = if available {
        probe_models(def, path.as_deref(), cwd)
            .await
            .map(|probe| probe.models)
            .unwrap_or_else(|_| fallback_models_from_pairs(def.fallback_models))
    } else {
        fallback_models_from_pairs(def.fallback_models)
    };

    DetectedAgent {
        id: def.id.to_string(),
        name: def.name.to_string(),
        available,
        path: path.map(|p| p.to_string_lossy().into_owned()),
        version,
        models,
        reasoning_options: reasoning_options_from_pairs(def.reasoning_options),
        sandbox_options: sandbox_options_for(def),
        auth_status,
        native_providers: native_provider_summaries(def),
        disabled: false,
        capabilities: def.capabilities(),
    }
}

/// Materialize the sandbox capability declared by an agent definition for the frontend picker.
/// Detection deliberately performs no agent-id branching; capability ownership stays with defs.
pub fn sandbox_options_for(def: &RuntimeAgentDef) -> Vec<RuntimeModelOption> {
    def.sandbox_options
        .iter()
        .map(|(id, label)| RuntimeModelOption {
            capabilities: None,
            id: (*id).to_string(),
            label: (*label).to_string(),
            context_window_tokens: None,
        })
        .collect()
}

async fn probe_version(
    def: &RuntimeAgentDef,
    path: Option<&Path>,
) -> Result<Option<String>, CliSpawnInterrupted> {
    let Some(bin) = path else { return Ok(None) };
    let output = super::spawn::agent_probe_command(def, bin)
        .args(def.version_args)
        .no_console_window()
        .group_output()
        .await;
    match output {
        Ok(output) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_string)),
        Err(err) => CliSpawnInterrupted::from_io(&err).map_or(Ok(None), Err),
        Ok(_) => Ok(None),
    }
}

async fn probe_auth(
    def: &RuntimeAgentDef,
    path: Option<&Path>,
) -> Result<Option<String>, CliSpawnInterrupted> {
    let (Some(args), Some(bin)) = (def.auth_probe_args, path) else {
        return Ok(None);
    };
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        super::spawn::agent_probe_command(def, bin)
            .args(args)
            .no_console_window()
            .group_output(),
    )
    .await;
    match output {
        Ok(Ok(output)) => Ok(Some(if output.status.success() {
            "ok".to_string()
        } else {
            "auth_required".to_string()
        })),
        Ok(Err(err)) => CliSpawnInterrupted::from_io(&err).map_or(Ok(None), Err),
        Err(_) => Ok(None),
    }
}

/// 探测模型列表 + CLI 当前配置。
///
/// `current_*` 仅 ACP / claude 路径能从探测本身给出；codex 由上层从 config.toml 补齐。
/// `reasoning_options` / `reasoning_by_model`：CLI 自报档位（codex model/list、kimi ACP）；
/// 空 = 回落 `def.reasoning_options` 静态表。
struct ProbeModelsOutput {
    models: Vec<RuntimeModelOption>,
    current_model: Option<String>,
    current_reasoning: Option<String>,
    reasoning_options: Vec<RuntimeModelOption>,
    reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>>,
}

fn probe_ok(
    models: Vec<RuntimeModelOption>,
    current_model: Option<String>,
    current_reasoning: Option<String>,
    reasoning_options: Vec<RuntimeModelOption>,
    reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>>,
) -> ProbeModelsOutput {
    ProbeModelsOutput {
        models,
        current_model,
        current_reasoning,
        reasoning_options,
        reasoning_by_model,
    }
}

async fn probe_models(
    def: &RuntimeAgentDef,
    path: Option<&std::path::Path>,
    cwd: &Path,
) -> Result<ProbeModelsOutput, String> {
    let bin = path.ok_or_else(|| "CLI 可执行文件未定位".to_string())?;

    if matches!(def.model_probe, Some(ModelProbeStrategy::DshSettings)) {
        return dsh_settings_models(read_dsh_settings()?);
    }

    // OpenCode's native command is the source of truth for merged global/project JSONC config.
    // Older versions without `models` fall through to ACP, then the static definition fallback.
    if matches!(def.model_probe, Some(ModelProbeStrategy::OpenCodeThenAcp)) {
        let timeout_secs = def.list_models_timeout_secs.unwrap_or(15);
        if let Some(probe) = probe_opencode_models(def, bin, cwd, timeout_secs).await {
            return Ok(probe);
        }
    }

    // Report failed discovery so a temporary outage cannot replace the last successful catalog.
    if matches!(def.model_probe, Some(ModelProbeStrategy::CodexAppServer)) {
        let timeout_secs = def.list_models_timeout_secs.unwrap_or(20);
        let (config_model, _) = read_codex_current_config();
        let runtime = if let Some(probe) = detect_codex_models(bin, cwd, timeout_secs).await {
            Some(probe)
        } else {
            probe_codex_debug_models(def, bin, cwd, timeout_secs).await
        };
        let base = runtime.ok_or_else(|| {
            "Codex 模型探测失败（model/list 与 debug models 均未返回模型）".to_string()
        })?;
        let merged = merge_codex_model_catalog(base, config_model.as_deref());
        return Ok(probe_ok(
            merged.models,
            None,
            None,
            merged.reasoning_options,
            merged.reasoning_by_model,
        ));
    }

    if matches!(def.model_probe, Some(ModelProbeStrategy::AntigravityAcp)) {
        let args: Vec<&str> = def
            .model_probe_args
            .ok_or_else(|| "缺少 ACP 模型探测参数".to_string())?
            .iter()
            .copied()
            .collect();
        let timeout_secs = def.list_models_timeout_secs.unwrap_or(60);
        return detect_antigravity_acp_models(def, bin, &args, timeout_secs)
            .await
            .map(|probe| {
                probe_ok(
                    probe.models,
                    probe.current_model,
                    probe.current_reasoning,
                    probe.reasoning_options,
                    probe.reasoning_by_model,
                )
            })
            .ok_or_else(|| "ACP 模型探测未返回模型（可能未登录或握手失败）".to_string());
    }

    if matches!(
        def.model_probe,
        Some(ModelProbeStrategy::Acp | ModelProbeStrategy::OpenCodeThenAcp)
    ) {
        let args: Vec<&str> = def
            .model_probe_args
            .ok_or_else(|| "缺少 ACP 模型探测参数".to_string())?
            .iter()
            .copied()
            .collect();
        let timeout_secs = def.list_models_timeout_secs.unwrap_or(15);
        return detect_acp_models(bin, &args, cwd, timeout_secs)
            .await
            .map(|probe| {
                probe_ok(
                    probe.models,
                    probe.current_model,
                    probe.current_reasoning,
                    probe.reasoning_options,
                    probe.reasoning_by_model,
                )
            })
            .ok_or_else(|| "ACP 模型探测未返回模型（可能未登录或握手失败）".to_string());
    }

    if def.model_probe == Some(ModelProbeStrategy::ClaudeInit) {
        let timeout_secs = def.list_models_timeout_secs.unwrap_or(25);
        return match tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            detect_claude_models(bin, cwd),
        )
        .await
        {
            Ok(Some((models, current_model))) => Ok(probe_ok(
                models,
                current_model,
                None,
                Vec::new(),
                HashMap::new(),
            )),
            Ok(None) => Err("Claude 初始化未上报模型".to_string()),
            Err(_) => Err(format!("Claude 模型探测超时（{timeout_secs}s）")),
        };
    }

    if matches!(def.model_probe, Some(ModelProbeStrategy::PiRpc)) {
        if let Some(probe) = crate::external_agents::session::pi_rpc::detect_pi_models(
            bin,
            cwd,
            def.list_models_timeout_secs.unwrap_or(20),
        )
        .await
        {
            return Ok(probe_ok(
                probe.models,
                probe.current_model,
                probe.current_reasoning,
                Vec::new(),
                probe.reasoning_by_model,
            ));
        }
    }
    let args = def
        .list_models_args
        .ok_or_else(|| "该 CLI 未配置列模型命令".to_string())?;
    let timeout_secs = def.list_models_timeout_secs.unwrap_or(5);
    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        crate::external_agents::spawn::agent_probe_command(def, bin)
            .args(args)
            .current_dir(cwd)
            .no_console_window()
            .kill_on_drop(true)
            .group_output(),
    )
    .await
    .map_err(|_| format!("列模型命令超时（{timeout_secs}s）"))?
    .map_err(|e| format!("列模型命令启动失败：{e}"))?;

    // Pi prints its model table to stdout (the `models_from_stderr` name is historical — older
    // builds used stderr). Prefer whichever stream actually has content, then parse the table.
    if def.models_from_stderr {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let text = if !stdout.trim().is_empty() {
            stdout
        } else {
            stderr
        };
        return parse_pi_models(text.as_ref())
            .map(|models| {
                // `thinking no` 的模型给空档位表 → 前端隐藏 effort 胶囊（pi 对无思考
                // 模型的 get_available_thinking_levels 也只回 ["off"]，给档位是骗人）。
                // RPC 不可用时保留旧表格路径；`thinking yes` 只能回落静态档位。
                let reasoning_by_model: HashMap<String, Vec<RuntimeModelOption>> =
                    crate::external_agents::session::pi_rpc::parse_pi_model_thinking(text.as_ref())
                        .into_iter()
                        .filter(|(_, supported)| !supported)
                        .map(|(id, _)| (id, Vec::new()))
                        .collect();
                probe_ok(models, None, None, Vec::new(), reasoning_by_model)
            })
            .ok_or_else(|| "未从 pi 输出解析出模型".to_string());
    }

    if !output.status.success() {
        return Err(format!(
            "列模型命令退出码非零：{}",
            output.status.code().unwrap_or(-1)
        ));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_models_list(text.as_ref())
        .map(|models| probe_ok(models, None, None, Vec::new(), HashMap::new()))
        .ok_or_else(|| "未从列模型输出解析出模型".to_string())
}

/// Secondary Codex catalog path: `codex debug models` JSON on stdout.
/// Shape differs from `model/list` (`slug` / `supported_reasoning_levels` / `context_window`),
/// so we normalize into the same `CodexModelsProbe` used by the app-server path.
async fn probe_codex_debug_models(
    def: &RuntimeAgentDef,
    bin: &Path,
    cwd: &Path,
    timeout_secs: u64,
) -> Option<crate::external_agents::session::codex_app_server::CodexModelsProbe> {
    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        crate::external_agents::spawn::agent_probe_command(def, bin)
            .args(["debug", "models"])
            .current_dir(cwd)
            .no_console_window()
            .group_output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    parse_codex_debug_models_json(text.as_ref())
}

/// Normalize `codex debug models` JSON into the model/list-shaped probe result.
fn parse_codex_debug_models_json(
    stdout: &str,
) -> Option<crate::external_agents::session::codex_app_server::CodexModelsProbe> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed.to_lowercase().contains("no models available") {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(trimmed).ok()?;
    // debug models: `{ "models": [ { "slug", "display_name", "context_window",
    //   "supported_reasoning_levels": [{ "effort", "description" }], ... } ] }`
    // Reuse model/list parser by mapping fields into its accepted aliases.
    let models = value.get("models").and_then(|v| v.as_array())?;
    let mapped: Vec<serde_json::Value> = models
        .iter()
        .map(|entry| {
            let mut obj = serde_json::Map::new();
            let hidden = entry.get("visibility").and_then(|v| v.as_str()) == Some("hide")
                || entry.get("hidden").and_then(|v| v.as_bool()) == Some(true);
            obj.insert("hidden".into(), hidden.into());
            if let Some(default) = entry.get("isDefault").or_else(|| entry.get("is_default")) {
                obj.insert("isDefault".into(), default.clone());
            }
            if let Some(id) = entry.get("slug").or_else(|| entry.get("id")).cloned() {
                obj.insert("id".into(), id.clone());
                obj.insert("model".into(), id);
            }
            if let Some(name) = entry
                .get("display_name")
                .or_else(|| entry.get("displayName"))
                .cloned()
            {
                obj.insert("displayName".into(), name);
            }
            if let Some(desc) = entry.get("description").cloned() {
                obj.insert("description".into(), desc);
            }
            if let Some(cw) = entry
                .get("context_window")
                .or_else(|| entry.get("contextWindow"))
                .cloned()
            {
                obj.insert("context_window".into(), cw);
            }
            if let Some(levels) = entry
                .get("supported_reasoning_levels")
                .or_else(|| entry.get("supportedReasoningEfforts"))
                .cloned()
            {
                // Normalize effort key so parse_codex_reasoning_efforts accepts it.
                if let Some(arr) = levels.as_array() {
                    let norm: Vec<serde_json::Value> = arr
                        .iter()
                        .map(|level| {
                            let mut m = serde_json::Map::new();
                            if let Some(effort) = level
                                .get("effort")
                                .or_else(|| level.get("reasoningEffort"))
                                .or_else(|| level.get("reasoning_effort"))
                                .cloned()
                            {
                                m.insert("reasoningEffort".into(), effort);
                            }
                            if let Some(d) = level.get("description").cloned() {
                                m.insert("description".into(), d);
                            }
                            serde_json::Value::Object(m)
                        })
                        .collect();
                    obj.insert(
                        "supportedReasoningEfforts".into(),
                        serde_json::Value::Array(norm),
                    );
                }
            }
            if let Some(def) = entry
                .get("default_reasoning_level")
                .or_else(|| entry.get("defaultReasoningEffort"))
                .cloned()
            {
                obj.insert("defaultReasoningEffort".into(), def);
            }
            serde_json::Value::Object(obj)
        })
        .collect();
    parse_codex_model_list_result(&serde_json::json!({ "data": mapped }))
}

async fn probe_opencode_models(
    def: &RuntimeAgentDef,
    bin: &Path,
    cwd: &Path,
    timeout_secs: u64,
) -> Option<ProbeModelsOutput> {
    // OpenCode 2 exposes the merged catalog, including per-model variants, through its CLI API.
    let directory = format!(
        "location[directory]={}",
        super::wsl::path_for_cli(bin, cwd).display()
    );
    let catalog = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        crate::external_agents::spawn::agent_probe_command(def, bin)
            .args(["api", "model.list", "--param", &directory])
            .current_dir(cwd)
            .no_console_window()
            .group_output(),
    )
    .await;
    if let Ok(Ok(output)) = catalog {
        if output.status.success() {
            if let Some(probe) = parse_opencode_catalog(&String::from_utf8_lossy(&output.stdout)) {
                return Some(probe);
            }
        }
    }

    // Older CLIs retain their model list; never invent effort levels from model names.
    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        crate::external_agents::spawn::agent_probe_command(def, bin)
            .arg("models")
            .current_dir(cwd)
            .no_console_window()
            .group_output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    parse_opencode_models(String::from_utf8_lossy(&output.stdout).as_ref())
        .map(|models| probe_ok(models, None, None, Vec::new(), HashMap::new()))
}

fn parse_opencode_catalog(stdout: &str) -> Option<ProbeModelsOutput> {
    #[derive(Deserialize)]
    struct Variant {
        id: String,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
        #[serde(rename = "providerID")]
        provider_id: String,
        name: Option<String>,
        limit: Option<serde_json::Value>,
        variants: Vec<Variant>,
    }
    #[derive(Deserialize)]
    struct Catalog {
        data: Vec<Model>,
    }
    let catalog: Catalog = serde_json::from_str(stdout).ok()?;
    let mut models = vec![default_model_option()];
    let mut reasoning_by_model = HashMap::new();
    for model in catalog.data {
        if model.id.trim().is_empty() || model.provider_id.trim().is_empty() {
            continue;
        }
        let id = format!("{}/{}", model.provider_id, model.id);
        if reasoning_by_model.contains_key(&id) {
            continue;
        }
        let mut seen = HashSet::new();
        let mut options: Vec<_> = model
            .variants
            .into_iter()
            .filter(|variant| {
                !variant.id.trim().is_empty()
                    && variant.id != "default"
                    && seen.insert(variant.id.clone())
            })
            .map(|variant| RuntimeModelOption {
                label: variant.id.clone(),
                id: variant.id,
                capabilities: None,
                context_window_tokens: None,
            })
            .collect();
        if !options.is_empty() {
            options.insert(0, default_model_option());
        }
        reasoning_by_model.insert(id.clone(), options);
        models.push(RuntimeModelOption {
            label: model
                .name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(&id)
                .to_owned(),
            id,
            capabilities: None,
            context_window_tokens: model.limit.and_then(|limit| {
                ["context", "input"].into_iter().find_map(|key| {
                    u32::try_from(limit.get(key)?.as_u64()?)
                        .ok()
                        .filter(|size| *size > 0)
                })
            }),
        });
    }
    (models.len() > 1).then(|| probe_ok(models, None, None, Vec::new(), reasoning_by_model))
}

fn parse_opencode_models(stdout: &str) -> Option<Vec<RuntimeModelOption>> {
    let mut out = vec![default_model_option()];
    let mut seen = std::collections::HashSet::from(["default".to_string()]);
    for line in stdout.lines() {
        let id = line.trim();
        if id.is_empty() || id.chars().any(char::is_whitespace) {
            continue;
        }
        let Some((provider, model)) = id.split_once('/') else {
            continue;
        };
        if provider.is_empty() || model.is_empty() || !seen.insert(id.to_string()) {
            continue;
        }
        out.push(RuntimeModelOption {
            capabilities: None,
            id: id.to_string(),
            label: id.to_string(),
            context_window_tokens: None,
        });
    }
    (out.len() > 1).then_some(out)
}

fn parse_models_list(stdout: &str) -> Option<Vec<RuntimeModelOption>> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() || trimmed.to_lowercase().contains("no models available") {
        return None;
    }
    let mut out = vec![default_model_option()];
    // Antigravity's `models` command is a tab-separated catalog preceded by progress lines.
    let mut seen = HashSet::new();
    for line in trimmed.lines() {
        let Some((id, label)) = line.split_once('\t') else {
            continue;
        };
        let (id, label) = (id.trim(), label.trim());
        if id.is_empty()
            || label.is_empty()
            || id.chars().any(char::is_whitespace)
            || !seen.insert(id.to_string())
        {
            continue;
        }
        out.push(RuntimeModelOption {
            capabilities: None,
            id: id.into(),
            label: label.into(),
            context_window_tokens: None,
        });
    }
    if out.len() > 1 {
        Some(out)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_agents::registry::AGENT_DEFS;

    #[tokio::test]
    async fn availability_scan_retains_only_observed_status_during_cli_maintenance() {
        use crate::external_agents::session::live::runtime_resources;

        const TEST: &str = "external_agents::detection::tests::availability_scan_retains_only_observed_status_during_cli_maintenance";
        const FIXTURE_DIR: &str = "KIVIO_AVAILABILITY_SCAN_FIXTURE_DIR";
        let Some(root) = std::env::var_os(FIXTURE_DIR) else {
            let dir = tempfile::tempdir().unwrap();
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", TEST, "--nocapture"])
                .env(FIXTURE_DIR, dir.path())
                .output()
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let root = std::path::PathBuf::from(root);
        let binary = root.join("main-cli.cmd");
        let other = root.join("other-cli.cmd");
        let mut agents = [AGENT_DEFS[0].clone(), AGENT_DEFS[1].clone()];
        let mut settings = crate::settings::Settings::default();
        for (def, path) in agents.iter_mut().zip([&binary, &other]) {
            def.auth_probe_args = Some(&["auth-fixture"]);
            settings
                .chat
                .external_cli_agents
                .entry(def.id.into())
                .or_default()
                .path = path.to_string_lossy().into_owned();
        }
        super::super::overrides::sync_from_settings(&settings);

        let write_cli = |path: &Path, version: &str, auth_exit: u8| {
            #[cfg(windows)]
            std::fs::write(
                path,
                format!("@echo off\r\nif \"%~1\"==\"auth-fixture\" exit /b {auth_exit}\r\necho {version}\r\n"),
            ).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;

                std::fs::write(
                    path,
                    format!("#!/bin/sh\nif [ \"$1\" = auth-fixture ]; then exit {auth_exit}; fi\necho {version}\n"),
                ).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        };

        write_cli(&other, "other 1.0.0", 0);
        let keys = runtime_resources(Some(agents[0].id), &binary);
        let maintenance = ResourceLease::acquire(keys, true).unwrap();
        let pending_first_install = scan_availability(&agents, &[]).await;
        assert!(!pending_first_install.complete);
        assert_eq!(pending_first_install.agents.len(), 1);
        assert_eq!(pending_first_install.agents[0].id, agents[1].id);
        drop(maintenance);

        write_cli(&binary, "fixture 1.0.0", 1);
        let stable = scan_availability(&agents, &[]).await;
        assert!(stable.complete);
        assert!(stable.agents[0].available);
        assert_eq!(stable.agents[0].path.as_deref(), binary.to_str());
        assert_eq!(stable.agents[0].version.as_deref(), Some("fixture 1.0.0"));
        assert_eq!(
            stable.agents[0].auth_status.as_deref(),
            Some("auth_required")
        );

        let maintenance = ResourceLease::acquire(runtime_resources(None, &binary), true).unwrap();
        write_cli(&other, "other 20.0.0", 0);
        let interrupted = scan_availability(&agents, &stable.agents).await;
        assert!(!interrupted.complete);
        assert!(interrupted.agents[0].available);
        assert_eq!(interrupted.agents[0].path, stable.agents[0].path);
        assert_eq!(interrupted.agents[0].version, stable.agents[0].version);
        assert_eq!(
            interrupted.agents[0].auth_status,
            stable.agents[0].auth_status
        );
        assert_eq!(
            interrupted.agents[1].version.as_deref(),
            Some("other 20.0.0")
        );
        write_cli(&binary, "fixture 2.0.0", 0);
        drop(maintenance);

        let refreshed = scan_availability(&agents, &stable.agents).await;
        assert!(refreshed.complete);
        assert_eq!(
            refreshed.agents[0].version.as_deref(),
            Some("fixture 2.0.0")
        );
        assert_eq!(refreshed.agents[0].auth_status.as_deref(), Some("ok"));

        let broken = root.join("broken-cli.exe");
        std::fs::write(&broken, "invalid executable").unwrap();
        settings
            .chat
            .external_cli_agents
            .get_mut(agents[0].id)
            .unwrap()
            .path = broken.to_string_lossy().into_owned();
        super::super::overrides::sync_from_settings(&settings);
        let broken = scan_availability(&agents, &refreshed.agents).await;
        assert!(broken.complete);
        assert!(!broken.agents[0].available);
        assert_eq!(broken.agents[0].auth_status.as_deref(), Some("unavailable"));
    }

    #[tokio::test]
    async fn codex_failed_discovery_is_not_a_successful_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let missing_binary = dir.path().join("missing-codex.exe");
        let def = crate::external_agents::registry::get_agent_def("codex").unwrap();
        assert!(probe_models(def, Some(&missing_binary), dir.path())
            .await
            .is_err());
    }

    #[test]
    fn sandbox_picker_options_are_materialized_from_registered_capabilities() {
        for def in AGENT_DEFS {
            let actual = sandbox_options_for(def);
            let actual_pairs: Vec<_> = actual
                .iter()
                .map(|option| (option.id.as_str(), option.label.as_str()))
                .collect();
            assert_eq!(
                actual_pairs.as_slice(),
                def.sandbox_options,
                "sandbox picker options for {}",
                def.id
            );
            assert!(
                actual
                    .iter()
                    .all(|option| option.context_window_tokens.is_none()),
                "sandbox options must not acquire model metadata"
            );
        }
    }

    #[test]
    fn antigravity_models_parse_tab_separated_catalog_not_log_lines() {
        let models = parse_models_list("Fetching available models...\nmy-model\tMy Model\nmy-model\tDuplicate\nother\tOther Model\n").unwrap();
        assert_eq!(models.len(), 3);
        assert_eq!(models[1].id, "my-model");
        assert_eq!(models[1].label, "My Model");
        assert!(parse_models_list("Authentication required").is_none());
    }

    #[tokio::test]
    #[ignore = "requires live agy CLI on PATH"]
    async fn live_antigravity_models_separate_base_models_and_efforts() {
        use crate::external_agents::registry::get_agent_def;
        let def = get_agent_def("antigravity").expect("antigravity def");
        let result = detect_agent_models(def, &std::env::temp_dir()).await;
        assert_eq!(
            result.source,
            ModelSource::Probed,
            "probe error: {:?}",
            result.probe_error
        );
        for m in &result.models {
            let efforts: Vec<&str> = result
                .reasoning_by_model
                .get(&m.id)
                .map(|opts| opts.iter().map(|o| o.id.as_str()).collect())
                .unwrap_or_default();
            eprintln!("  {} -> {} (efforts: {:?})", m.id, m.label, efforts);
        }
        assert!(
            result.models.iter().any(|m| m.id != "default"),
            "expected probed Antigravity models"
        );
        assert!(
            !result.reasoning_by_model.is_empty(),
            "expected per-model thinking levels"
        );
    }

    #[tokio::test]
    #[ignore = "requires live pi CLI on PATH"]
    async fn live_pi_models_from_config_not_fallback() {
        use crate::external_agents::registry::get_agent_def;
        let def = get_agent_def("pi").expect("pi def");
        let detected = detect_single_agent(def, &std::env::temp_dir()).await;
        assert!(detected.available, "pi should be on PATH");
        for m in &detected.models {
            eprintln!("  {} -> {}", m.id, m.label);
        }
        // Real discovered models, not the bogus generic fallback.
        assert!(
            detected.models.iter().any(|m| m.id.contains('/')
                && !m.id.starts_with("anthropic/")
                && !m.id.starts_with("openai/")),
            "expected user-configured pi models, got: {:?}",
            detected.models.iter().map(|m| &m.id).collect::<Vec<_>>()
        );
    }

    #[test]
    fn parse_codex_debug_models_json_normalizes_to_catalog() {
        let probe = parse_codex_debug_models_json(
            r#"{
              "models": [
                {
                  "slug": "gpt-5.5",
                  "display_name": "GPT-5.5",
                  "context_window": 272000,
                  "default_reasoning_level": "medium",
                  "supported_reasoning_levels": [
                    {"effort": "low", "description": "Fast"},
                    {"effort": "medium", "description": "Balanced"},
                    {"effort": "high", "description": "Deep"}
                  ]
                },
                {"slug": "o3"},
                {"slug": "gpt-6-astra", "visibility": "hide", "isDefault": true}
              ]
            }"#,
        )
        .unwrap();
        assert!(probe.models.iter().any(|m| m.id == "gpt-5.5"));
        assert!(probe.models.iter().any(|m| m.id == "o3"));
        assert!(!probe.models.iter().any(|m| m.id == "gpt-6-astra"));
        let sol = probe.models.iter().find(|m| m.id == "gpt-5.5").unwrap();
        assert_eq!(sol.context_window_tokens, Some(272000));
        assert_eq!(sol.label, "GPT-5.5");
        assert_eq!(probe.models[0].id, "default");
        assert_eq!(probe.models[0].context_window_tokens, Some(272000));
        // per-model efforts from supported_reasoning_levels
        let efforts = probe.reasoning_by_model.get("gpt-5.5").unwrap();
        assert!(efforts.iter().any(|e| e.id == "low"));
        assert!(efforts.iter().any(|e| e.id == "high"));
        assert!(probe.reasoning_options.iter().any(|e| e.id == "medium"));
    }

    #[test]
    fn opencode_catalog_preserves_model_specific_variants() {
        let probe = parse_opencode_catalog(r#"{"data":[
            {"providerID":"custom","id":"deep/model","variants":[{"id":"low"},{"id":"high"},{"id":"custom-budget"},{"id":"high"},{"id":""}]},
            {"providerID":"other","id":"deep/model","name":"Deep Model","limit":{"input":123456,"context":200000},"variants":[{"id":"max"}]},
            {"providerID":"custom","id":"plain","limit":{"context":64000},"variants":[]},
            {"providerID":"custom","id":"deep/model","variants":[]}
        ]}"#).unwrap();
        assert_eq!(probe.models.len(), 4);
        let model = probe
            .models
            .iter()
            .find(|model| model.id == "other/deep/model")
            .unwrap();
        assert_eq!(model.label, "Deep Model");
        assert_eq!(model.context_window_tokens, Some(200000));
        let plain = probe
            .models
            .iter()
            .find(|model| model.id == "custom/plain")
            .unwrap();
        assert_eq!(plain.context_window_tokens, Some(64000));
        let ids = |model: &str| {
            probe.reasoning_by_model[model]
                .iter()
                .map(|o| o.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids("custom/deep/model"),
            ["default", "low", "high", "custom-budget"]
        );
        assert_eq!(ids("other/deep/model"), ["default", "max"]);
        assert!(ids("custom/plain").is_empty());
        assert!(probe.reasoning_options.is_empty());
    }

    #[test]
    fn opencode_catalog_keeps_models_with_non_integer_limits() {
        let probe = parse_opencode_catalog(r#"{"data":[
            {"providerID":"custom","id":"one","name":"  Example  ","limit":{"context":1.5,"input":64000},"variants":[]},
            {"providerID":"custom","id":"two","limit":"unknown","variants":[]}
        ]}"#).unwrap();
        assert_eq!(probe.models[1].label, "Example");
        assert_eq!(probe.models[1].context_window_tokens, Some(64000));
        assert_eq!(probe.models[2].context_window_tokens, None);
    }

    #[test]
    fn opencode_catalog_rejects_missing_or_invalid_variant_metadata() {
        for text in [
            "",
            "help text",
            r#"{"data":[]}"#,
            r#"{"data":[{"providerID":"p","id":"m"}]}"#,
            r#"{"data":[{"providerID":"","id":"m","variants":[]}]}"#,
        ] {
            assert!(parse_opencode_catalog(text).is_none());
        }
    }

    #[test]
    fn parse_opencode_models_accepts_custom_providers_and_variants() {
        let models =
            parse_opencode_models("custom/minimax-m2.7\ncustom/deep/model-v1\nopenai/gpt-5\n")
                .unwrap();
        assert!(models.iter().any(|model| model.id == "custom/minimax-m2.7"));
        assert!(models
            .iter()
            .any(|model| model.id == "custom/deep/model-v1"));
        assert!(models.iter().any(|model| model.id == "openai/gpt-5"));
    }

    #[test]
    fn parse_opencode_models_ignores_invalid_and_duplicate_lines() {
        let models = parse_opencode_models(
            "custom/model-a\ncustom/model-a\ninvalid\n/providerless\nprovider/\nlog line here\n",
        )
        .unwrap();
        assert_eq!(
            models
                .iter()
                .filter(|model| model.id == "custom/model-a")
                .count(),
            1
        );
        assert_eq!(models.len(), 2, "default plus one valid custom model");
    }

    #[test]
    fn parse_opencode_models_returns_none_without_valid_models() {
        assert!(parse_opencode_models("").is_none());
        assert!(
            parse_opencode_models("invalid\n/providerless\nprovider/\nlog line here\n").is_none()
        );
    }

    #[test]
    fn codex_config_reads_toplevel_model_and_reasoning() {
        let (model, reasoning) = parse_codex_config_toplevel(
            "model = \"gpt-5.6-sol\"\nmodel_reasoning_effort = \"high\"\n",
        );
        assert_eq!(model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn codex_config_missing_keys_are_none() {
        let (model, reasoning) =
            parse_codex_config_toplevel("# just a comment\napproval_policy = \"on-request\"\n");
        assert!(model.is_none());
        assert!(reasoning.is_none());
    }

    #[test]
    fn codex_config_ignores_keys_inside_sections() {
        // 顶层 model 才算数；[section] 之后的同名键（如 profile 覆盖）不应被误取。
        let text = "model = \"gpt-5.6-sol\"\n\n[profiles.fast]\nmodel = \"o3-mini\"\nmodel_reasoning_effort = \"low\"\n";
        let (model, reasoning) = parse_codex_config_toplevel(text);
        assert_eq!(model.as_deref(), Some("gpt-5.6-sol"));
        // 顶层没有 model_reasoning_effort（只在 section 里）→ None。
        assert!(reasoning.is_none());
    }

    #[test]
    fn pi_config_joins_provider_and_model() {
        let (model, reasoning) = parse_pi_config(
            "{\"defaultProvider\":\"edgefn\",\"defaultModel\":\"DeepSeek-V4-Flash\",\"defaultThinkingLevel\":\"high\"}",
        );
        assert_eq!(model.as_deref(), Some("edgefn/DeepSeek-V4-Flash"));
        assert_eq!(reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn pi_config_uses_model_alone_when_provider_missing() {
        // provider 缺失但 model 自身已含 `/` → 直接用。
        let (model, _) = parse_pi_config("{\"defaultModel\":\"edgefn/DeepSeek-V4-Flash\"}");
        assert_eq!(model.as_deref(), Some("edgefn/DeepSeek-V4-Flash"));
        // provider 缺失且 model 不含 `/` → None（无法拼出合法 id）。
        assert!(parse_pi_config("{\"defaultModel\":\"gpt\"}").0.is_none());
    }

    #[test]
    fn pi_config_missing_model_is_none() {
        assert!(parse_pi_config("{\"defaultProvider\":\"edgefn\"}")
            .0
            .is_none());
        assert!(parse_pi_config("{}").0.is_none());
        // 非法 JSON 也不 panic → None。
        assert!(parse_pi_config("not json").0.is_none());
    }

    #[test]
    fn pi_config_thinking_level_rejects_garbage_and_is_independent_of_model() {
        // 模型缺失不影响思考档（各自独立抽取）。
        let (model, reasoning) = parse_pi_config("{\"defaultThinkingLevel\":\"XHigh\"}");
        assert!(model.is_none());
        assert_eq!(reasoning.as_deref(), Some("xhigh"));
        // 不在 pi 档位表里的杂值丢弃（不能让胶囊显示垃圾字符串）。
        assert!(parse_pi_config("{\"defaultThinkingLevel\":\"turbo\"}")
            .1
            .is_none());
        assert!(parse_pi_config("{\"defaultThinkingLevel\":\"\"}")
            .1
            .is_none());
        // Kivio 表单会写 max，必须能读回来。
        assert_eq!(
            parse_pi_config("{\"defaultThinkingLevel\":\"Max\"}")
                .1
                .as_deref(),
            Some("max")
        );
    }

    #[test]
    fn kimi_model_efforts_from_support_efforts() {
        let text = r#"
default_model = "kimi-code/kimi-for-coding"

[models."kimi-code/kimi-for-coding"]
display_name = "K2.7 Coding"
capabilities = [ "thinking", "always_thinking" ]

[models."kimi-code/k3"]
display_name = "K3"
support_efforts = [ "low", "high", "max" ]
default_effort = "high"
"#;
        let map = parse_kimi_model_efforts(text);
        // 键必须在、且为空 —— 前端靠「键存在」判定「这个模型明确没有档位」；
        // 键缺失会被当成「没读到」而退回 agent 级列表（= K3 的 low/high/max）。
        let (opts, default) = map
            .get("kimi-code/kimi-for-coding")
            .expect("always_thinking 模型也要进 map");
        assert!(opts.is_empty(), "always_thinking 无档位: {opts:?}");
        assert!(default.is_none());
        let (opts, default) = map.get("kimi-code/k3").expect("k3 efforts");
        assert_eq!(
            opts.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
            vec!["low", "high", "max"]
        );
        assert_eq!(default.as_deref(), Some("high"));
    }

    #[test]
    fn kimi_config_reads_default_model_and_thinking_effort() {
        let text = "default_model = \"kimi-code/kimi-for-coding\"\n\n[thinking]\nenabled = true\neffort = \"high\"\n";
        let (model, reasoning) = parse_kimi_config(text);
        assert_eq!(model.as_deref(), Some("kimi-code/kimi-for-coding"));
        assert_eq!(reasoning.as_deref(), Some("high"));
    }

    #[test]
    fn kimi_config_effort_none_when_thinking_disabled() {
        // enabled=false → effort 不生效，reasoning=None；default_model 仍读到。
        let text =
            "default_model = \"kimi-code/kimi-for-coding\"\n[thinking]\nenabled = false\neffort = \"high\"\n";
        let (model, reasoning) = parse_kimi_config(text);
        assert_eq!(model.as_deref(), Some("kimi-code/kimi-for-coding"));
        assert!(reasoning.is_none());
    }

    #[test]
    fn kimi_config_respects_section_boundaries() {
        // default_model 只认顶层；[thinking] 之外的 effort 不算数，缺 default_model → None。
        let text = "[other]\ndefault_model = \"wrong\"\neffort = \"low\"\n\n[thinking]\nenabled = true\neffort = \"medium\"\n";
        let (model, reasoning) = parse_kimi_config(text);
        assert!(model.is_none());
        assert_eq!(reasoning.as_deref(), Some("medium"));
    }

    fn parse_dsh_settings_models(text: &str) -> Result<ProbeModelsOutput, String> {
        dsh_settings_models(serde_yaml::from_str(text).map_err(|err| format!("{err}"))?)
    }

    fn parse_dsh_native_provider_summaries(
        text: &str,
    ) -> Result<Vec<NativeProviderSummary>, serde_yaml::Error> {
        serde_yaml::from_str(text).map(dsh_native_provider_summaries)
    }

    #[test]
    fn dsh_settings_exposes_deepseek_and_relay_models() {
        let result = parse_dsh_settings_models(
            r#"
agent-default-model:
  provider: relay
  model: vendor/relay-model
  reasoningEffort: max
llm-deepseek:
  models:
    - id: native-model
      name: Native Model
      contextWindow: 131072
llm-pi-ai:
  providers:
    relay:
      displayName: Relay
      models:
        - id: vendor/relay-model
          name: Relay Model
          contextWindow: 163840
"#,
        )
        .expect("parse dsh settings");
        assert_eq!(
            result
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["default", "native-model", "relay:vendor/relay-model"]
        );
        assert_eq!(result.models[1].context_window_tokens, Some(131_072));
        assert_eq!(result.models[2].label, "Relay Model (Relay)");
        assert_eq!(
            result.current_model.as_deref(),
            Some("relay:vendor/relay-model")
        );
        assert_eq!(result.current_reasoning.as_deref(), Some("max"));
    }

    #[test]
    fn dsh_account_default_is_selectable_without_an_api_key_catalog_entry() {
        let result = parse_dsh_settings_models(
            "agent-default-model: {provider: deepseek-account, model: account-only, reasoningEffort: low}",
        ).unwrap();
        assert_eq!(
            result.current_model.as_deref(),
            Some("deepseek-account:account-only")
        );
        assert!(result
            .models
            .iter()
            .any(|model| model.id == "deepseek-account:account-only"));
        assert_eq!(result.current_reasoning.as_deref(), Some("low"));
    }

    #[test]
    fn dsh_settings_defaults_native_catalog_but_respects_explicit_empty_models() {
        let defaults = parse_dsh_settings_models("{}").expect("default dsh settings");
        let default_model = defaults.current_model.as_deref().expect("default model");
        assert_eq!(default_model, "deepseek-flash");
        assert_eq!(
            defaults
                .models
                .iter()
                .skip(1)
                .map(|model| (
                    model.id.as_str(),
                    model.context_window_tokens,
                    model
                        .capabilities
                        .as_ref()
                        .and_then(|caps| caps.input_modalities.as_deref())
                        .is_some_and(|kinds| kinds.iter().any(|kind| kind == "image")),
                ))
                .collect::<Vec<_>>(),
            [
                ("deepseek-flash", Some(1_048_576), true),
                ("deepseek-v4-pro", Some(1_048_576), false)
            ]
        );
        assert_eq!(defaults.current_reasoning.as_deref(), Some("high"));

        let empty = parse_dsh_settings_models("llm-deepseek:\n  models: []\n")
            .expect("explicit empty catalog");
        assert_eq!(
            empty
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["default"]
        );
        assert_eq!(empty.current_model.as_deref(), Some(default_model));
        assert_eq!(empty.current_reasoning, defaults.current_reasoning);
    }

    #[test]
    fn dsh_profile_catalog_controls_image_input_and_disabled_thinking() {
        let result = parse_dsh_settings_models(
            r#"
agent-default-model: {provider: deepseek-official, model: native-text}
llm-deepseek:
  thinking: disabled
  models:
    - id: native-text
      name: Text Model
    - id: native-vision
      name: Vision Model
      inputModalities: [text, image]
      imagePixelBudget: 3317760
      imageMaxBytes: 20971520
"#,
        )
        .expect("parse dsh vision model entries");
        assert_eq!(
            result
                .models
                .iter()
                .map(|model| model.id.as_str())
                .collect::<Vec<_>>(),
            vec!["default", "native-text", "native-vision"]
        );
        for (id, accepts_images) in [
            ("default", false),
            ("native-text", false),
            ("native-vision", true),
        ] {
            let model = result.models.iter().find(|model| model.id == id).unwrap();
            assert_eq!(
                model.capabilities.as_ref().unwrap().accepts_images(),
                accepts_images
            );
        }
        assert_eq!(result.current_reasoning.as_deref(), Some("off"));
        assert_eq!(
            result
                .reasoning_by_model
                .get("native-vision")
                .map(|items| items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>()),
            Some(vec!["default", "off"])
        );
    }

    #[test]
    fn kivio_dsh_provider_models_are_namespaced_by_route() {
        let provider = crate::settings::ExternalCliProvider {
            name: "Relay".to_string(),
            native_provider_id: "relay-one".to_string(),
            config_json: serde_json::json!({
                "displayName": "Relay One",
                "models": [{
                    "id": "gpt-test",
                    "name": "GPT Test",
                    "contextWindow": 256000,
                    "reasoningEfforts": { "off": null, "low": "low", "high": "high" }
                }]
            })
            .to_string(),
            ..Default::default()
        };
        let mut models = vec![default_model_option()];
        let mut seen = std::collections::HashSet::from(["default".to_string()]);
        let mut reasoning_by_model = HashMap::new();
        merge_kivio_dsh_provider(&mut models, &mut seen, &mut reasoning_by_model, &provider)
            .unwrap();
        assert_eq!(models[1].id, "relay-one:gpt-test");
        assert_eq!(models[1].label, "GPT Test (Relay One)");
        assert_eq!(models[1].context_window_tokens, Some(256_000));
        assert_eq!(
            reasoning_by_model
                .get("relay-one:gpt-test")
                .map(|items| items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>()),
            Some(vec!["default", "off", "low", "high"])
        );
    }

    #[test]
    fn dsh_settings_expose_per_model_reasoning_efforts() {
        let result = parse_dsh_settings_models(
            r#"
llm-deepseek:
  models:
    - id: native-model
llm-pi-ai:
  providers:
    relay:
      displayName: Relay
      models:
        - id: reasoning-model
          name: Reasoning Model
          reasoningEfforts:
            off:
            low: low
            medium: medium
            high: high
            xhigh: xhigh
            max: max
        - id: no-reasoning-model
          name: No Reasoning Model
          reasoningEfforts: false
        - id: plain
          name: plain
"#,
        )
        .expect("parse dsh reasoning");
        let model_efforts = result
            .reasoning_by_model
            .get("relay:reasoning-model")
            .expect("model efforts");
        assert_eq!(
            model_efforts
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            vec!["default", "off", "low", "medium", "high", "xhigh", "max"]
        );
        assert_eq!(
            result
                .reasoning_by_model
                .get("relay:no-reasoning-model")
                .map(Vec::is_empty),
            Some(true)
        );
        assert_eq!(
            result
                .reasoning_by_model
                .get("relay:plain")
                .map(Vec::is_empty),
            Some(true)
        );
        assert_eq!(
            result
                .reasoning_by_model
                .get("native-model")
                .map(|items| items
                    .iter()
                    .map(|item| item.id.as_str())
                    .collect::<Vec<_>>()),
            Some(vec!["default", "off", "low", "high", "max"])
        );
    }

    #[test]
    fn dsh_native_provider_summaries_expose_config_without_secrets() {
        let summaries = parse_dsh_native_provider_summaries(
            r#"
agent-default-model:
  provider: xiaobai
  model: gpt-test
llm-pi-ai:
  providers:
    xiaobai:
      displayName: XiaoBai
      apiKeyEnv: XIAOBAI_API_KEY
      api: openai-responses
      baseURL: https://relay.example/v1
      models:
        - id: gpt-test
          name: GPT Test
        - id: broken
"#,
        )
        .expect("parse dsh provider summaries");
        assert_eq!(summaries.len(), 2);
        assert_eq!(summaries[0].id, DSH_OFFICIAL_PROVIDER_ID);
        assert!(!summaries[0].is_default);
        assert_eq!(summaries[1].id, "xiaobai");
        assert_eq!(summaries[1].name, "XiaoBai");
        assert_eq!(
            summaries[1].base_url.as_deref(),
            Some("https://relay.example/v1")
        );
        assert_eq!(summaries[1].api.as_deref(), Some("openai-responses"));
        assert_eq!(summaries[1].model_count, 2);
        assert!(summaries[1].is_default);
        let json = serde_json::to_string(&summaries).unwrap();
        assert!(!json.contains("XIAOBAI_API_KEY"));
    }

    #[test]
    fn dsh_native_provider_summaries_always_include_official_deepseek() {
        let empty = parse_dsh_native_provider_summaries("{}").expect("empty dsh settings");
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].id, DSH_OFFICIAL_PROVIDER_ID);
        assert!(empty[0].is_default);

        let text = format!(
            r#"
agent-default-model:
  provider: {DSH_OFFICIAL_PROVIDER_ID}
  model: model-one
llm-deepseek:
  models:
    - id: model-one
    - id: model-two
    - id: ""
"#,
        );
        let official = parse_dsh_native_provider_summaries(&text).expect("official dsh settings");
        assert_eq!(official.len(), 1);
        assert_eq!(official[0].model_count, 2);
        assert!(official[0].is_default);
    }
}
