//! File pickers and streaming downloads stay on the native side of the desktop bridge.

use crate::{Http, UiError, agent_request, endpoint};
use tauri::{AppHandle, State};
use tauri_plugin_dialog::DialogExt;
use tokio::io::AsyncWriteExt;

fn file_error(error: impl std::fmt::Display) -> UiError {
    UiError::new("FILE", error.to_string(), None)
}

#[tauri::command]
pub async fn import_environment(app: AppHandle, http: State<'_, Http>) -> Result<bool, UiError> {
    let Some(archive) = app
        .dialog()
        .file()
        .add_filter(
            "Ncompute job environment or its first part",
            &["tar", "001"],
        )
        .blocking_pick_file()
    else {
        return Ok(false);
    };
    let path = archive.into_path().map_err(file_error)?;
    agent_request(
        http,
        "POST".into(),
        "/v1/images/import".into(),
        Some(serde_json::json!({ "path": path })),
    )
    .await?;
    Ok(true)
}

#[tauri::command]
pub async fn save_job_file(
    app: AppHandle,
    job: String,
    object: Option<String>,
    index: usize,
    name: String,
) -> Result<bool, UiError> {
    if job.len() != 36 || !job.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(file_error("Invalid job ID."));
    }
    if name.is_empty() || name.contains(['/', '\\', ':']) || name == "." || name == ".." {
        return Err(file_error("Invalid filename."));
    }
    let path = if let Some(object) = object {
        if object.is_empty()
            || object.len() > 64
            || !object
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        {
            return Err(file_error("Invalid artifact name."));
        }
        format!("/v1/jobs/{job}/artifacts/{object}/files/{index}")
    } else {
        format!("/v1/jobs/{job}/project-download/{index}")
    };
    let Some(file) = app.dialog().file().set_file_name(name).blocking_save_file() else {
        return Ok(false);
    };
    let target = file.into_path().map_err(file_error)?;
    let parent = target
        .parent()
        .ok_or_else(|| file_error("Choose a destination folder."))?;
    let ep = endpoint()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(7200))
        .build()
        .map_err(file_error)?;
    let mut response = client
        .get(format!("http://127.0.0.1:{}{path}", ep.port))
        .bearer_auth(ep.token)
        .send()
        .await
        .map_err(file_error)?;
    if !response.status().is_success() {
        let status = response.status();
        let error = response.json::<serde_json::Value>().await.ok();
        return Err(file_error(
            error
                .as_ref()
                .and_then(|e| e.get("message"))
                .and_then(|v| v.as_str())
                .map(str::to_owned)
                .unwrap_or_else(|| format!("File download failed ({status}).")),
        ));
    }
    let expected = response
        .content_length()
        .ok_or_else(|| file_error("The download size is unknown."))?;
    let temporary = tempfile::NamedTempFile::new_in(parent).map_err(file_error)?;
    let mut output = tokio::fs::File::from_std(temporary.reopen().map_err(file_error)?);
    let mut remaining = expected;
    while let Some(chunk) = response.chunk().await.map_err(file_error)? {
        remaining = remaining
            .checked_sub(chunk.len() as u64)
            .ok_or_else(|| file_error("The download exceeded its expected size."))?;
        output.write_all(&chunk).await.map_err(file_error)?;
    }
    if remaining != 0 {
        return Err(file_error("The download ended early."));
    }
    output.sync_all().await.map_err(file_error)?;
    drop(output);
    temporary.persist(target).map_err(file_error)?;
    Ok(true)
}
