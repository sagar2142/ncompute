//! Chat with a shared model: the answer reaches the window while it is generated.
//!
//! `agent_request` returns a whole answer, so a chat has its own command. It still talks to
//! the local agent only (`POST /v1/jobs/{id}/service/chat`), and the agent token stays here.

use crate::{UiError, endpoint};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tauri::ipc::Channel;
use tokio::sync::Notify;

/// The answers being read, by the window's own number for them, to stop one.
#[derive(Default)]
pub(crate) struct Running(Mutex<HashMap<u32, Arc<Notify>>>);

/// A job id as it stands in a path.
fn valid_job(id: &str) -> bool {
    id.len() == 36 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

/// Whole lines of `buffer` (kept: what follows the last line end). The bytes of a character
/// split between two reads stay together, because a line end is never part of one.
fn take_lines(buffer: &mut Vec<u8>) -> Option<String> {
    let end = buffer.iter().rposition(|b| *b == b'\n')? + 1;
    let rest = buffer.split_off(end);
    let lines = std::mem::replace(buffer, rest);
    Some(String::from_utf8_lossy(&lines).into_owned())
}

/// Send a conversation to the model `job` serves. `on_lines` gets the server-sent event lines
/// as they arrive; the command returns when the answer ended or [`chat_stop`] stopped it.
#[tauri::command]
pub(crate) async fn chat_send(
    running: tauri::State<'_, Running>,
    id: u32,
    job: String,
    body: serde_json::Value,
    on_lines: Channel<String>,
) -> Result<(), UiError> {
    if !valid_job(&job) {
        return Err(UiError::new("INVALID", "not a job", None));
    }
    let stop = Arc::new(Notify::new());
    running.0.lock().insert(id, stop.clone());
    let result = tokio::select! {
        r = send(&job, &body, &on_lines) => r,
        () = stop.notified() => Ok(()),
    };
    running.0.lock().remove(&id);
    result
}

/// Stop reading an answer. The connection closes, and the model server ends that answer.
#[tauri::command]
pub(crate) fn chat_stop(running: tauri::State<'_, Running>, id: u32) {
    if let Some(stop) = running.0.lock().get(&id) {
        stop.notify_one();
    }
}

async fn send(
    job: &str,
    body: &serde_json::Value,
    on_lines: &Channel<String>,
) -> Result<(), UiError> {
    let offline = |e: reqwest::Error| {
        UiError::new(
            "AGENT_OFFLINE",
            format!("the answer was interrupted: {e}"),
            None,
        )
    };
    // No limit on the whole answer: a long one takes minutes on a processor, and others may be
    // answered first (the server says so every few seconds). Silence for this long is a fault.
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .read_timeout(Duration::from_secs(300))
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(offline)?;
    let ep = endpoint()?;
    let mut resp = http
        .post(format!(
            "http://127.0.0.1:{}/v1/jobs/{job}/service/chat",
            ep.port
        ))
        .bearer_auth(&ep.token)
        .json(body)
        .send()
        .await
        .map_err(offline)?;
    let status = resp.status();
    if !status.is_success() {
        let v: serde_json::Value = resp.json().await.unwrap_or_default();
        let text = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
        return Err(UiError {
            code: text("code").unwrap_or_else(|| "HTTP".into()),
            message: text("message").unwrap_or_else(|| format!("the agent answered {status}")),
            status: Some(status.as_u16()),
        });
    }
    let mut buffer = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(offline)? {
        buffer.extend_from_slice(&chunk);
        if let Some(lines) = take_lines(&mut buffer)
            && on_lines.send(lines).is_err()
        {
            return Ok(()); // the window is gone
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_passed_on_whole() {
        let mut b = Vec::new();
        assert_eq!(take_lines(&mut b), None);
        let euro = "data: 5 €\n".as_bytes();
        b.extend_from_slice(&euro[..9]); // in the middle of the euro sign
        assert_eq!(take_lines(&mut b), None);
        b.extend_from_slice(&euro[9..]);
        b.extend_from_slice(b"\nda");
        assert_eq!(take_lines(&mut b).as_deref(), Some("data: 5 €\n\n"));
        assert_eq!(b, b"da");
    }

    #[test]
    fn only_a_job_id_goes_into_the_path() {
        assert!(valid_job("01a24741-1111-7222-8333-444455556666"));
        assert!(!valid_job("../../v1/agent/shutdown"));
        assert!(!valid_job("01a24741-1111-7222-8333-44445555666/"));
        assert!(!valid_job(""));
    }
}
