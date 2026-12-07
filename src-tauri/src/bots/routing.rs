use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::chat::{
    history_projection::get_metadata,
    orchestration::is_read_only,
    orchestration_queue::OrchestrationQueue,
    repository::{repository, repository_error},
    storage::load_conversation,
    types::Conversation,
};

use super::{items, store::BotStore, types::Bot};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SendDestination {
    Home,
    Topic(String),
    Item(i64),
    NewTopic,
}

impl SendDestination {
    pub(super) fn from_args(
        conversation_id: Option<&str>,
        item_number: Option<i64>,
        new_topic: bool,
    ) -> Result<Self, String> {
        match (conversation_id, item_number, new_topic) {
            (None, None, false) => Ok(Self::Home),
            (None, None, true) => Ok(Self::NewTopic),
            (None, Some(number), false) if number > 0 => Ok(Self::Item(number)),
            (Some(id), None, false) if !id.trim().is_empty() => Ok(Self::Topic(id.trim().into())),
            (None, Some(_), false) => Err("事项编号必须为正整数".into()),
            (Some(_), None, false) => Err("接收话题 ID 不能为空".into()),
            _ => Err("conversation_id、item_number 和 new_topic 只能选一种".into()),
        }
    }

    pub(super) fn item_number(&self) -> Option<i64> {
        match self {
            Self::Item(number) => Some(*number),
            _ => None,
        }
    }

    pub(super) fn topic_id(&self) -> Option<&str> {
        match self {
            Self::Topic(id) => Some(id),
            _ => None,
        }
    }
}

pub(super) struct ResolvedDestination {
    pub(super) conversation_id: String,
    pub(super) item_uid: Option<String>,
}

pub(crate) fn validate_binding(target: &Conversation, bot_id: &str) -> Result<(), String> {
    if target.archived || target.bot_id.as_deref() != Some(bot_id) {
        return Err("接收话题已归档或不再属于该 Bot，请选择接收话题".into());
    }
    if is_read_only(target) {
        return Err("该话题为只读，无法投递 Bot 消息".into());
    }
    Ok(())
}

pub(super) fn validate_receiving_topic(
    app: &AppHandle,
    conversation: &Conversation,
    bot_id: &str,
) -> Result<(), String> {
    validate_binding(conversation, bot_id)?;
    if app
        .try_state::<OrchestrationQueue>()
        .is_some_and(|queue| queue.owner(&conversation.id).is_some())
    {
        return Err("受委派的执行会话不能接收 Bot 消息".into());
    }
    Ok(())
}

pub(super) async fn resolve_destination(
    app: &AppHandle,
    store: &BotStore,
    bot_id: &str,
    destination: &SendDestination,
    subject: &str,
) -> Result<ResolvedDestination, String> {
    super::service(app).ensure_available(bot_id)?;
    let (conversation, item_uid) = match destination {
        SendDestination::Home => (super::ensure_home_conversation(app, bot_id).await?, None),
        SendDestination::Topic(id) => (load_conversation(app, id)?, None),
        SendDestination::Item(number) => {
            let item =
                store.with_conn(|conn| items::load_item_by_number(conn, Some(bot_id), *number))?;
            (
                load_conversation(app, &item.conversation_id)?,
                Some(item.uid),
            )
        }
        SendDestination::NewTopic => (
            super::create_bot_topic_conversation(app, bot_id, Some(subject.into())).await?,
            None,
        ),
    };
    validate_receiving_topic(app, &conversation, bot_id)?;
    Ok(ResolvedDestination {
        conversation_id: conversation.id,
        item_uid,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReceivableTopic {
    id: String,
    title: String,
    is_home: bool,
}

pub(super) async fn list_topics(
    app: &AppHandle,
    bot: &Bot,
) -> Result<Vec<ReceivableTopic>, String> {
    let list = repository(app)
        .list(app, 0, usize::MAX, None, None, None)
        .await
        .map_err(repository_error)?;
    let queue = app.try_state::<OrchestrationQueue>();
    let entries = list
        .into_iter()
        .filter(|entry| {
            entry.bot_id.as_deref() == Some(&bot.id)
                && !queue
                    .as_ref()
                    .is_some_and(|queue| queue.owner(&entry.id).is_some())
        })
        .collect::<Vec<_>>();
    let app = app.clone();
    let bot_id = bot.id.clone();
    let home = bot.home_conversation_id.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut topics = entries
            .into_iter()
            .filter_map(|entry| {
                let chat = get_metadata(&app, &entry.id).ok()?;
                validate_binding(&chat, &bot_id).ok()?;
                Some(ReceivableTopic {
                    is_home: home.as_deref() == Some(&chat.id),
                    id: chat.id,
                    title: chat.title,
                })
            })
            .collect::<Vec<_>>();
        topics.sort_by_key(|topic| !topic.is_home);
        topics
    })
    .await
    .map_err(|error| error.to_string())
}
