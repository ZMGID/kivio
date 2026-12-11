use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, MutexGuard},
};

use serde_json::Value;
use tokio::sync::{oneshot, Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

use super::ask_user::{
    take_validated_response, AskUserPromptPayload, AskUserResponseResult, PendingAskUserPrompt,
};

pub(crate) const DELEGATED_RUNTIME_APPROVAL: &str = "authorize_delegated_runtime";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToolApprovalOutcome {
    pub approved: bool,
    pub permission_mode: Option<String>,
    /// 用户点的是「总是允许」（或此前点过、本次由 always-allow 表放行）。外部 CLI 据此把同一
    /// 规则也告诉 CLI 自己（claude `updatedPermissions`、codex `acceptForSession`），否则 CLI
    /// 下次照样来问、只是被 Kivio 这侧静默放行。
    pub always: bool,
}

#[derive(Debug)]
struct PendingSessionConsent {
    run_id: String,
    sender: oneshot::Sender<bool>,
}

#[derive(Debug)]
struct PendingToolApproval {
    conversation_id: String,
    tool_name: String,
    remember: bool,
    sender: oneshot::Sender<ToolApprovalOutcome>,
}

/// Owns the transient user-interaction state for Chat. Maps stay private so callers cannot split
/// validate/take or insert/take transitions across unrelated locks.
#[derive(Default)]
pub(crate) struct ChatInteractionState {
    pending_tool_approvals: Mutex<HashMap<String, PendingToolApproval>>,
    tool_always_allow: Mutex<HashSet<(String, String)>>,
    session_consent: Mutex<HashSet<String>>,
    pending_session_consents: Mutex<HashMap<String, PendingSessionConsent>>,
    consent_prompt_lock: AsyncMutex<()>,
    pending_user_prompts: Mutex<HashMap<String, PendingAskUserPrompt>>,
    answered_ask_user_content: Mutex<HashMap<(String, String), Value>>,
}

impl ChatInteractionState {
    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn has_session_consent(&self, conversation_id: &str) -> bool {
        Self::lock(&self.session_consent).contains(conversation_id)
    }

    pub(crate) fn grant_session_consent(&self, conversation_id: &str) {
        Self::lock(&self.session_consent).insert(conversation_id.to_string());
    }

    pub(crate) fn has_tool_always_allow(&self, conversation_id: &str, tool_name: &str) -> bool {
        Self::lock(&self.tool_always_allow)
            .contains(&(conversation_id.to_string(), tool_name.to_ascii_lowercase()))
    }

    pub(crate) fn grant_tool_always_allow(&self, conversation_id: &str, tool_name: &str) -> bool {
        if tool_name.eq_ignore_ascii_case(DELEGATED_RUNTIME_APPROVAL) {
            return false;
        }
        Self::lock(&self.tool_always_allow)
            .insert((conversation_id.to_string(), tool_name.to_ascii_lowercase()));
        true
    }

    pub(crate) async fn lock_consent_prompt(&self) -> AsyncMutexGuard<'_, ()> {
        self.consent_prompt_lock.lock().await
    }

    pub(crate) fn begin_session_consent(
        &self,
        conversation_id: &str,
        run_id: &str,
    ) -> oneshot::Receiver<bool> {
        let (sender, receiver) = oneshot::channel();
        Self::lock(&self.pending_session_consents).insert(
            conversation_id.to_string(),
            PendingSessionConsent {
                run_id: run_id.to_string(),
                sender,
            },
        );
        receiver
    }

    pub(crate) fn respond_session_consent(
        &self,
        conversation_id: &str,
        granted: bool,
    ) -> Option<String> {
        let pending = Self::lock(&self.pending_session_consents).remove(conversation_id)?;
        let _ = pending.sender.send(granted);
        Some(pending.run_id)
    }

    pub(crate) fn cancel_session_consent(&self, conversation_id: &str) -> Option<String> {
        Self::lock(&self.pending_session_consents)
            .remove(conversation_id)
            .map(|pending| pending.run_id)
    }

    pub(crate) fn begin_tool_approval(
        &self,
        interaction_id: &str,
        conversation_id: &str,
        tool_name: &str,
    ) -> oneshot::Receiver<ToolApprovalOutcome> {
        self.begin_scoped_tool_approval(interaction_id, conversation_id, tool_name, true)
    }

    pub(crate) fn begin_scoped_tool_approval(
        &self,
        interaction_id: &str,
        conversation_id: &str,
        tool_name: &str,
        remember: bool,
    ) -> oneshot::Receiver<ToolApprovalOutcome> {
        let (sender, receiver) = oneshot::channel();
        Self::lock(&self.pending_tool_approvals).insert(
            interaction_id.to_string(),
            PendingToolApproval {
                conversation_id: conversation_id.to_string(),
                tool_name: tool_name.to_string(),
                remember,
                sender,
            },
        );
        receiver
    }

    pub(crate) fn respond_tool_approval(
        &self,
        interaction_id: &str,
        outcome: ToolApprovalOutcome,
        always: bool,
    ) -> bool {
        let Some(pending) = Self::lock(&self.pending_tool_approvals).remove(interaction_id) else {
            return false;
        };
        let always = outcome.approved
            && always
            && pending.remember
            && self.grant_tool_always_allow(&pending.conversation_id, &pending.tool_name);
        let _ = pending
            .sender
            .send(ToolApprovalOutcome { always, ..outcome });
        true
    }

    pub(crate) fn cancel_tool_approval(&self, interaction_id: &str) -> bool {
        Self::lock(&self.pending_tool_approvals)
            .remove(interaction_id)
            .is_some()
    }

    pub(crate) fn begin_user_prompt(
        &self,
        interaction_id: &str,
        run_id: &str,
        prompt: AskUserPromptPayload,
    ) -> oneshot::Receiver<AskUserResponseResult> {
        let (sender, receiver) = oneshot::channel();
        Self::lock(&self.pending_user_prompts).insert(
            interaction_id.to_string(),
            PendingAskUserPrompt {
                run_id: run_id.to_string(),
                prompt,
                sender,
            },
        );
        receiver
    }

    /// Validate and claim a prompt under the same lock. Validation failure leaves it pending;
    /// success sends exactly one response and removes it before any observer can claim it again.
    pub(crate) fn respond_user_prompt(
        &self,
        interaction_id: &str,
        response: AskUserResponseResult,
    ) -> Result<String, String> {
        self.respond_question(interaction_id, None, response)
    }

    pub(crate) fn respond_question(
        &self,
        interaction_id: &str,
        authorized_run: Option<&str>,
        response: AskUserResponseResult,
    ) -> Result<String, String> {
        let mut prompts = Self::lock(&self.pending_user_prompts);
        if let Some(run) = authorized_run {
            if !prompts
                .get(interaction_id)
                .is_some_and(|p| p.run_id == run && !p.prompt.questions.iter().any(|q| q.is_secret))
            {
                return Err("No accessible question with this id in the active turn".into());
            }
        }
        let (pending, response) = take_validated_response(&mut prompts, interaction_id, response)?;
        drop(prompts);
        let run_id = pending.run_id;
        let _ = pending.sender.send(response);
        Ok(run_id)
    }

    pub(crate) fn cancel_user_prompt(&self, interaction_id: &str) -> Option<String> {
        Self::lock(&self.pending_user_prompts)
            .remove(interaction_id)
            .map(|pending| pending.run_id)
    }

    pub(crate) fn is_public_question_pending(&self, interaction_id: &str) -> bool {
        Self::lock(&self.pending_user_prompts)
            .get(interaction_id)
            .is_some_and(|pending| !pending.prompt.questions.iter().any(|q| q.is_secret))
    }

    pub(crate) fn questions_for_run(&self, run: &str) -> Vec<serde_json::Value> {
        Self::lock(&self.pending_user_prompts)
            .iter()
            .filter(|(_, pending)| pending.run_id == run && !pending.prompt.questions.iter().any(|q|q.is_secret))
            .map(|(id, pending)| serde_json::json!({"id":id,"title":pending.prompt.title,"questions":pending.prompt.questions}))
            .collect()
    }

    pub(crate) fn forget_tool_interactions(&self, interaction_ids: &[String]) {
        {
            let mut approvals = Self::lock(&self.pending_tool_approvals);
            for id in interaction_ids {
                approvals.remove(id);
            }
        }
        {
            let mut prompts = Self::lock(&self.pending_user_prompts);
            for id in interaction_ids {
                prompts.remove(id);
            }
        }
    }

    pub(crate) fn remember_answered_ask_user(
        &self,
        run_id: &str,
        tool_call_id: String,
        content: Value,
    ) {
        Self::lock(&self.answered_ask_user_content)
            .insert((run_id.to_string(), tool_call_id), content);
    }

    pub(crate) fn take_answered_ask_user(&self, run_id: &str, tool_call_id: &str) -> Option<Value> {
        Self::lock(&self.answered_ask_user_content)
            .remove(&(run_id.to_string(), tool_call_id.to_string()))
    }

    pub(crate) fn forget_answered_ask_user(&self, run_id: &str) {
        Self::lock(&self.answered_ask_user_content).retain(|(run, _), _| run != run_id);
    }

    pub(crate) fn forget_conversation(&self, conversation_id: &str) {
        Self::lock(&self.session_consent).remove(conversation_id);
        Self::lock(&self.tool_always_allow)
            .retain(|(conversation, _)| conversation != conversation_id);
        Self::lock(&self.pending_session_consents).remove(conversation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ask_user::{
        AskUserAnswer, AskUserOption, AskUserQuestion, ASK_USER_PHASE_ANSWERED,
    };

    fn prompt() -> AskUserPromptPayload {
        AskUserPromptPayload {
            title: None,
            questions: vec![AskUserQuestion {
                is_secret: false,
                id: "choice".into(),
                prompt: "Choose".into(),
                options: vec![
                    AskUserOption {
                        id: "a".into(),
                        label: "A".into(),
                        description: None,
                    },
                    AskUserOption {
                        id: "b".into(),
                        label: "B".into(),
                        description: None,
                    },
                ],
                allow_multiple: false,
                allow_custom: false,
                required: true,
                default_value: None,
                value_schema: None,
            }],
        }
    }

    #[tokio::test]
    async fn invalid_user_response_retains_pending_then_success_claims_exactly_once() {
        let state = ChatInteractionState::default();
        let receiver = state.begin_user_prompt("tool-1", "run-1", prompt());
        let invalid = AskUserResponseResult {
            phase: ASK_USER_PHASE_ANSWERED.into(),
            answers: HashMap::new(),
        };
        assert!(state.respond_user_prompt("tool-1", invalid).is_err());
        assert!(state.questions_for_run("another-run").is_empty());
        let mut private = prompt();
        private.questions[0].is_secret = true;
        let _private_receiver = state.begin_user_prompt("private", "run-1", private);
        assert_eq!(state.questions_for_run("run-1").len(), 1);

        let valid = AskUserResponseResult {
            phase: ASK_USER_PHASE_ANSWERED.into(),
            answers: HashMap::from([(
                "choice".into(),
                AskUserAnswer {
                    selected_option_ids: vec!["a".into()],
                    custom_text: None,
                },
            )]),
        };
        assert!(state
            .respond_question("tool-1", Some("another-run"), valid.clone())
            .is_err());
        assert!(state
            .respond_question("private", Some("run-1"), valid.clone())
            .is_err());
        assert_eq!(
            state.respond_user_prompt("tool-1", valid.clone()).unwrap(),
            "run-1"
        );
        assert_eq!(receiver.await.unwrap(), valid);
        assert!(state.respond_user_prompt("tool-1", valid).is_err());
    }

    #[tokio::test]
    async fn approval_and_consent_are_taken_once() {
        let state = ChatInteractionState::default();
        let approval = state.begin_tool_approval("tool-1", "conv-1", "Write");
        let outcome = ToolApprovalOutcome {
            approved: true,
            permission_mode: Some("default".into()),
            always: false,
        };
        assert!(state.respond_tool_approval("tool-1", outcome.clone(), true));
        assert_eq!(
            approval.await.unwrap(),
            ToolApprovalOutcome {
                always: true,
                ..outcome
            }
        );
        assert!(state.has_tool_always_allow("conv-1", "write"));
        assert!(!state.respond_tool_approval("tool-1", ToolApprovalOutcome::default(), false));

        let consent = state.begin_session_consent("conv-1", "run-1");
        assert_eq!(
            state.respond_session_consent("conv-1", true).as_deref(),
            Some("run-1")
        );
        assert!(consent.await.unwrap());
        assert!(state.respond_session_consent("conv-1", false).is_none());
    }

    #[tokio::test]
    async fn delegated_runtime_approval_cannot_be_remembered_for_another_child() {
        let state = ChatInteractionState::default();
        let pending = state.begin_tool_approval("approval", "parent", DELEGATED_RUNTIME_APPROVAL);
        let allow_once = ToolApprovalOutcome {
            approved: true,
            ..Default::default()
        };
        assert!(state.respond_tool_approval("approval", allow_once.clone(), true));
        assert_eq!(pending.await.unwrap(), allow_once);
        assert!(!state.has_tool_always_allow("parent", DELEGATED_RUNTIME_APPROVAL));
    }

    #[tokio::test]
    async fn retired_interaction_cannot_claim_or_withdraw_a_later_request() {
        let state = ChatInteractionState::default();
        let retired = state.begin_tool_approval("first-interaction", "conv-1", "Write");
        state.forget_tool_interactions(&["first-interaction".into()]);
        assert!(retired.await.is_err());

        let fresh = state.begin_tool_approval("next-interaction", "conv-1", "Write");
        state.forget_tool_interactions(&["first-interaction".into()]);
        assert!(!state.respond_tool_approval(
            "first-interaction",
            ToolApprovalOutcome::default(),
            false,
        ));
        assert!(state.respond_tool_approval(
            "next-interaction",
            ToolApprovalOutcome {
                approved: true,
                ..Default::default()
            },
            false,
        ));
        assert!(fresh.await.unwrap().approved);
    }

    #[test]
    fn repeated_tool_ids_keep_separate_run_answers() {
        let state = ChatInteractionState::default();
        let first = serde_json::json!({"answer": "A"});
        let second = serde_json::json!({"answer": "B"});
        state.remember_answered_ask_user("first-run", "same-tool".into(), first.clone());
        state.remember_answered_ask_user("second-run", "same-tool".into(), second.clone());

        assert_eq!(
            state.take_answered_ask_user("first-run", "same-tool"),
            Some(first)
        );
        state.remember_answered_ask_user("first-run", "same-tool".into(), serde_json::Value::Null);
        state.forget_answered_ask_user("first-run");
        assert_eq!(state.take_answered_ask_user("first-run", "same-tool"), None);
        assert_eq!(
            state.take_answered_ask_user("second-run", "same-tool"),
            Some(second)
        );
    }
}
