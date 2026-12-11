use super::vision::image_content_part;
use super::{
    AgentPlanState, ChatMessage, ChatMessageSegment, ChatMessageSegmentKind,
    ChatMessageSegmentPhase, Conversation, ToolCallRecord, ToolCallStatus,
};

mod agent_host;

pub(crate) mod attachments;

pub(crate) mod catalog;
pub(crate) mod history_tool_results;

pub(crate) use catalog::create_assistant_via_builder;

pub(crate) mod context;

pub(crate) mod interaction;

pub(crate) mod title;

pub(crate) mod prompt_optimize;

pub(crate) mod side_ask;

pub(crate) mod worktree;

mod tooling;

mod messages;
mod turn_model;

mod sanitization;

mod reply_runtime;
pub(crate) use reply_runtime::CHAT_REPLY_BUSY_ERROR;
use reply_runtime::MAX_REPLY_MODELS;
pub(crate) use reply_runtime::{ChatReplyGuard, ChatSendReservation};

mod fan_out;

pub(crate) mod send;

pub(crate) mod reasoning;
use reasoning::resolve_thinking;

mod vision_compat;
pub(crate) use vision_compat::{
    attach_image_artifacts_for_model, read_image_as_tool_result, read_images_as_tool_result,
};

mod reply;
pub(crate) use reply::SilentReplyTerminal;
use reply::{agent_run_entry_label, complete_assistant_reply, complete_assistant_reply_inner};
use reply_runtime::ReplyArm;

mod direct_image;

#[cfg(debug_assertions)]
mod probe_runtime;
#[cfg(debug_assertions)]
pub(crate) use probe_runtime::run_chat_probe;

pub(crate) mod mutations;

pub(crate) use interaction::{emit_chat_stream_delta, emit_chat_tool_record};
pub(crate) use messages::{build_assistant_message, push_assistant_message};
pub(crate) use tooling::{
    allowed_mcp_server_ids, apply_chat_mode_tool_filter, apply_knowledge_base_tool_filter,
    move_mcp_tools_to_end,
};

#[cfg(test)]
mod tests;

#[cfg(test)]
mod sdk04_tests;

#[cfg(test)]
mod tool_baseline_tests;
