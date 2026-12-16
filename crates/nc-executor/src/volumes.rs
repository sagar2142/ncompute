//! Engine volumes (ADR-0033): folders on the engine's own disk.
//!
//! A job's workspace is a host folder. On Windows the engine reaches host folders through a file
//! share that handles only a few hundred small files per second, so a tree of thousands of
//! files (an installed package environment) is kept in a volume instead:
//!
//! - **Filled volumes** hold one unpacked tree. They are filled once through a container that
//!   is never started (no workload code runs) and mounted read-only into the jobs that use it.
//! - The **scratch folder** ([`SCRATCH_DIR`]) is an anonymous volume that goes with its
//!   container: a fast place to install packages.

use crate::{ExecError, IMAGE_ARCHIVE_TIMEOUT, LABEL_MANAGED, LABEL_OWNER, Sandbox};
use bollard::container::{
    Config, CreateContainerOptions, RemoveContainerOptions, UploadToContainerOptions,
};
use bollard::models::{HostConfig, Mount, MountTypeEnum, MountVolumeOptions};
use bollard::volume::{CreateVolumeOptions, ListVolumesOptions, RemoveVolumeOptions};
use bytes::Bytes;
use futures::Stream;
use std::collections::HashMap;

/// Where the scratch volume of a [`crate::SandboxSpec::scratch`] job is mounted.
pub const SCRATCH_MOUNT: &str = "/nc/build";
/// The folder in it the workload may write to (also in `NC_BUILD_DIR`).
pub const SCRATCH_DIR: &str = "/nc/build/w";
const FILL_MOUNT: &str = "/v";

/// A filled volume in a job's sandbox, always read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeMount {
    pub volume: String,
    pub target: String,
}

impl VolumeMount {
    pub(crate) fn mount(&self) -> Mount {
        Mount {
            target: Some(self.target.clone()),
            source: Some(self.volume.clone()),
            typ: Some(MountTypeEnum::VOLUME),
            read_only: Some(true),
            volume_options: Some(MountVolumeOptions {
                no_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }
    }
}

pub(crate) fn scratch_mount() -> Mount {
    Mount {
        target: Some(SCRATCH_MOUNT.into()),
        typ: Some(MountTypeEnum::VOLUME),
        read_only: Some(false),
        ..Default::default()
    }
}

/// A tar archive with one entry: a folder the sandbox user owns.
fn scratch_folder() -> Bytes {
    let mut h = [0u8; 512];
    let mut put = |at: usize, s: &[u8]| h[at..at + s.len()].copy_from_slice(s);
    put(0, b"w/");
    put(100, b"0000700\0");
    put(108, b"0177776\0"); // uid and gid 65534 (SANDBOX_USER), octal
    put(116, b"0177776\0");
    put(124, b"00000000000\0");
    put(136, b"00000000000\0");
    put(148, b"        ");
    put(156, b"5"); // directory
    put(257, b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut tar = h.to_vec();
    tar.resize(512 * 3, 0); // two zero blocks end an archive
    tar.into()
}

impl Sandbox {
    fn owned(owner: &str) -> HashMap<String, String> {
        HashMap::from([
            (LABEL_MANAGED.to_string(), "true".to_string()),
            (LABEL_OWNER.to_string(), owner.to_string()),
        ])
    }

    /// Create (or replace) the volume `name` and unpack `tar` into it. The caller keeps `tar`
    /// to plain files and folders; the engine unpacks it confined to the volume. `image` is
    /// any local image (its code does not run). A failed fill leaves no volume behind.
    pub async fn fill_volume(
        &self,
        owner: &str,
        name: &str,
        image: &str,
        tar: impl Stream<Item = Bytes> + Send + 'static,
    ) -> Result<(), ExecError> {
        let _ = self.remove_volume(name).await; // left over from an interrupted fill
        self.docker
            .create_volume(CreateVolumeOptions {
                name: name.to_string(),
                labels: Self::owned(owner),
                ..Default::default()
            })
            .await?;
        let r = self.unpack_into(owner, name, image, tar).await;
        if r.is_err() {
            let _ = self.remove_volume(name).await;
        }
        r
    }

    async fn unpack_into(
        &self,
        owner: &str,
        name: &str,
        image: &str,
        tar: impl Stream<Item = Bytes> + Send + 'static,
    ) -> Result<(), ExecError> {
        let mount = Mount {
            target: Some(FILL_MOUNT.into()),
            source: Some(name.to_string()),
            typ: Some(MountTypeEnum::VOLUME),
            read_only: Some(false),
            volume_options: Some(MountVolumeOptions {
                no_copy: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        };
        let c = self
            .docker
            .create_container(
                None::<CreateContainerOptions<String>>,
                Config {
                    image: Some(image.to_string()),
                    labels: Some(Self::owned(owner)),
                    network_disabled: Some(true),
                    host_config: Some(HostConfig {
                        mounts: Some(vec![mount]),
                        readonly_rootfs: Some(true),
                        network_mode: Some("none".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .await?;
        let docker = self.docker.clone().with_timeout(IMAGE_ARCHIVE_TIMEOUT);
        let unpacked = docker
            .upload_to_container_streaming(
                &c.id,
                Some(UploadToContainerOptions {
                    path: FILL_MOUNT,
                    no_overwrite_dir_non_dir: "true",
                }),
                tar,
            )
            .await;
        // Not `v: true`: that is for anonymous volumes; this one is named and stays.
        let removed = self
            .docker
            .remove_container(
                &c.id,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await;
        unpacked?;
        removed?;
        Ok(())
    }

    /// Give the sandbox user its folder in the scratch volume of a container not yet started.
    pub(crate) async fn prepare_scratch(&self, container: &str) -> Result<(), ExecError> {
        self.docker
            .upload_to_container(
                container,
                Some(UploadToContainerOptions {
                    path: SCRATCH_MOUNT,
                    ..Default::default()
                }),
                scratch_folder(),
            )
            .await?;
        Ok(())
    }

    pub async fn has_volume(&self, name: &str) -> bool {
        self.docker.inspect_volume(name).await.is_ok()
    }

    /// Fails while a container uses the volume.
    pub async fn remove_volume(&self, name: &str) -> Result<(), ExecError> {
        self.docker
            .remove_volume(name, None::<RemoveVolumeOptions>)
            .await?;
        Ok(())
    }

    /// Names of the volumes this agent filled.
    pub async fn list_volumes(&self, owner: &str) -> Result<Vec<String>, ExecError> {
        let filters = HashMap::from([(
            "label".to_string(),
            vec![
                format!("{LABEL_MANAGED}=true"),
                format!("{LABEL_OWNER}={owner}"),
            ],
        )]);
        let r = self
            .docker
            .list_volumes(Some(ListVolumesOptions { filters }))
            .await?;
        Ok(r.volumes
            .unwrap_or_default()
            .into_iter()
            .map(|v| v.name)
            .collect())
    }
}
