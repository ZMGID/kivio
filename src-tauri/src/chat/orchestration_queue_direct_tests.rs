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
    agent::loop_::tests::{test_provider, MockModelServer, MockResponse},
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
        .manage(crate::scheduled_tasks::ScheduledTasks::load(dir.path().join("schedules")).unwrap())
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
        for (id, bot_id, archived) in [
            ("conv_reader_topic", &reader.id, false),
            ("conv_reader_archived", &reader.id, true),
            ("conv_writer_topic", &author.id, false),
        ] {
            let chat = serde_json::from_value(json!({
                "id":id,"title":id,"bot_id":bot_id,"archived":archived,
                "provider_id":"","model":"","messages":[],"created_at":1,"updated_at":1
            }))
            .unwrap();
            repository(app).create(app, chat).await.unwrap();
        }
        let discovered = execute_bot_tool(
            app,
            "conv_writer",
            BOT_SEND_TOOL,
            &json!({
                "action": "chats", "to": reader.id
            }),
        )
        .await
        .unwrap();
        let available = discovered["conversations"].as_array().unwrap();
        assert_eq!(
            available
                .iter()
                .map(|topic| topic["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["conv_reader", "conv_reader_topic"]
        );
        let mut routed = json!({
            "action":"send","to":reader.id,"subject":"Topic mail","body":"Work in the existing topic",
            "purpose":"question","operation_key":"topic-delivery","conversation_id":"conv_writer_topic"
        });
        assert!(execute_bot_tool(app, "conv_writer", BOT_SEND_TOOL, &routed)
            .await
            .is_err());
        routed["conversation_id"] = json!("conv_reader_topic");
        let receipt = execute_bot_tool(app, "conv_writer", BOT_SEND_TOOL, &routed)
            .await
            .unwrap();
        assert_eq!(receipt["targetConversationId"], "conv_reader_topic");
        let topic_message = receipt["messageId"].as_str().unwrap();
        assert_eq!(
            store
                .direct_outbox(topic_message)
                .unwrap()
                .unwrap()
                .message
                .target_conversation_id,
            "conv_reader_topic"
        );

        let new_question = json!({
            "action":"send","to":reader.id,"subject":"Fresh question","body":"Start with a clean topic",
            "purpose":"question","operation_key":"fresh-question","new_topic":true
        });
        let fresh = execute_bot_tool(app, "conv_writer", BOT_SEND_TOOL, &new_question)
            .await
            .unwrap();
        let new_topic_id = fresh["targetConversationId"].as_str().unwrap();
        let new_topic = load_conversation(app, new_topic_id).unwrap();
        assert_eq!(new_topic.bot_id.as_deref(), Some(reader.id.as_str()));
        assert_eq!(new_topic.title, "Fresh question");
        assert_ne!(new_topic_id, "conv_reader");
        assert_eq!(
            execute_bot_tool(app, "conv_writer", BOT_SEND_TOOL, &new_question)
                .await
                .unwrap()["messageId"],
            fresh["messageId"]
        );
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
            while !row().message.round_finished {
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

        // Retrying an already-delivered message whose recipient turn failed re-runs the turn
        // on the existing user message without duplicating it in the recipient conversation.
        let mut page = store
            .direct_page(&crate::bots::store::direct::DirectPageQuery {
                bot_id: author.id.clone(),
                peer_bot_id: reader.id.clone(),
                thread_id: None,
                message_id: Some(id.clone()),
                before: None,
                after: None,
                limit: Some(1),
            })
            .unwrap();
        crate::bots::direct::enrich_page(app, &mut page);
        assert!(page.messages[0].can_retry);
        let first_attempt = queue
            .lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{id}"))
            .unwrap();
        assert_eq!(first_attempt.status, QueueStatus::Failed);
        assert_eq!(
            first_attempt.error.as_deref(),
            Some("Chat provider not found")
        );

        let answer = "The email arrived.";
        let model = MockModelServer::start(vec![MockResponse::Sse(vec![
            json!({"choices":[{"delta":{"content":answer},"finish_reason":"stop"}]}).to_string(),
            "[DONE]".into(),
        ])]);
        let provider = test_provider(&model.base_url);
        let provider_id = provider.id.clone();
        state.update_settings_for_test(|settings| {
            settings.providers = vec![provider];
            settings.chat_completion_notifications = false;
        });
        repository(app)
            .mutate(app, "conv_reader", move |chat| {
                chat.provider_id = provider_id;
                chat.model = "test-model".into();
                Ok(())
            })
            .await
            .unwrap();

        crate::bots::commands::bot_dm_retry(app.clone(), author.id.clone(), id.clone())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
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
        let attempt = queue
            .lookup_request(BOT_EVENT_OWNER, &format!("bot-peer:{id}"))
            .unwrap();
        assert_eq!(
            attempt.status,
            QueueStatus::Completed,
            "{:?}",
            attempt.error
        );
        assert_eq!(attempt.response.as_deref(), Some(answer));
        let requests = model.captured_bodies();
        assert_eq!(requests.len(), 1);
        let request: serde_json::Value = serde_json::from_str(&requests[0]).unwrap();
        assert_eq!(
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "user"
                    && m["content"].to_string().contains("Look for an email"))
                .count(),
            1
        );
        let chat = load_conversation(app, "conv_reader").unwrap();
        assert_eq!(chat.messages.iter().filter(|m| m.id == id).count(), 1);
        assert!(chat
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.content == answer));
        // Wait for the ledger acknowledgement following the queue commit.
        tokio::time::timeout(Duration::from_secs(5), async {
            while !row().message.round_finished {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(row().message.error, attempt.error);

        // Old ledgers sometimes contain only the delivery acknowledgement for a terminal queue job.
        queue.release_finished_direct_attempt(&id).unwrap();
        queue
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
        queue
            .claim_next("conv_reader", Some(&id), Ok(()))
            .unwrap()
            .unwrap();
        queue
            .finish_turn("conv_reader", &id, AutomationTurnOutcome::Interrupted)
            .unwrap();
        store
            .direct_clear_round(&id, row().message.binding_version)
            .unwrap();
        repository(app)
            .mutate(app, "conv_reader", |latest| {
                latest.messages.push(
                    serde_json::from_value(json!({
                        "id": "msg_later", "role": "user", "content": "Later question", "timestamp": 2
                    }))
                    .unwrap(),
                );
                Ok(())
            })
            .await
            .unwrap();
        page.messages[0] = row().message;
        crate::bots::direct::enrich_page(app, &mut page);
        assert!(page.messages[0].round_finished);
        assert_eq!(
            page.messages[0].error.as_deref(),
            Some("接收方回合已中断：The chat turn stopped")
        );
        assert!(!page.messages[0].can_retry);
        assert!(
            crate::bots::commands::bot_dm_retry(app.clone(), author.id.clone(), id.clone())
                .await
                .is_err()
        );
    });
}

#[test]
fn bot_send_creates_bots_dispatches_initial_work_and_enforces_caller_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut context = tauri::test::mock_context(tauri::test::noop_assets());
    context.config_mut().app.app_directories_override =
        Some(AppDirectoriesOverride::Root(dir.path().join("app")));
    let root = dir.path().join("bot-create-test");
    let application = tauri::Builder::<tauri::Wry>::default()
        .any_thread()
        .manage(test_app_state())
        .manage(ConversationRepository::default())
        .manage(OrchestrationQueue::load(&dir.path().join("queue")).unwrap())
        .manage(Bots::load(root).unwrap())
        .build(context)
        .unwrap();
    let app = application.handle();
    tauri::async_runtime::block_on(async {
        let store = &crate::bots::service(app).store;

        // 1. 0 Bots exist: ordinary Agent & writable MCP sessions mount `bot_send`, while pure Chat does not.
        let agent_chat: Conversation = serde_json::from_value(json!({
            "id": "conv_ordinary_agent",
            "title": "日常工作对话",
            "provider_id": "",
            "model": "",
            "messages": [{"id": "msg_u1", "role": "user", "content": "创建一个代码审查 Bot 去检查模块边界", "timestamp": 1}],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        repository(app).create(app, agent_chat).await.unwrap();

        let pure_chat: Conversation = serde_json::from_value(json!({
            "id": "conv_pure_chat",
            "title": "纯问答",
            "agent_runtime": {"kind": "chat"},
            "provider_id": "",
            "model": "",
            "messages": [],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        repository(app).create(app, pure_chat).await.unwrap();

        let plan_chat: Conversation = serde_json::from_value(json!({
            "id": "conv_plan_mode",
            "title": "规划对话",
            "agent_plan_state": {"mode": "plan"},
            "provider_id": "",
            "model": "",
            "messages": [],
            "created_at": 1,
            "updated_at": 1
        }))
        .unwrap();
        repository(app).create(app, plan_chat).await.unwrap();

        let mut agent_tools = Vec::new();
        crate::bots::tools::append_tools(app, "conv_ordinary_agent", false, &mut agent_tools);
        assert_eq!(agent_tools.len(), 1);
        assert_eq!(agent_tools[0].name, BOT_SEND_TOOL);

        let mut pure_chat_tools = Vec::new();
        crate::bots::tools::append_tools(app, "conv_pure_chat", false, &mut pure_chat_tools);
        assert!(pure_chat_tools.is_empty());

        let mcp_defs =
            crate::bots::tools::mcp_definitions_for_conversation(app, "conv_ordinary_agent", true);
        assert_eq!(mcp_defs.len(), 1);
        assert_eq!(mcp_defs[0]["name"], BOT_SEND_TOOL);

        // 2. Plan mode allows read-only `templates` lookup, but rejects `create`.
        let templates_out = execute_bot_tool(
            app,
            "conv_plan_mode",
            BOT_SEND_TOOL,
            &json!({ "action": "templates" }),
        )
        .await
        .unwrap();
        assert!(!templates_out["templates"].as_array().unwrap().is_empty());
        assert!(execute_bot_tool(
            app,
            "conv_plan_mode",
            BOT_SEND_TOOL,
            &json!({ "action": "create", "name": "PlanBot" })
        )
        .await
        .is_err());

        // Pure Chat mode also rejects `create`.
        assert!(execute_bot_tool(
            app,
            "conv_pure_chat",
            BOT_SEND_TOOL,
            &json!({ "action": "create", "name": "ChatBot" })
        )
        .await
        .is_err());

        // 3. Ordinary Agent conversation creates a Bot WITH initial `task`:
        //    skips first-run icebreaker (`first_run == false`), writes SOUL.md, and dispatches work immediately.
        let created_with_task = execute_bot_tool(
            app,
            "conv_ordinary_agent",
            BOT_SEND_TOOL,
            &json!({
                "action": "create",
                "name": "架构审查员",
                "template_id": "pr-reviewer",
                "include_schedules": false,
                "task": "请审查 architecture-boundaries.json 并输出风险摘要"
            }),
        )
        .await
        .unwrap();
        assert_eq!(created_with_task["receiptKind"], "bot_created");
        assert_eq!(created_with_task["status"], "created_and_dispatched");
        let reviewer_id = created_with_task["bot"]["id"].as_str().unwrap().to_string();
        let reviewer_home = created_with_task["bot"]["homeConversationId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            created_with_task["delivery"]["targetConversationId"],
            reviewer_home
        );
        assert_eq!(created_with_task["delivery"]["purpose"], "handoff");

        let reviewer_bot = store.get_bot(&reviewer_id).unwrap();
        assert!(
            !reviewer_bot.first_run,
            "creating a Bot with initial task must skip first-run icebreaker"
        );
        let soul = store.read_soul_document(&reviewer_id).unwrap();
        assert!(soul.content.contains("架构审查员"));

        // 4. Creating a second Bot WITHOUT initial task preserves `first_run == true` and picks a distinct look.
        let created_idle = execute_bot_tool(
            app,
            "conv_ordinary_agent",
            BOT_SEND_TOOL,
            &json!({
                "action": "create",
                "name": "日常小助手",
                "role": "负责整理每日会议纪要与待办清单"
            }),
        )
        .await
        .unwrap();
        assert_eq!(created_idle["status"], "created");
        let helper_id = created_idle["bot"]["id"].as_str().unwrap().to_string();
        let helper_bot = store.get_bot(&helper_id).unwrap();
        assert!(helper_bot.first_run);
        assert_ne!(
            (&reviewer_bot.avatar, &reviewer_bot.color),
            (&helper_bot.avatar, &helper_bot.color),
            "programmatically created Bots should automatically receive distinct looks"
        );

        // 5. Existing Master Bot creates a specialized Bot with initial task + idempotent `operation_key` retry.
        let master_created = execute_bot_tool(
            app,
            &reviewer_home,
            BOT_SEND_TOOL,
            &json!({
                "action": "create",
                "name": "数据绘图师",
                "task": "统计近 7 天构建耗时趋势",
                "operation_key": "create-chart-bot-1"
            }),
        )
        .await
        .unwrap();
        assert_eq!(master_created["status"], "created_and_dispatched");
        let dm_id = master_created["messageId"].as_str().unwrap().to_string();
        let chart_bot_id = master_created["bot"]["id"].as_str().unwrap().to_string();
        assert!(!store.get_bot(&chart_bot_id).unwrap().first_run);
        assert!(store
            .read_soul_summary_cached(&store.get_bot(&chart_bot_id).unwrap())
            .is_some());

        // Retrying with the exact same `operation_key` returns the same receipt instead of duplicate-name error.
        let master_retry = execute_bot_tool(
            app,
            &reviewer_home,
            BOT_SEND_TOOL,
            &json!({
                "action": "create",
                "name": "数据绘图师",
                "task": "统计近 7 天构建耗时趋势",
                "operation_key": "create-chart-bot-1"
            }),
        )
        .await
        .unwrap();
        assert_eq!(master_retry["bot"]["id"], chart_bot_id);
        assert_eq!(master_retry["messageId"], dm_id);

        // 6. Voice Orchestrator creates a Bot and dispatches initial work directly to its Home Chat.
        let voice_created = crate::bots::tools::execute_voice_bot_tool(
            app,
            &json!({
                "action": "create",
                "name": "语音速记员",
                "task": "把刚收到的产品需求拆成三条待办事项"
            }),
        )
        .await
        .unwrap();
        assert_eq!(voice_created["status"], "created_and_dispatched");
        let voice_bot_id = voice_created["bot"]["id"].as_str().unwrap();
        assert!(!store.get_bot(voice_bot_id).unwrap().first_run);
        assert_eq!(
            voice_created["delivery"]["thread_id"],
            voice_created["bot"]["homeConversationId"]
        );
    });
}
