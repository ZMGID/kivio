use super::error::AgentFailure;
use super::{
    history::RuntimeMessage,
    loop_::{LoopEnv, RunState},
    session::{ContextReason, ContextSnapshot, ContextUpdate, SessionPolicy},
};
use crate::model::ModelTool;

pub(crate) async fn maybe_compact_send_view(
    env: &LoopEnv<'_>,
    state: &mut RunState,
    tools: &[ModelTool],
    session: &mut dyn SessionPolicy,
) -> Result<Vec<RuntimeMessage>, AgentFailure> {
    compact_send_view(env, state, false, tools, session).await
}

pub(crate) async fn compact_send_view(
    env: &LoopEnv<'_>,
    state: &mut RunState,
    force: bool,
    tools: &[ModelTool],
    session: &mut dyn SessionPolicy,
) -> Result<Vec<RuntimeMessage>, AgentFailure> {
    let preparation = session.prepare_context(
        if force {
            ContextReason::Overflow
        } else {
            ContextReason::BeforeRequest
        },
        ContextSnapshot {
            history: state.history.context(),
            tools,
            last_step_usage: state.last_step_usage.as_ref(),
            runtime_len_at_last_call: state.runtime_len_at_last_call,
            initial_anchor_valid: state.initial_anchor_valid,
            completed_tool_rounds: state.completed_tool_rounds,
        },
        env.host.control.clone(),
        env.host,
    );
    let prepared = tokio::select! {
        biased;
        _ = env.host.control.wait_inactive() => {
            session.context_rejected("interrupted", env.host);
            return Ok(state.history.context().to_vec());
        }
        prepared = preparation => prepared.map_err(AgentFailure::hook("prepare_context"))?,
    };
    if !env.host.control.active() {
        session.context_rejected("interrupted", env.host);
        return Ok(state.history.context().to_vec());
    }
    state.compaction_blocked |= prepared.blocked;
    match prepared.update {
        None => {}
        Some(ContextUpdate::SendView(history)) => {
            if let Err(error) = state.history.reset_context(history) {
                session.context_rejected("failed", env.host);
                return Err(AgentFailure::hook("prepare_context")(error));
            }
            super::session::PolicyProgress::context_reset(env.host, None);
            state.last_step_usage = None;
            state.initial_anchor_valid = false;
        }
        Some(ContextUpdate::Compacted(plan)) => {
            let mut candidate = state.history.clone();
            if let Err(error) = candidate.compact(plan) {
                session.context_rejected("failed", env.host);
                return Err(AgentFailure::hook("prepare_context")(error));
            }
            match env
                .host
                .checkpoint_runtime(
                    &env.config.conversation_id,
                    &env.config.run_id,
                    &state.history,
                    false,
                )
                .await
            {
                Ok(()) => (),
                Err(error) => {
                    session.context_rejected("failed", env.host);
                    return Err(AgentFailure::host("checkpoint_runtime")(error));
                }
            };
            if !env.host.control.active() {
                session.context_rejected("interrupted", env.host);
                return Ok(state.history.context().to_vec());
            }
            if let Err(error) = session
                .checkpoint_compaction(&candidate, env.host.control.identity(), env.host.host)
                .await
            {
                session.context_rejected("failed", env.host);
                return Err(AgentFailure::host("checkpoint_compaction")(error));
            }
            state.history = candidate;
            state.compacted = true;
            state.last_step_usage = None;
            state.initial_anchor_valid = false;
            let (inputs, blocked) = tokio::select! {
                biased;
                _ = env.host.control.wait_inactive() => (Vec::new(), false),
                applied = session.context_applied(state.history.context(), env.host.control.clone(), env.host) => applied,
            };
            if !env.host.control.active() {
                return Ok(state.history.context().to_vec());
            }
            state.history.extend(inputs);
            state.compaction_blocked |= blocked;
        }
    }
    if !state.compaction_blocked && env.host.control.active() {
        if let Some(round) = state.open_steering_round {
            if super::steering::inject_steering_messages(env, state, round, session).await? {
                state.open_steering_round = None;
            }
        }
    }
    Ok(state.history.context().to_vec())
}
