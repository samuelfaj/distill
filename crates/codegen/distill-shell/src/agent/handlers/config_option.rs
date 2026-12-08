use agent_client_protocol::{self as acp};

use crate::agent::handlers::model_switch::{self, ConfigNotice};
use crate::agent::mvp_agent::MvpAgent;
use crate::agent::session_config::{
    CONFIG_ID_EXECUTION_MODE, CONFIG_ID_MODEL, CONFIG_ID_REASONING_EFFORT, CONFIG_ID_WORKER_EFFORT,
    CONFIG_ID_WORKER_MODEL, EXECUTION_MODE_CHOICES,
};
use crate::extensions::{
    session_ultracode,
    session_worker_model::{self, WorkerUpdate},
};

pub(crate) async fn apply(
    agent: &MvpAgent,
    args: acp::SetSessionConfigOptionRequest,
) -> Result<acp::SetSessionConfigOptionResponse, acp::Error> {
    let acp::SetSessionConfigOptionRequest {
        session_id,
        config_id,
        value,
        ..
    } = args;

    match config_id.0.as_ref() {
        CONFIG_ID_MODEL => {
            let value_id = value.as_value_id().ok_or_else(|| {
                acp::Error::invalid_params().data("model requires a string value")
            })?;
            let request = acp::SetSessionModelRequest::new(
                session_id.clone(),
                acp::ModelId::new(value_id.0.clone()),
            );
            agent.set_model_gated(request).await?;
        }
        CONFIG_ID_REASONING_EFFORT => {
            let value_id = value.as_value_id().ok_or_else(|| {
                acp::Error::invalid_params().data("reasoning_effort requires a string value")
            })?;
            // The selector is resolved inside `apply_reasoning_effort` under the config lock, so
            // it is validated against the model the effort will actually run on.
            model_switch::apply_reasoning_effort(
                agent,
                session_id.clone(),
                value_id.0.as_ref(),
                ConfigNotice::Send,
            )
            .await?;
        }
        CONFIG_ID_EXECUTION_MODE => {
            let value_id = value.as_value_id().ok_or_else(|| {
                acp::Error::invalid_params().data("execution_mode requires a string value")
            })?;
            let choice = EXECUTION_MODE_CHOICES
                .into_iter()
                .find(|choice| choice.id() == value_id.0.as_ref())
                .ok_or_else(|| {
                    acp::Error::invalid_params()
                        .data(format!("unknown execution mode: {}", value_id.0))
                })?;
            session_ultracode::set_choice(agent, &session_id, choice).await?;
        }
        CONFIG_ID_WORKER_MODEL | CONFIG_ID_WORKER_EFFORT => {
            let value_id = value.as_value_id().ok_or_else(|| {
                acp::Error::invalid_params()
                    .data(format!("{} requires a string value", config_id.0))
            })?;
            let update = if config_id.0.as_ref() == CONFIG_ID_WORKER_MODEL {
                WorkerUpdate::Model(value_id.0.as_ref())
            } else {
                WorkerUpdate::Effort(value_id.0.as_ref())
            };
            session_worker_model::set_worker(agent, &session_id, update).await?;
        }
        other => {
            return Err(
                acp::Error::invalid_params().data(format!("unknown config option: {other}"))
            );
        }
    }

    let options = agent.acp_config_options_for_session(&session_id).await;
    Ok(acp::SetSessionConfigOptionResponse::new(options))
}
