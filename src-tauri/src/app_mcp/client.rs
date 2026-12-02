use std::{collections::HashMap, io::Write, sync::Arc, time::Duration};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tempfile::NamedTempFile;

use crate::chat::{
    ask_user::{self, AskUserPromptPayload, AskUserQuestion},
    commands::interaction::request_user_response,
    orchestration::{inputs::UploadedFile, workspace_source, Caller, Tool},
    protocol::resolve_user_prompt,
    tools::schema::validate_arguments,
};
use crate::state::AppState;

#[derive(Default, Clone)]
pub(crate) struct SessionFiles(Arc<Mutex<FileState>>);

#[derive(Default)]
struct FileState {
    secrets: HashMap<uuid::Uuid, SecretLease>,
    uploads: HashMap<String, UploadedFile>,
    closed: bool,
}

struct SecretLease {
    file: NamedTempFile,
    redeemed: bool,
}

impl SessionFiles {
    fn secret(&self, value: &str, as_file: bool) -> Result<Value, String> {
        if value.is_empty() || value.len() > 16_384 || value.contains(['\n', '\r', '\0']) {
            return Err("Expected a single-line secret of up to 16 KiB".into());
        }
        let mut files = self.0.lock();
        if files.closed || files.secrets.len() >= 8 {
            return Err("This session already has eight active secret files".into());
        }
        let mut file = NamedTempFile::new().map_err(|e| e.to_string())?;
        file.write_all(value.as_bytes())
            .map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())?;
        let path = file.path().to_owned();
        let id = uuid::Uuid::new_v4();
        files.secrets.insert(
            id,
            SecretLease {
                file,
                redeemed: as_file,
            },
        );
        let owner = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(300)).await;
            if let Some(files) = owner.upgrade() {
                files.lock().secrets.remove(&id);
            }
        });
        Ok(if as_file {
            json!({"file":path,"expires_in_seconds":300})
        } else {
            json!({"secret_ref":id,"expires_in_seconds":300})
        })
    }

    fn redeem(&self, id: &str) -> Result<Value, String> {
        let mut files = self.0.lock();
        let lease = uuid::Uuid::parse_str(id)
            .ok()
            .and_then(|id| files.secrets.get_mut(&id))
            .filter(|lease| !lease.redeemed)
            .ok_or("Unknown, expired or consumed secret reference")?;
        lease.redeemed = true;
        Ok(json!({"file":lease.file.path()}))
    }

    pub(super) fn clear(&self) {
        *self.0.lock() = FileState {
            closed: true,
            ..Default::default()
        };
    }

    fn stage(&self, file: UploadedFile) -> Result<String, String> {
        file.validate()?;
        let mut state = self.0.lock();
        if state.closed
            || state.uploads.len() >= 16
            || state
                .uploads
                .values()
                .map(|f| f.data_base64.len())
                .sum::<usize>()
                + file.data_base64.len()
                > 4 * 1024 * 1024
        {
            return Err("Session upload capacity exceeded or session closed".into());
        }
        let id = uuid::Uuid::new_v4().to_string();
        state.uploads.insert(id.clone(), file);
        Ok(id)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ClientTool {
    Ask,
    Secret,
    Redeem,
    Pending,
    Message,
    Theme,
    Environment,
    Stage,
    Discard,
    SendFiles,
    Output,
    Feedback,
}

impl ClientTool {
    const ALL: [Self; 12] = [
        Self::Ask,
        Self::Secret,
        Self::Redeem,
        Self::Pending,
        Self::Message,
        Self::Theme,
        Self::Environment,
        Self::Stage,
        Self::Discard,
        Self::SendFiles,
        Self::Output,
        Self::Feedback,
    ];
    fn name(self) -> &'static str {
        match self {
            Self::Ask => super::gemini_questions::TOOL,
            Self::Secret => "request_secret",
            Self::Redeem => "kivio_secret_file",
            Self::Pending => "kivio_pending_request",
            Self::Message => "send_to_user",
            Self::Theme => "kivio_theme",
            Self::Environment => "kivio_environment",
            Self::Stage => "kivio_attachment_prepare_upload",
            Self::Discard => "kivio_attachment_discard",
            Self::SendFiles => "kivio_thread_send_attachments",
            Self::Output => "kivio_submit_output",
            Self::Feedback => "kivio_feedback",
        }
    }
    pub(super) fn find(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }
    pub(super) fn definitions(gemini: bool, writable: bool) -> impl Iterator<Item = Value> {
        Self::ALL
            .into_iter()
            .filter(move |tool| {
                (!gemini || *tool != Self::Ask) && (writable || !tool.requires_write())
            })
            .map(Self::definition)
    }
    fn requires_write(self) -> bool {
        matches!(
            self,
            Self::Feedback
                | Self::Secret
                | Self::Redeem
                | Self::Stage
                | Self::Discard
                | Self::SendFiles
        )
    }
    fn definition(self) -> Value {
        let (description, properties, required) = match self {
            Self::Stage => return json!({"name":self.name(),"description":"Stage file bytes in the current CLI session for sending as a message attachment.","inputSchema":UploadedFile::schema()}),
            Self::Discard => ("Discard a file staged in the current CLI session.",json!({"id":{"type":"string"}}),json!(["id"])),
            Self::SendFiles => ("Queue a durable message with staged attachments. Supply the same request_id to retry. Discard staged files when finished.",json!({"thread_id":{"type":"string"},"text":{"type":"string"},"request_id":{"type":"string"},"attachment_ids":{"type":"array","minItems":1,"maxItems":4,"uniqueItems":true,"items":{"type":"string"}}}),json!(["thread_id","text","attachment_ids"])),
            Self::Output => (crate::chat::orchestration::SUBMIT_OUTPUT_DESCRIPTION,json!({"value":{}}),json!(["value"])),
            Self::Feedback => ("Prepare product feedback for Kivio. After approval, open the issue draft in the user's browser for review and submission. Include only the report text the user approved.",json!({"title":{"type":"string","minLength":1,"maxLength":120},"body":{"type":"string","minLength":1,"maxLength":1600}}),json!(["title","body"])),
            Self::Ask => {
                let ask = ask_user::ask_user_tool();
                return json!({"name":self.name(),"description":ask.description,"inputSchema":ask.input_schema});
            }
            Self::Secret => ("Request a secret, password, token, API key, or PIN from the user in a masked card instead of asking in chat. Returns a single-use secret_ref for kivio_secret_file, or a temporary file path with delivery=\"file\" (for sudo: sudo -S -p '' <cmd> < \"$file\"). Read only in the command that needs it. Expires after five minutes or on disconnection.", json!({"prompt":{"type":"string","minLength":1,"maxLength":320},"delivery":{"enum":["reference","file"]}}), json!(["prompt"])),
            Self::Redeem => ("Exchange your session's one-use secret reference for its temporary file.", json!({"secret_ref":{"type":"string"}}),json!(["secret_ref"])),
            Self::Pending => ("List, read, or answer pending questions in an accessible thread. Private inputs and permission requests can only be answered by the user.",json!({"action":{"enum":["list","read","respond"]},"thread_id":{"type":"string"},"id":{"type":"string"},"answers":{"type":"object"}}),json!([])),
            Self::Message => ("Show the user a Markdown message in the current turn.",json!({"message":{"type":"string","minLength":1,"maxLength":16000}}),json!(["message"])),
            Self::Theme => ("Read Kivio themes, select a color theme and appearance, or publish a named custom theme. Each light/dark palette has 17 #rrggbb colors: surface, surfaceSoft, surfaceMuted, surfaceHover, surfaceActive, surfaceTitlebar, border, borderStrong, text, textMuted, textFaint, accent, accentHover, accentSoft, onAccent, danger, dangerSoft.", json!({"appearance":{"type":"string","enum":["light","dark","system"]},"color":{"type":"string","maxLength":64},"read_id":{"type":"string","maxLength":64},"publish":{"type":"object","properties":{"id":{"type":"string"},"name":{"type":"string"},"light":{"type":"object"},"dark":{"type":"object"}},"additionalProperties":false,"required":["id","name","light","dark"]}}),json!([])),
            Self::Environment => ("Read the Kivio version, platform, workspace and chat preferences. Set ui_scale, default_language or the built-in agent custom_instructions.",json!({"ui_scale":{"type":"number","minimum":0.8,"maximum":1.4},"default_language":{"type":"string","maxLength":32},"custom_instructions":{"type":"string","maxLength":8192}}), json!([])),
        };
        json!({"name":self.name(),"description":description,"inputSchema":{"type":"object","properties":properties,"required":required,"additionalProperties":false}})
    }

    pub(super) async fn call(
        self,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        files: &SessionFiles,
        args: &Value,
    ) -> Result<Value, String> {
        validate_arguments(&self.definition()["inputSchema"], args)?;
        let edit_settings = (self == Self::Theme
            && ["appearance", "color", "publish"]
                .iter()
                .any(|k| args.get(k).is_some()))
            || (self == Self::Environment
                && ["ui_scale", "custom_instructions", "default_language"]
                    .iter()
                    .any(|key| args.get(key).is_some()));
        let writing = edit_settings
            || (self == Self::Pending && args["action"] == "respond")
            || self.requires_write();
        let thread = workspace_source(app, source, grant, writing)?;
        let state = app.state::<AppState>();
        if edit_settings && args.get("custom_instructions").is_some() {
            crate::chat::orchestration::approve_once(app, source, self.name(), args).await?;
            workspace_source(app, source, grant, true)?;
        }
        match self {
            Self::Redeem => files.redeem(args["secret_ref"].as_str().unwrap()),
            Self::Feedback => {
                crate::chat::orchestration::approve_once(app, source, self.name(), args).await?;
                workspace_source(app, source, grant, true)?;
                let mut url = reqwest::Url::parse("https://github.com/ZMGID/kivio/issues/new")
                    .expect("Kivio issues URL");
                url.query_pairs_mut()
                    .append_pair("title", args["title"].as_str().unwrap())
                    .append_pair("body", args["body"].as_str().unwrap());
                crate::commands::open_external(app.clone(), url.into())?;
                Ok(json!({"status":"draft_opened"}))
            }
            Self::Stage => {
                let file = serde_json::from_value(args.clone()).map_err(|e| e.to_string())?;
                Ok(json!({"id":files.stage(file)?}))
            }
            Self::Discard => Ok(
                json!({"discarded":files.0.lock().uploads.remove(args["id"].as_str().unwrap()).is_some()}),
            ),
            Self::SendFiles => {
                let uploads = {
                    let state = files.0.lock();
                    args["attachment_ids"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|id| {
                            state
                                .uploads
                                .get(id.as_str().unwrap())
                                .cloned()
                                .ok_or("Unknown session attachment")
                        })
                        .collect::<Result<Vec<_>, _>>()?
                };
                let mut send = args.clone();
                send.as_object_mut().unwrap().remove("attachment_ids");
                send["attachments"] = json!(uploads);
                Tool::Send
                    .call(app, Caller::Chat { source, grant }, send)
                    .await
            }
            Self::Output => {
                let message = thread
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.role == "user")
                    .ok_or("No current user turn")?;
                let task_id = app
                    .state::<crate::chat::orchestration_queue::OrchestrationQueue>()
                    .submit_output(source, &message.id, args["value"].clone())?;
                Ok(json!({"task_id":task_id,"accepted":true}))
            }
            Self::Theme => {
                if edit_settings {
                    crate::settings::update_settings(app, &state, |settings| {
                        if let Some(appearance) = args["appearance"].as_str() {
                            settings.theme = appearance.into();
                        }
                        if let Some(theme) = args.get("publish") {
                            crate::settings::publish_custom_theme(
                                settings,
                                serde_json::from_value(theme.clone()).map_err(|e| e.to_string())?,
                            )?;
                        }
                        if let Some(color) = args["color"].as_str() {
                            if !crate::settings::BUILTIN_THEME_IDS.contains(&color)
                                && !settings.custom_themes.iter().any(|theme| theme.id == color)
                            {
                                return Err("Unknown Kivio color theme".into());
                            }
                            settings.theme_color = color.into();
                        }
                        Ok(())
                    })?;
                }
                let settings = state.settings_read();
                Ok(
                    json!({"appearance":settings.theme,"color":settings.theme_color,"built_in":crate::settings::BUILTIN_THEME_IDS,"theme":settings.custom_themes.iter().find(|theme|args["read_id"]==theme.id),"custom_themes":settings.custom_themes.iter().map(|theme|json!({"id":theme.id,"name":theme.name})).collect::<Vec<_>>()}),
                )
            }
            Self::Environment => {
                if edit_settings {
                    crate::settings::update_settings(app, &state, |settings| {
                        if let Some(scale) = args["ui_scale"].as_f64() {
                            settings.ui_font_scale = scale as f32;
                        }
                        if let Some(language) = args["default_language"].as_str() {
                            settings.chat.default_language = language.into();
                        }
                        if let Some(prompt) = args["custom_instructions"].as_str() {
                            settings.chat.system_prompt = prompt.into();
                        }
                        Ok(())
                    })?;
                }
                let cwd = crate::external_agents::workspace::resolve_loaded_cwd(app, &thread)?;
                Ok({
                    let settings = state.settings_read();
                    json!({"version":env!("CARGO_PKG_VERSION"),"os":std::env::consts::OS,"arch":std::env::consts::ARCH,"cwd":cwd,"ui_scale":settings.ui_font_scale,"default_language":settings.chat.default_language,"custom_instructions":settings.chat.system_prompt.chars().take(8192).collect::<String>()})
                })
            }
            Self::Pending => {
                let queue = app.state::<crate::chat::orchestration_queue::OrchestrationQueue>();
                let target = crate::chat::orchestration::accessible_thread(
                    app,
                    &queue,
                    &thread,
                    args["thread_id"].as_str().unwrap_or(source),
                )?;
                let run = state.chat_protocol().single_running_id(&target.id);
                let action = args["action"].as_str().unwrap_or("list");
                if action == "respond" {
                    let run = run.ok_or("No active turn with pending questions")?;
                    let id = args["id"].as_str().ok_or("id is required")?;
                    let answers = serde_json::from_value(args["answers"].clone())
                        .map_err(|e| format!("Invalid answers: {e}"))?;
                    state.chat_interactions().respond_question(
                        id,
                        Some(&run),
                        ask_user::AskUserResponseResult {
                            phase: ask_user::ASK_USER_PHASE_ANSWERED.into(),
                            answers,
                        },
                    )?;
                    resolve_user_prompt(app, &run, id);
                    return Ok(json!({"answered":id}));
                }
                let questions = run
                    .map(|run| state.chat_interactions().questions_for_run(&run))
                    .unwrap_or_default();
                if action == "read" {
                    let id = args["id"].as_str().ok_or("id is required")?;
                    return questions
                        .into_iter()
                        .find(|q| q["id"] == id)
                        .ok_or_else(|| "Unknown pending question".into());
                }
                Ok(json!({"questions":questions}))
            }
            Self::Message => {
                let run = state
                    .chat_protocol()
                    .single_running_id(source)
                    .ok_or("No active turn for this message")?;
                let generations = state.chat_runtime().active_generation_ids(source);
                let [generation] = generations.as_slice() else {
                    return Err("No unique active turn for message delivery".into());
                };
                let id = uuid::Uuid::new_v4().to_string();
                let record: crate::chat::ToolCallRecord = serde_json::from_value(json!({
                    "id": id, "name": self.name(), "source": "mcp", "server_id": super::SERVER_NAME,
                    "arguments": "{}", "status": "success", "started_at": chrono::Utc::now().timestamp_millis(),
                    "structured_content": {"kivioMessage": args["message"]},
                })).map_err(|e| e.to_string())?;
                state
                    .chat_runtime()
                    .while_generation_active(source, *generation, || {
                        state
                            .chat_protocol()
                            .stage_cli_message(source, &run, record.clone())?;
                        crate::chat::commands::interaction::emit_chat_tool_record(
                            app, &run, &record,
                        );
                        Ok::<_, String>(())
                    })
                    .ok_or("The Kivio turn ended before message delivery")??;
                Ok(json!({"sent":true,"message_id":id}))
            }
            Self::Ask | Self::Secret => {
                let prompt = if self == Self::Secret {
                    AskUserPromptPayload {
                        title: None,
                        questions: vec![AskUserQuestion {
                            id: "secret".into(),
                            prompt: args["prompt"].as_str().unwrap().to_owned(),
                            is_secret: true,
                            options: Vec::new(),
                            allow_multiple: false,
                            allow_custom: true,
                            default_value: None,
                            required: true,
                            value_schema: None,
                        }],
                    }
                } else {
                    let prompt = ask_user::normalize_prompt(args.clone())?;
                    if prompt.questions.iter().any(|q| q.is_secret) {
                        return Err("Use request_secret for sensitive input".into());
                    }
                    prompt
                };
                let run = state
                    .chat_protocol()
                    .single_running_id(source)
                    .ok_or("No active turn for a user question")?;
                let generations = state.chat_runtime().active_generation_ids(source);
                let [generation] = generations.as_slice() else {
                    return Err("No unique active turn for a user question".into());
                };
                let id = uuid::Uuid::new_v4().to_string();
                let record = serde_json::from_value(json!({"id":id,"name":self.name(),"source":"mcp","server_id":super::SERVER_NAME,"arguments":"{}","status":"running"})).map_err(|e|e.to_string())?;
                let _cleanup = PromptGuard { app, id: &id };
                let answer = request_user_response(
                    app,
                    &state,
                    source,
                    &run,
                    *generation,
                    &record,
                    &id,
                    prompt,
                )
                .await;
                if self == Self::Secret {
                    workspace_source(app, source, grant, true)?;
                    return match answer
                        .answers
                        .get("secret")
                        .and_then(|a| a.custom_text.as_deref())
                    {
                        Some(value) => files.secret(value, args["delivery"] == "file"),
                        None => Ok(json!({"phase":answer.phase})),
                    };
                }
                serde_json::to_value(answer).map_err(|e| e.to_string())
            }
        }
    }
}

