//! Talking to a shared model from the app on this computer (the AI menu's Chat).
//!
//! `POST /v1/jobs/{id}/service/chat` sends the conversation to the model server of a service
//! job and passes its answer on as it is generated (server-sent events, the OpenAI format).
//! The request travels like a forwarded connection: over the group's encrypted peer streams,
//! or straight into the sandbox when this computer runs the model, after the same access
//! check. No port is opened on this computer for it, so no other program here can use it.
//! Nothing of a conversation is stored or logged by the agent.
//!
//! When the app stops reading (Stop, or the window closed), the connection to the model
//! closes and the model server ends that answer.

use crate::api::AppError;
use crate::state::Shared;
use crate::tunnel;
use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use nc_core::JobId;
use serde::{Deserialize, Serialize};

/// The model server reads at most 4 MiB; a conversation is far smaller.
pub const REQUEST_LIMIT: usize = 4 * 1024 * 1024;
/// Error bodies of the model server are read up to this.
const ERROR_LIMIT: usize = 64 * 1024;

#[derive(Debug, Deserialize)]
pub struct ChatRequest {
    messages: Vec<Message>,
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(default)]
    max_tokens: Option<u32>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Message {
    role: Role,
    content: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    System,
    User,
    Assistant,
}

/// The request in the OpenAI format, always streamed, with the token counts at the end.
fn body(model: &str, req: &ChatRequest) -> serde_json::Value {
    let mut v = serde_json::json!({
        "model": model,
        "messages": req.messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if let Some(t) = req.temperature {
        v["temperature"] = t.into();
    }
    if let Some(n) = req.max_tokens {
        v["max_tokens"] = n.into();
    }
    v
}

/// The message of an OpenAI-format error, or the body's first line.
fn error_message(body: &[u8]) -> String {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| Some(v.get("error")?.get("message")?.as_str()?.to_string()))
        .unwrap_or_else(|| {
            let text = String::from_utf8_lossy(body);
            text.lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(300)
                .collect()
        })
}

pub async fn chat(
    State(s): State<Shared>,
    Path(id): Path<uuid::Uuid>,
    Json(req): Json<ChatRequest>,
) -> Result<Response, AppError> {
    if req.messages.is_empty() {
        return Err(AppError::invalid("There is no message to send."));
    }
    let view = tunnel::job_view(&s, JobId(id)).await?;
    let model = view
        .name
        .strip_prefix("Model: ")
        .filter(|_| view.spec.service.is_some())
        .ok_or_else(|| AppError::invalid("That job is not a shared AI model."))?;
    let payload = serde_json::to_vec(&body(model, &req)).map_err(anyhow::Error::from)?;
    let request = hyper::Request::post("/v1/chat/completions")
        .header(header::HOST, "localhost")
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, payload.len())
        .body(Body::from(payload))
        .map_err(anyhow::Error::from)?;
    let answer = tunnel::request(&s, &view, request).await?;
    let status = answer.status();
    let streamed = Body::new(answer.into_body());
    if status.is_success() {
        return Ok((
            [
                (header::CONTENT_TYPE, "text/event-stream"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            streamed,
        )
            .into_response());
    }
    let body = axum::body::to_bytes(streamed, ERROR_LIMIT)
        .await
        .unwrap_or_default();
    let message = error_message(&body);
    Err(if status == StatusCode::BAD_REQUEST {
        AppError::invalid(message)
    } else {
        AppError::unavailable(format!("The model answered {status}: {message}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_is_streamed_and_holds_only_what_the_app_may_set() {
        let req: ChatRequest = serde_json::from_value(serde_json::json!({
            "messages": [{ "role": "system", "content": "Be brief." }, { "role": "user", "content": "Hi" }],
            "temperature": 0.5, "max_tokens": 64, "stream": false, "model": "other", "n": 9,
        }))
        .unwrap();
        assert_eq!(
            body("acme/chat", &req),
            serde_json::json!({
                "model": "acme/chat",
                "messages": [{ "role": "system", "content": "Be brief." }, { "role": "user", "content": "Hi" }],
                "stream": true, "stream_options": { "include_usage": true },
                "temperature": 0.5, "max_tokens": 64,
            })
        );
        assert!(
            serde_json::from_value::<ChatRequest>(
                serde_json::json!({ "messages": [{ "role": "tool", "content": "x" }] })
            )
            .is_err()
        );
    }

    #[test]
    fn errors_of_the_model_server_are_passed_on_in_words() {
        assert_eq!(
            error_message(br#"{"error":{"message":"the prompt has 9000 tokens"}}"#),
            "the prompt has 9000 tokens"
        );
        assert_eq!(error_message(b"Bad Gateway\nmore"), "Bad Gateway");
        assert_eq!(error_message(b""), "");
    }
}
