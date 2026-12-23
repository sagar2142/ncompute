//! What a workload leaves in its job folder, opened to the agent.
//!
//! On Linux the engine mounts a job's folder as it is, and what the workload creates there
//! belongs to the sandbox user ([`SANDBOX_USER`]), not to the user the agent runs as. The agent
//! then cannot read a file that the workload made for its own user only (safetensors writes
//! every file that way), and it cannot delete the folders the workload made. Only their owner
//! may change that, so a `chmod` runs as the sandbox user, in a container as closed as a job's.
//! The job folder itself stays private to the agent's user.
//!
//! On Windows the engine reaches the job folder through a share without such permissions:
//! nothing to do there.

use crate::{ExecError, LABEL_MANAGED, LABEL_OWNER, SANDBOX_USER, Sandbox};
use bollard::container::{Config, CreateContainerOptions};
use bollard::models::HostConfig;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// The folders of a job folder that the workload may write to.
pub const WRITABLE: [&str; 2] = ["out", "ckpt"];
/// A workload can leave any number of files.
const TIMEOUT: Duration = Duration::from_secs(60);

impl Sandbox {
    /// After the workload ended: make sure that this agent can read all it left in `workspace`.
    /// Starts a container only if something is closed to the agent.
    pub async fn open_results(
        &self,
        owner: &str,
        image: &str,
        workspace: &Path,
    ) -> Result<(), ExecError> {
        let ws = workspace.to_owned();
        let closed = tokio::task::spawn_blocking(move || closed_to_us(&ws))
            .await
            .map_err(std::io::Error::other)??;
        if !closed {
            return Ok(());
        }
        self.open_folders(owner, image, workspace, &WRITABLE).await
    }

    /// Let everyone who reaches `folders` of `workspace` read, change and delete what the
    /// sandbox user has in them. `image` is a local one with `chmod`, best the job's own: its
    /// code ran with the same rights already.
    pub async fn open_folders(
        &self,
        owner: &str,
        image: &str,
        workspace: &Path,
        folders: &[&str],
    ) -> Result<(), ExecError> {
        if !cfg!(unix) {
            return Ok(());
        }
        let (mut mounts, mut targets) = (Vec::new(), Vec::new());
        for folder in folders {
            let source = workspace.join(folder);
            if source.is_dir() {
                let target = format!("/nc/{folder}");
                mounts.push(self.mount(&source, &target, false)?);
                targets.push(target);
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        // Links are not followed. The folders themselves are the agent's: chmod says that it
        // may not change them, goes on with what is in them, and ends with an error.
        let mut cmd: Vec<String> = ["-R", "a+rwX", "--"].map(String::from).into();
        cmd.extend(targets);
        let created = self
            .docker
            .create_container(
                None::<CreateContainerOptions<String>>,
                Config {
                    image: Some(image.to_string()),
                    entrypoint: Some(vec!["chmod".into()]),
                    cmd: Some(cmd),
                    user: Some(SANDBOX_USER.into()),
                    labels: Some(HashMap::from([
                        (LABEL_MANAGED.to_string(), "true".to_string()),
                        (LABEL_OWNER.to_string(), owner.to_string()),
                    ])),
                    network_disabled: Some(true),
                    host_config: Some(HostConfig {
                        mounts: Some(mounts),
                        nano_cpus: Some(1_000_000_000),
                        memory: Some(64 << 20),
                        memory_swap: Some(64 << 20),
                        pids_limit: Some(16),
                        cap_drop: Some(vec!["ALL".into()]),
                        security_opt: Some(vec!["no-new-privileges:true".into()]),
                        readonly_rootfs: Some(true),
                        network_mode: Some("none".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        let ran = async {
            self.docker
                .start_container::<String>(&created.id, None)
                .await?;
            tokio::time::timeout(TIMEOUT, self.wait(&created.id))
                .await
                .map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))??;
            Ok::<(), ExecError>(())
        }
        .await;
        let _ = self.remove(&created.id).await;
        ran
    }
}

/// Whether the sandbox user left something under `workspace` that this user cannot read. The
/// workload must have ended: it could otherwise swap a folder for a link while this looks.
#[cfg(unix)]
fn closed_to_us(workspace: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    // The agent made the job folder.
    let us = std::fs::symlink_metadata(workspace)?.uid();
    if us == 0 {
        return Ok(false);
    }
    let mut dirs: Vec<_> = WRITABLE.iter().map(|d| workspace.join(d)).collect();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = entry.metadata()?; // of a link itself, not of what it points to
            let (theirs, others) = (meta.uid() != us, meta.mode() & 0o7);
            if meta.is_dir() {
                if theirs && others & 0o5 != 0o5 {
                    return Ok(true);
                }
                dirs.push(entry.path());
            } else if meta.is_file() && theirs && others & 0o4 == 0 {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[cfg(not(unix))]
fn closed_to_us(_: &Path) -> std::io::Result<bool> {
    Ok(false)
}
