//! Materialize reviewed project inputs and collect bounded job outputs.

use crate::{control, state::Shared};
use base64::{Engine, engine::general_purpose::STANDARD};
use nc_api::workspace::{JobFiles, MAX_DATASET_BYTES};
use nc_cas::files::{DirExt, create_regular, open_regular, open_root};
use nc_core::{
    JobId,
    workspace::{MAX_FILE_BYTES, MAX_FILES, validate_path, validate_paths},
};
use std::{io::Read, path::Path};

pub async fn materialize(
    s: &Shared,
    http: &reqwest::Client,
    job: JobId,
    workspace: &Path,
) -> Result<(), String> {
    let (base, _, token) = control::device_ctx(s, http)
        .await
        .map_err(|e| e.to_string())?;
    let mut response = http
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
    let limit = MAX_DATASET_BYTES.div_ceil(3) * 4 + 1024 * 1024;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit - body.len() {
            return Err("Project download exceeded its size limit.".into());
        }
        body.extend_from_slice(&chunk);
    }
    let files: JobFiles = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let workspace = workspace.to_owned();
    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
        let files = files
            .decode_bounded(MAX_DATASET_BYTES)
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
