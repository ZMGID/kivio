use super::*;
use crate::bots::{
    direct::advance,
    store::{direct::DirectDelivery, BotStore},
};
use crate::bots::{
    tools::{execute_bot_tool, BOT_SEND_TOOL},
    types::{BotCreateInput, BotUpdateInput},
    Bots,
};
use crate::chat::{
    commands::ChatSendReservation,
    repository::{repository, ConversationRepository},
};
use crate::chat::{
    orchestration::BOT_EVENT_OWNER, storage::load_conversation, types::Conversation,
};
use crate::state::{test_app_state, AppState};
use serde_json::json;
use std::time::Duration;
use tauri::utils::config::AppDirectoriesOverride;

#[test]
fn direct_delivery_after_restart_reuses_the_saved_input_and_waits_for_unpause() {
    let dir = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(dir.path().join("app")));
    let root = dir.path().join("bot-test");
    let application = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(test_app_state())
        .manage(ConversationRepository::default())
        .manage(OrchestrationQueue::load(&dir.path().join("queue")).unwrap())
        .manage(Bots::load(root.clone()).unwrap())
        .build(context)
        .unwrap();
    let app = application.handle();
    tauri::async_runtime::block_on(async {
        let store = &crate::bots::service(app).store;
        let state = app.state::<AppState>();
        let queue = app.state::<OrchestrationQueue>();
        let author = store
            .create_bot(BotCreateInput {
                name: "Writer".into(),
                ..Default::default()
            })
            .unwrap()
            .0;
        let reader = store
            .create_bot(BotCreateInput {
                name: "Reader".into(),
                ..Default::default()
            })
            .unwrap()
            .0;
        for (bot, id) in [(&author, "conv_writer"), (&reader, "conv_reader")] {
            let chat: Conversation = serde_json::from_value(json!({
                "id":id,"title":bot.name,"bot_id":bot.id,"provider_id":"","model":"","messages":[],
                "created_at":1,"updated_at":1
            }))
            .unwrap();
            repository(app).create(app, chat).await.unwrap();
            store.set_home_conversation_id(&bot.id, id).unwrap();
        }
        let send = |body: &str, key: &str| {
            let args = json!({"action":"send","to":reader.id,"subject":"Mail","body":body,
                "purpose":"question","operation_key":key});
            async move {
                execute_bot_tool(app, "conv_writer", BOT_SEND_TOOL, &args)
                    .await
                    .unwrap()["messageId"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }
        };
        let id = send("Look for an email", "first").await;
        // DB commit without worker notification; reopen the on-disk ledger before delivery.
        let reopened = BotStore::open(root).unwrap();
        let row = || reopened.direct_outbox(&id).unwrap().unwrap();
        let hold = ChatSendReservation::try_acquire(&state, "conv_reader").unwrap();
        advance(app, store, &queue, row()).await.unwrap();
        assert_eq!(
            queue
                .lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{id}"))
                .unwrap()
                .status,
            QueueStatus::Queued
        );
        store
            .update_bot(
                &reader.id,
                BotUpdateInput {
                    paused: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();
        advance(app, store, &queue, row()).await.unwrap();
        assert_eq!(row().message.delivery, DirectDelivery::WaitingPaused);
        drop(hold);
        tokio::time::timeout(Duration::from_secs(5), async {
            while queue
                .lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{id}"))
                .unwrap()
                .status
                .is_pending()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(load_conversation(app, "conv_reader")
            .unwrap()
            .messages
            .is_empty());
        store
            .update_bot(
                &reader.id,
                BotUpdateInput {
                    paused: Some(false),
                    ..Default::default()
                },
            )
            .unwrap();
        advance(app, store, &queue, row()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            while row().message.delivery != DirectDelivery::Delivered {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let saved = load_conversation(app, "conv_reader").unwrap();
        let received = saved.messages.iter().find(|m| m.id == id).unwrap();
        assert_eq!(
            received.bot_direct_message.as_ref().unwrap()["senderBotId"],
            author.id
        );
        // External CLI launch checks the running queue grant after send_reserved has
        // committed the user input and marked the outbox Delivered.
        let cli_queue = OrchestrationQueue::load(&dir.path().join("cli-admission")).unwrap();
        cli_queue
            .save_submission(
                BOT_EVENT_OWNER,
                "conv_reader",
                &row().prompt,
                Some(&format!("bot-peer:{id}")),
                Some(format!("bot:{}", reader.id)),
                QueueStatus::Queued,
                false,
                None,
            )
            .unwrap();
        cli_queue
            .claim_next("conv_reader", Some(&id), Ok(()))
            .unwrap()
            .unwrap();
        assert!(!cli_queue
            .delegated_workspace_only(app, &saved, std::path::Path::new("local-cli"))
            .unwrap());
        // Recreate a crash after the chat commit but before the ledger acknowledgement.
        reopened
            .with_conn(|c| {
                c.execute(
                    "UPDATE bot_dm_outbox SET state='pending' WHERE message_id=?1",
                    [&id],
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
            })
            .unwrap();
        advance(app, store, &queue, row()).await.unwrap();
        assert_eq!(row().message.delivery, DirectDelivery::Delivered);
        assert_eq!(
            load_conversation(app, "conv_reader")
                .unwrap()
                .messages
                .iter()
                .filter(|m| m.id == id)
                .count(),
            1
        );
        assert_eq!(send("Look for an email", "first").await, id);
    });
}
