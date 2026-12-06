use serde_json::{json, Value};
use tauri::{AppHandle, Manager};
use tokio::time::Instant;

use super::ToolOutput;
#[cfg(all(test, windows))]
mod tests;
use crate::{
    chat::{
        artifacts, image_generation, model_metadata, orchestration::workspace_source,
        types::WebSearchMode, Conversation,
    },
    mcp::{native_registry, registry, types},
    settings::{SessionModel, Settings},
    state::AppState,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Service {
    WebSearch,
    WebFetch,
    KnowledgeSearch,
    GenerateImage,
}

pub(crate) struct PendingImage {
    run: String,
    generation: u64,
    staged: artifacts::StagedGeneratedImages,
}

impl PendingImage {
    pub(super) fn publish(
        self,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        mut output: ToolOutput,
        deadline: Instant,
    ) -> Result<ToolOutput, String> {
        workspace_source(app, source, grant, true)?;
        let state = app.state::<AppState>();
        let files = state
            .chat_runtime()
            .while_generation_active(source, self.generation, || {
                state
                    .chat_protocol()
                    .publish_cli_artifacts(source, &self.run, || {
                        if Instant::now() >= deadline {
                            return Err(super::CHAT_TIMEOUT_MESSAGE.into());
                        }
                        self.staged.publish()
                    })
            })
            .ok_or("The Kivio turn ended before image delivery")??;
        let mut images = Vec::with_capacity(files.len());
        for artifact in files {
            let id = artifact.id.as_deref().expect("staged images have an ID");
            let link = format!("artifact://{id}");
            output
                .text
                .push_str(&format!("\n[{}]({link})", artifact.name));
            if let Some(path) = &artifact.path {
                output.text.push_str(&format!(" — {path}"));
            }
            images.push(json!({"id":id, "name":artifact.name, "mime_type":artifact.mime_type, "path":artifact.path, "url":link}));
        }
        output.structured = Some(json!({"images":images}));
        Ok(output)
    }
}

impl Service {
    const ALL: [Self; 4] = [
        Self::WebSearch,
        Self::WebFetch,
        Self::KnowledgeSearch,
        Self::GenerateImage,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::WebSearch => "kivio_web_search",
            Self::WebFetch => "kivio_web_fetch",
            Self::KnowledgeSearch => "kivio_knowledge_search",
            Self::GenerateImage => "kivio_generate_image",
        }
    }

    pub(super) fn find(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|service| service.name() == name)
    }

    fn definition(
        self,
        settings: &Settings,
        conversation: &Conversation,
        writable: bool,
    ) -> Option<types::ChatToolDefinition> {
        let native = &settings.chat_tools.native_tools;
        let mut tool = match self {
            Self::WebSearch
                if WebSearchMode::resolve(conversation.web_search_mode, settings)
                    == WebSearchMode::ThirdParty
                    && registry::web_search_provider_configured(
                        settings,
                        crate::web_search::with_conversation_override(
                            &settings.lens.web_search,
                            conversation.web_search_providers,
                        )
                        .provider,
                    ) =>
            {
                types::native_web_search_tool()
            }
            Self::WebFetch if native.web_fetch => types::native_web_fetch_tool(),
            Self::KnowledgeSearch
                if native.knowledge_search && !conversation.knowledge_base_ids.is_empty() =>
            {
                types::native_knowledge_search_tool()
            }
            Self::GenerateImage if writable => {
                let (provider, model) = model_metadata::image_generation_model_for_session(
                    settings,
                    Some(SessionModel {
                        provider_id: &conversation.provider_id,
                        model: &conversation.model,
                    }),
                )?;
                settings.get_provider(&provider)?;
                let mut image = types::mixer_generate_image_tool_for(Some(&model));
                image.input_schema["properties"]
                    .as_object_mut()?
                    .remove("paths");
                image.description = format!("Generate or edit images with Kivio's configured Mixer model ({model}). Reference images from this conversation using artifact_ids, or use the latest user message's attached images. The result includes saved files and links to share in your reply.");
                image
            }
            _ => return None,
        };
        if self != Self::GenerateImage {
            tool.description = format!(
                "Use Kivio's {}. {}",
                match self {
                    Self::WebSearch => "configured web search service",
                    Self::WebFetch => "webpage extraction service",
                    _ => "knowledge base retrieval service for this conversation",
                },
                tool.description
            );
        }
        tool.input_schema["additionalProperties"] = json!(false);
        Some(tool)
    }

    pub(super) async fn call(
        self,
        app: &AppHandle,
        source: &str,
        grant: Option<&str>,
        args: &Value,
    ) -> Result<ToolOutput, String> {
        let writing = self == Self::GenerateImage;
        let conversation = workspace_source(app, source, grant, writing)?;
        let state = app.state::<AppState>();
        let settings = state.settings_read().clone();
        let tool = self
            .definition(&settings, &conversation, writing)
            .ok_or_else(|| format!("{} is unavailable for this Kivio conversation", self.name()))?;
        crate::chat::tools::schema::validate_arguments(&tool.input_schema, args)?;
        let output = match self {
            Self::WebSearch | Self::WebFetch => {
                let config = crate::web_search::with_conversation_override(
                    &settings.lens.web_search,
                    conversation.web_search_providers,
                );
                if self == Self::WebSearch {
                    Box::pin(native_registry::search_web_tool(
                        app, &state, &settings, &config, args, None,
                    ))
                    .await?
                } else {
                    Box::pin(native_registry::fetch_web_tool(
                        app, &state, &settings, &config, args,
                    ))
                    .await?
                }
            }
            Self::KnowledgeSearch => {
                native_registry::search_knowledge(app, &state, &settings, Some(source), args)
                    .await?
            }
            Self::GenerateImage => {
                let (run, message) = state
                    .chat_protocol()
                    .single_running(source, |run| (run.run_id.clone(), run.message_id.clone()))
                    .ok_or("Image generation requires an active Kivio turn")?;
                let runtime = state.chat_runtime();
                let generation = runtime
                    .reply_generation(source, &run)
                    .ok_or("Kivio turn ended")?;
                let stopped = runtime
                    .generation_cancellation(source, generation)
                    .ok_or("Kivio turn ended")?;
                let prepare = async {
                    let result = Box::pin(image_generation::tool_generate_image(
                        app,
                        &state,
                        Some(source),
                        args,
                    ))
                    .await?;
                    if result.is_error {
                        return Err(result.content);
                    }
                    let (app, source, args) = (app.clone(), source.to_owned(), args.clone());
                    let staged = tauri::async_runtime::spawn_blocking(move || {
                        artifacts::stage_generated_images(
                            &app,
                            &source,
                            &message,
                            &args,
                            result.artifacts,
                        )
                    })
                    .await
                    .map_err(|error| error.to_string())??;
                    let mut output = ToolOutput::from(result.content);
                    output.pending_image = Some(PendingImage {
                        run,
                        generation,
                        staged,
                    });
                    Ok(output)
                };
                return tokio::select! {
                    biased;
                    _ = stopped.cancelled() => Err("The Kivio turn ended before image delivery".into()),
                    result = prepare => result,
                };
            }
        };
        if output.is_error {
            return Err(output.content);
        }
        Ok(ToolOutput {
            text: output.content,
            structured: output.structured_content,
            image_png_base64: None,
            pending_image: None,
        })
    }
}

pub(super) fn definitions(
    app: &AppHandle,
    conversation: Option<&Conversation>,
    writable: bool,
) -> Vec<Value> {
    let Some(conversation) = conversation else {
        return Vec::new();
    };
    let state = app.state::<AppState>();
    let settings = state.settings_read();
    Service::ALL.into_iter().filter_map(|service| {
        let tool = service.definition(&settings, conversation, writable)?;
        Some(json!({"name":service.name(),"description":tool.description,"inputSchema":tool.input_schema}))
    }).collect()
}