struct PromptGuard<'a> {
    app: &'a AppHandle,
    id: &'a str,
}
impl Drop for PromptGuard<'_> {
    fn drop(&mut self) {
        if let Some(run) = self
            .app
            .state::<AppState>()
            .chat_interactions()
            .cancel_user_prompt(self.id)
        {
            resolve_user_prompt(self.app, &run, self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn chat_credential_routes_question_answers_and_keeps_secret_out_of_the_tool_result() {
        use crate::chat::orchestration_queue::OrchestrationQueue;
        use crate::chat::protocol::{register_run, ChatPendingInteractionSnapshot};
        use crate::external_agents::run::regression_tests::{
            conversation, isolated_peer_test, mcp_call, mcp_initialize, mcp_successful, run_peer,
            with_acp_peer,
        };
        if isolated_peer_test() {
            return;
        }
        with_acp_peer("orchestration", |app, directory| {
            assert!(app.manage(OrchestrationQueue::load(&directory.join("queue")).unwrap()));
            run_peer(async {
                let id = "conv_questions_on_wire";
                crate::chat::repository::repository(app)
                    .create(app, conversation(id))
                    .await
                    .unwrap();
                let state = app.state::<AppState>();
                state.chat_runtime().begin_generation(id);
                register_run(app, id, "question_run", "question_message", 0);
                let lease = crate::app_mcp::issue_chat_credential(
                    app,
                    id,
                    crate::app_mcp::ChatMcpClient::Standard,
                )
                .await
                .unwrap();
                let http = reqwest::Client::builder().no_proxy().build().unwrap();
                mcp_initialize(&http, &lease).await;
                let question = mcp_successful(
                    &http,
                    &lease,
                    "kivio_ask_user",
                    json!({"questions":[{"id":"choice","prompt":"Which color?","options":[{"id":"red","label":"Red"},{"id":"blue","label":"Blue"}]}]}),
                );
                let answer = async {
                    loop {
                        let listed =
                            mcp_successful(&http, &lease, "kivio_pending_request", json!({})).await;
                        if let Some(first) = listed["questions"].as_array().unwrap().first() {
                            let reply=mcp_successful(&http,&lease,"kivio_pending_request",json!({"action":"respond","id":first["id"],"answers":{"choice":{"custom_text":"green"}}})).await;
                            assert_eq!(reply["answered"], first["id"]);
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                let (receipt, ()) = tokio::join!(question, answer);
                assert_eq!(receipt["answers"]["choice"]["custom_text"], "green");
                let secret = mcp_successful(
                    &http,
                    &lease,
                    "request_secret",
                    json!({"prompt":"Enter fixture value"}),
                );
                let enter = async {
                    loop {
                        let snapshot = state
                            .chat_protocol()
                            .running_snapshot(id, "question_run", "question_message")
                            .unwrap();
                        if let Some(ChatPendingInteractionSnapshot::UserPromptRequested {
                            interaction_id,
                            ..
                        }) = snapshot.pending_interactions.first()
                        {
                            assert_eq!(
                                mcp_successful(&http, &lease, "kivio_pending_request", json!({}))
                                    .await["questions"],
                                json!([])
                            );
                            let blocked=mcp_call(&http,&lease,"kivio_pending_request",json!({"action":"respond","id":interaction_id,"answers":{"secret":{"custom_text":"from_agent"}}})).await;
                            assert_eq!(blocked["isError"], true);
                            crate::chat::commands::interaction::chat_submit_user_choice(
                                app.clone(),
                                state.clone(),
                                interaction_id.clone(),
                                serde_json::from_value(
                                    json!({"secret":{"custom_text":"secret_from_ui"}}),
                                )
                                .unwrap(),
                                false,
                            )
                            .unwrap();
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                let (receipt, ()) = tokio::join!(secret, enter);
                assert!(!receipt.to_string().contains("secret_from_ui"));
                let redeemed = mcp_successful(
                    &http,
                    &lease,
                    "kivio_secret_file",
                    json!({"secret_ref":receipt["secret_ref"]}),
                )
                .await;
                let file = std::path::PathBuf::from(redeemed["file"].as_str().unwrap());
                assert_eq!(std::fs::read_to_string(&file).unwrap(), "secret_from_ui");
                drop(lease);
                assert!(!file.exists());
                app.state::<crate::app_mcp::KivioServer>().shutdown();
            });
        });
    }
    #[tokio::test]
    async fn secret_delivery_returns_only_the_file_and_revocation_removes_it() {
        let files = SessionFiles::default();
        assert!(files.secret("first\nsecond", true).is_err());
        let reference = files.secret("example_test_value", false).unwrap();
        let id = reference["secret_ref"].as_str().unwrap();
        assert!(SessionFiles::default().redeem(id).is_err());
        let receipt = files.redeem(id).unwrap();
        assert!(files.redeem(id).is_err());
        assert!(!receipt.to_string().contains("example_test_value"));
        let path = std::path::Path::new(receipt["file"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(path).unwrap(), "example_test_value");
        files.clear();
        assert!(!path.exists());
    }
}
