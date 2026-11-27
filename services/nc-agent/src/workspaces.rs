//! Materialize reviewed project inputs and collect bounded job outputs.

use crate::{api::AppError, control, state::Shared};
use axum::{
    Json,
    body::Body,
    extract::{Path as Route, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::StreamExt;
use nc_api::{
    control::JobView,
    workspace::{
        DATASET_CHUNK_BYTES, DatasetFile, FileInfo, JobFiles, LEGACY_DATASET_BYTES,
        MAX_DATASET_BYTES,
    },
};
use nc_cas::files::{DirExt, create_regular, open_regular, open_root};
use nc_core::{
    JobId,
    workspace::{MAX_FILE_BYTES, MAX_FILES, validate_path, validate_paths},
};
use std::{io::Read, path::Path};
use tokio::io::AsyncWriteExt;

pub async fn materialize(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    workspace: &Path,
) -> Result<(), String> {
    let (base, _, token) = control::device_ctx(s, http)
        .await
        .map_err(|e| e.to_string())?;
    let manifest = http
        .get(format!("{base}/v1/jobs/{job}/project-manifest"))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    match manifest.status() {
        reqwest::StatusCode::OK => {
            let body = read_bounded(manifest, 2 * 1024 * 1024).await?;
            let files: Vec<DatasetFile> =
                serde_json::from_slice(&body).map_err(|e| e.to_string())?;
            return materialize_dataset(s, http, &base, &token, job, workspace, files).await;
        }
        reqwest::StatusCode::NO_CONTENT | reqwest::StatusCode::NOT_FOUND => {}
        _ => {
            return Err(format!(
                "Could not load the project manifest: HTTP {}",
                manifest.status()
            ));
        }
    }
    let response = http
        .get(format!("{base}/v1/jobs/{job}/project-files"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return control::decode::<JobFiles>(response).await.map_or_else(
            |e| Err(e.to_string()),
            |_| Err("Could not load project files.".into()),
        );
    }
    let limit = LEGACY_DATASET_BYTES.div_ceil(3) * 4 + 1024 * 1024;
    let body = read_bounded(response, limit).await?;
    let files: JobFiles = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let workspace = workspace.to_owned();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let files = files
            .decode_bounded(LEGACY_DATASET_BYTES)
            .map_err(anyhow::Error::msg)?;
        let input = open_root(&workspace)?.open_dir_nofollow("in")?;
        input.create_dir("project")?;
        let dest = input.open_dir_nofollow("project")?;
        for (name, contents) in files {
            let path = Path::new(&name);
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                dest.create_dir_all(parent)?;
            }
            std::io::Write::write_all(&mut create_regular(&dest, path)?, &contents)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("Could not prepare project files: {e}"))
}

async fn read_bounded(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - data.len() {
            return Err("Project download exceeded its size limit.".into());
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

async fn materialize_dataset(
    s: &Shared,
    http: &reqwest::Client,
    base: &str,
    token: &str,
    job: JobId,
    workspace: &Path,
    files: Vec<DatasetFile>,
) -> Result<(), String> {
    if !(1..=MAX_FILES).contains(&files.len())
        || files
            .iter()
            .try_fold(0usize, |n, file| {
                n.checked_add(file.bytes)
                    .filter(|&total| total <= MAX_DATASET_BYTES)
            })
            .is_none()
    {
        return Err("Project manifest exceeds the dataset limits.".into());
    }
    validate_paths(files.iter().map(|file| file.path.as_str()))?;
    let input = open_root(workspace)
        .and_then(|root| root.open_dir_nofollow("in"))
        .map_err(|e| e.to_string())?;
    input.create_dir("project").map_err(|e| e.to_string())?;
    let dest = input
        .open_dir_nofollow("project")
        .map_err(|e| e.to_string())?;
    for (file_index, file) in files.into_iter().enumerate() {
        if file.chunks.len() != file.bytes.div_ceil(DATASET_CHUNK_BYTES) {
            return Err("Dataset chunk count does not match the file size.".into());
        }
        let path = Path::new(&file.path);
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            dest.create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let output = create_regular(&dest, path).map_err(|e| e.to_string())?;
        let mut output = tokio::fs::File::from_std(output.into_std());
        for (at, hash) in file.chunks.into_iter().enumerate() {
            let expected = (file.bytes - at * DATASET_CHUNK_BYTES).min(DATASET_CHUNK_BYTES);
            let url = format!("{base}/v1/jobs/{job}/project-chunks/{file_index}/{at}");
            let data = dataset_chunk(s, http, token, &url, hash, expected).await?;
            output.write_all(&data).await.map_err(|e| e.to_string())?;
        }
        output.flush().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

async fn dataset_chunk(
    s: &Shared,
    http: &reqwest::Client,
    token: &str,
    url: &str,
    hash: String,
    expected: usize,
) -> Result<Vec<u8>, String> {
    let cached = s.dataset_chunks.lock().get(&hash).copied();
    if let Some(id) = cached {
        let cas = s.cas.clone();
        if let Ok(Ok(bytes)) = tokio::task::spawn_blocking(move || cas.get_chunk(&id)).await
            && bytes.len() == expected
            && dataset_digest(&bytes) == hash
        {
            return Ok(bytes);
        }
    }
    let response = http
        .get(url)
        .timeout(std::time::Duration::from_secs(60))
        .bearer_auth(token)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let data = read_bounded(response, expected).await?;
    if data.len() != expected || dataset_digest(&data) != hash {
        return Err("Dataset chunk does not match its fingerprint.".into());
    }
    if s.policy.read().storage.max_bytes >= expected as u64 {
        let cas = s.cas.clone();
        let owned = data.clone();
        if let Ok(Ok((id, _))) = tokio::task::spawn_blocking(move || cas.put_chunk(&owned)).await {
            let mut cache = s.dataset_chunks.lock();
            if cache.len() >= 8192 {
                cache.clear();
            }
            cache.insert(hash, id);
        }
    }
    Ok(data)
}

fn dataset_digest(bytes: &[u8]) -> String {
    hex::encode(ring::digest::digest(&ring::digest::SHA256, bytes))
}

pub async fn project_download(
    State(s): State<Shared>,
    Route((job, index)): Route<(uuid::Uuid, usize)>,
) -> Result<Response, AppError> {
    let (base, token) = control::user_ctx(&s)?;
    let response = control::client_with_timeout(&s, std::time::Duration::from_secs(7200))
        .get(format!("{base}/v1/jobs/{job}/project-download/{index}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(control::ControlError::from)?;
    if !response.status().is_success() {
        return Err(control::decode::<serde_json::Value>(response)
            .await
            .err()
            .map_or_else(
                || AppError::unavailable("Dataset download failed."),
                AppError::from,
            ));
    }
    let length = response
        .content_length()
        .ok_or_else(|| AppError::unavailable("Dataset size is unknown."))?;
    Ok(download_response(
        length,
        Body::from_stream(response.bytes_stream()),
    ))
}

async fn artifact(
    s: &Shared,
    job: uuid::Uuid,
    name: &str,
    data: bool,
) -> Result<nc_cas::Manifest, AppError> {
    let info: JobView =
        serde_json::from_value(control::user_get(s, &format!("/v1/jobs/{job}")).await?)
            .map_err(anyhow::Error::from)?;
    if !info.state.is_terminal() {
        return Err(AppError::unavailable(
            "Wait for the job to finish before retrieving its artifacts.",
        ));
    }
    let object = info
        .objects
        .into_iter()
        .find(|object| object.name == name)
        .ok_or_else(|| {
            AppError::new(
                StatusCode::NOT_FOUND,
                nc_api::codes::NOT_FOUND,
                "Artifact not found.",
            )
        })?;
    let hash = nc_core::Hash32::from_hex(&object.manifest_hash).map_err(anyhow::Error::from)?;
    if let Ok(manifest) = s.cas.get_manifest(&hash)
        && (!data || s.cas.missing(&manifest).is_empty())
    {
        return Ok(manifest);
    }
    let fabric =
        s.fabric.read().clone().ok_or_else(|| {
            AppError::unavailable("Connect to the group to retrieve this artifact.")
        })?;
    if !data {
        return tokio::time::timeout(
            std::time::Duration::from_secs(20),
            nc_transfer::fetch_manifest_only(
                &fabric,
                &s.cas,
                &object.holders,
                &object.manifest_hash,
            ),
        )
        .await
        .map_err(|_| AppError::unavailable("Timed out while retrieving the artifact manifest."))?
        .map_err(|e| {
            AppError::unavailable(format!("Could not retrieve the artifact manifest: {e}"))
        });
    }
    nc_transfer::fetch(&fabric, &s.cas, &object.holders, &object.manifest_hash)
        .await
        .map_err(|e| {
            AppError::unavailable(format!(
                "Could not retrieve the artifact from its holders: {e}"
            ))
        })?;
    s.cas
        .get_manifest(&hash)
        .map_err(|e| anyhow::Error::from(e).into())
}

pub async fn artifact_files(
    State(s): State<Shared>,
    Route((job, name)): Route<(uuid::Uuid, String)>,
) -> Result<Json<Vec<FileInfo>>, AppError> {
    let manifest = artifact(&s, job, &name, false).await?;
    Ok(Json(
        manifest
            .files
            .into_iter()
            .map(|file| FileInfo {
                path: file.path,
                bytes: file.size as usize,
            })
            .collect(),
    ))
}

pub async fn artifact_download(
    State(s): State<Shared>,
    Route((job, name, index)): Route<(uuid::Uuid, String, usize)>,
) -> Result<Response, AppError> {
    let file = artifact(&s, job, &name, true)
        .await?
        .files
        .into_iter()
        .nth(index)
        .ok_or_else(|| {
            AppError::new(
                StatusCode::NOT_FOUND,
                nc_api::codes::NOT_FOUND,
                "Artifact file not found.",
            )
        })?;
    let size = file.size;
    let stream = futures::stream::iter(file.chunks).then(move |hash| {
        let cas = s.cas.clone();
        async move {
            tokio::task::spawn_blocking(move || cas.get_chunk(&hash))
                .await
                .map_err(std::io::Error::other)?
                .map_err(std::io::Error::other)
        }
    });
    Ok(download_response(size, Body::from_stream(stream)))
}

fn download_response(length: u64, body: Body) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, length.to_string()),
        ],
        body,
    )
        .into_response()
}

/// The container is stopped before collection. On a limit or IO error, keep any files
/// collected so far and attach a warning alongside the job's result.
pub fn collect(workspace: &Path) -> (JobFiles, Option<String>) {
    let mut files = JobFiles::default();
    let result = collect_tree(workspace, &mut files);
    (
        files,
        result
            .err()
            .map(|e| format!("Some outputs could not be saved: {e}")),
    )
}

fn collect_tree(workspace: &Path, files: &mut JobFiles) -> anyhow::Result<()> {
    let root = open_root(workspace)?.open_dir_nofollow("out")?;
    let mut dirs = vec![(root, String::new())];
    let mut remaining = MAX_FILE_BYTES;
    let mut entries = 0;
    while let Some((dir, base)) = dirs.pop() {
        for entry in dir.entries()? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("invalid text in an output filename"))?;
            if base.is_empty() && name == "objects" {
                continue;
            }
            entries += 1;
            anyhow::ensure!(
                entries <= MAX_FILES * 4,
                "too many output directory entries"
            );
            let rel = if base.is_empty() {
                name.clone()
            } else {
                format!("{base}/{name}")
            };
            validate_path(&rel).map_err(anyhow::Error::msg)?;
            let file_type = entry.file_type()?;
            if file_type.is_dir() {
                dirs.push((dir.open_dir_nofollow(&name)?, rel));
            } else if file_type.is_file() {
                let file = open_regular(&dir, &name)?;
                anyhow::ensure!(
                    files.0.len() < MAX_FILES,
                    "the job produced more than {MAX_FILES} files"
                );
                anyhow::ensure!(
                    file.metadata()?.len() <= remaining as u64,
                    "the job produced more than 8 MiB of files"
                );
                validate_paths(
                    files
                        .0
                        .keys()
                        .map(String::as_str)
                        .chain(std::iter::once(rel.as_str())),
                )
                .map_err(anyhow::Error::msg)?;
                let mut bytes = Vec::new();
                file.take(remaining as u64 + 1).read_to_end(&mut bytes)?;
                anyhow::ensure!(
                    bytes.len() <= remaining,
                    "the job produced more than 8 MiB of files"
                );
                remaining -= bytes.len();
                files.0.insert(rel, STANDARD.encode(bytes));
            } else {
                anyhow::bail!("output {rel:?} is not a regular file");
            }
        }
    }
    Ok(())
}

pub fn read_result(workspace: &Path) -> Option<serde_json::Value> {
    const MAX_RESULT_BYTES: u64 = 1 << 20;
    let output = open_root(workspace).ok()?.open_dir_nofollow("out").ok()?;
    let mut bytes = Vec::new();
    open_regular(&output, "result.json")
        .ok()?
        .take(MAX_RESULT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_RESULT_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn output_files_preserve_nested_binary_paths_and_leave_published_objects_separate() {
        let ws = tempfile::tempdir().unwrap();
        let out = ws.path().join("out");
        fs::create_dir_all(out.join("reports")).unwrap();
        fs::create_dir_all(out.join("objects")).unwrap();
        fs::write(out.join("reports").join("data.bin"), [0, 255, 42]).unwrap();
        fs::write(out.join("objects").join("managed.bin"), [9]).unwrap();

        let (files, warning) = collect(ws.path());
        assert_eq!(warning, None);
        let files = files.decode().unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files["reports/data.bin"], [0, 255, 42]);
    }

    #[test]
    fn oversized_outputs_return_a_warning() {
        let ws = tempfile::tempdir().unwrap();
        let out = ws.path().join("out");
        fs::create_dir(&out).unwrap();
        fs::File::create(out.join("large.bin"))
            .unwrap()
            .set_len(MAX_FILE_BYTES as u64 + 1)
            .unwrap();

        let (files, warning) = collect(ws.path());
        assert!(files.is_empty());
        assert!(warning.unwrap().contains("8 MiB"));
    }

    #[test]
    fn result_reader_handles_regular_json_and_rejects_linked_files() {
        let ws = tempfile::tempdir().unwrap();
        let out = ws.path().join("out");
        fs::create_dir(&out).unwrap();
        let result = out.join("result.json");
        fs::write(&result, b"{\"score\":7}").unwrap();
        assert_eq!(
            read_result(ws.path()),
            Some(serde_json::json!({"score": 7}))
        );
        fs::remove_file(&result).unwrap();
        let sample = ws.path().join("fixture.json");
        fs::write(&sample, b"{\"score\":8}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&sample, &result).unwrap();
        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(&sample, &result) {
            // CI or Windows developer mode may prohibit creation of test symlinks.
            assert_eq!(e.raw_os_error(), Some(1314));
            return;
        }
        assert!(read_result(ws.path()).is_none());
    }
}
