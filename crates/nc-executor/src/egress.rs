//! Network egress for workloads (threat model T3).
//!
//! A workload the owner allows on the network never gets a route out. It runs on its own
//! **internal** Docker network (no gateway; other jobs are on other networks, so workloads
//! cannot reach each other). The agent's egress proxy (`ncompute/egress-proxy`,
//! `deploy/docker/egress-proxy/nc_egress.py`) is attached to that network as `nc-egress`
//! and is the only way out: HTTP(S) to public addresses on allowed ports, optionally only to
//! the owner's allow-listed host names. The owner's LAN, this host, link-local and cloud
//! metadata addresses are never reachable; raw TCP/UDP and DNS to the outside do not work.
//!
//! One proxy per agent (owner label). It is recreated when the allow-list changes and then
//! re-attached to every live job network.

use crate::{ExecError, LABEL_JOB, LABEL_MANAGED, LABEL_OWNER, Sandbox};
use bollard::container::{
    Config, CreateContainerOptions, InspectContainerOptions, RemoveContainerOptions,
};
use bollard::models::{EndpointSettings, HostConfig};
use bollard::network::{
    ConnectNetworkOptions, CreateNetworkOptions, DisconnectNetworkOptions, ListNetworksOptions,
};
use std::collections::HashMap;

pub const EGRESS_IMAGE: &str = "ncompute/egress-proxy:1";
/// Name of the proxy on each job network.
pub const EGRESS_ALIAS: &str = "nc-egress";
pub const EGRESS_PORT: u16 = 3128;
pub const LABEL_ROLE: &str = "com.ncompute.role";
const ROLE_PROXY: &str = "egress-proxy";
const ROLE_JOB_NET: &str = "job-network";

/// How a workload reaches the network.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum NetworkAccess {
    /// No network interface besides loopback (the default).
    #[default]
    None,
    /// Only through the egress proxy. `allow`: host names (`example.com`, `*.example.com`);
    /// empty = any public destination.
    Proxied { allow: Vec<String> },
}

/// Environment that points HTTP clients (pip, requests, urllib, curl, huggingface_hub) at
/// the proxy.
pub fn proxy_env() -> Vec<String> {
    let url = format!("http://{EGRESS_ALIAS}:{EGRESS_PORT}");
    ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"]
        .iter()
        .map(|k| format!("{k}={url}"))
        .collect()
}

fn short(owner: &str) -> &str {
    &owner[..owner.len().min(16)]
}

pub fn proxy_name(owner: &str) -> String {
    format!("nc-egress-{}", short(owner))
}

/// The job network of a container named `container_name`.
pub fn job_network_name(container_name: &str) -> String {
    format!("{container_name}-net")
}

impl Sandbox {
    /// Make sure this agent's proxy runs with `allow`; returns its container id.
    async fn ensure_proxy(&self, owner: &str, allow: &[String]) -> Result<String, ExecError> {
        let name = proxy_name(owner);
        let allow_env = format!("NC_EGRESS_ALLOW={}", allow.join(","));
        if let Ok(c) = self
            .docker
            .inspect_container(&name, None::<InspectContainerOptions>)
            .await
        {
            let running = c.state.as_ref().and_then(|s| s.running).unwrap_or(false);
            let same = c
                .config
                .as_ref()
                .and_then(|cfg| cfg.env.as_ref())
                .is_some_and(|env| env.contains(&allow_env));
            if running && same {
                return Ok(c.id.unwrap_or(name));
            }
            self.docker
                .remove_container(
                    &name,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await?;
        }
        if !self.has_image(EGRESS_IMAGE).await {
            return Err(ExecError::Unavailable(format!(
                "egress proxy image {EGRESS_IMAGE} is not installed (needed for workloads with network access)"
            )));
        }
        let labels = HashMap::from([
            (LABEL_MANAGED.to_string(), "true".to_string()),
            (LABEL_OWNER.to_string(), owner.to_string()),
            (LABEL_ROLE.to_string(), ROLE_PROXY.to_string()),
        ]);
        let host = HostConfig {
            nano_cpus: Some(500_000_000),
            memory: Some(128 << 20),
            memory_swap: Some(128 << 20),
            pids_limit: Some(128),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            readonly_rootfs: Some(true),
            init: Some(true),
            network_mode: Some("bridge".into()),
            ..Default::default()
        };
        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: name.clone(),
                    platform: None,
                }),
                Config {
                    image: Some(EGRESS_IMAGE.to_string()),
                    env: Some(vec![allow_env, format!("NC_EGRESS_PORT={EGRESS_PORT}")]),
                    labels: Some(labels),
                    user: Some(crate::SANDBOX_USER.into()),
                    host_config: Some(host),
                    ..Default::default()
                },
            )
            .await?;
        // Re-attach to job networks that outlived a previous proxy (allow-list change).
        for net in self.job_networks(owner).await? {
            self.attach_proxy(&net, &created.id).await?;
        }
        self.docker
            .start_container::<String>(&created.id, None)
            .await?;
        self.wait_listening(&created.id).await?;
        tracing::info!(container = %created.id, allow = ?allow, "egress proxy started");
        Ok(created.id)
    }

    /// The proxy prints one `listening` line once its socket is open; a workload started
    /// before that would see "connection refused".
    async fn wait_listening(&self, id: &str) -> Result<(), ExecError> {
        use futures::StreamExt;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        loop {
            let mut logs = self.docker.logs(
                id,
                Some(bollard::container::LogsOptions::<String> {
                    stdout: true,
                    stderr: true,
                    ..Default::default()
                }),
            );
            let mut text = String::new();
            while let Some(Ok(chunk)) = logs.next().await {
                text.push_str(&chunk.to_string());
            }
            if text.contains("\"listening\"") {
                return Ok(());
            }
            let running = self
                .docker
                .inspect_container(id, None::<InspectContainerOptions>)
                .await?
                .state
                .and_then(|s| s.running)
                .unwrap_or(false);
            if !running || std::time::Instant::now() > deadline {
                return Err(ExecError::Unavailable(format!(
                    "egress proxy did not start: {}",
                    text.lines().last().unwrap_or("no output")
                )));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    async fn attach_proxy(&self, network: &str, proxy: &str) -> Result<(), ExecError> {
        self.docker
            .connect_network(
                network,
                ConnectNetworkOptions {
                    container: proxy.to_string(),
                    endpoint_config: EndpointSettings {
                        aliases: Some(vec![EGRESS_ALIAS.to_string()]),
                        ..Default::default()
                    },
                },
            )
            .await?;
        Ok(())
    }

    /// Create the internal network for one job container and attach the proxy. Returns the
    /// network name.
    pub(crate) async fn prepare_job_network(
        &self,
        owner: &str,
        container_name: &str,
        job_id: &str,
        allow: &[String],
    ) -> Result<String, ExecError> {
        let _serial = self.egress_lock.lock().await;
        let proxy = self.ensure_proxy(owner, allow).await?;
        let net = job_network_name(container_name);
        let labels = HashMap::from([
            (LABEL_MANAGED, "true"),
            (LABEL_OWNER, owner),
            (LABEL_ROLE, ROLE_JOB_NET),
            (LABEL_JOB, job_id),
        ]);
        let _ = self.docker.remove_network(&net).await; // leftover of a crashed attempt
        self.docker
            .create_network(CreateNetworkOptions {
                name: net.as_str(),
                internal: true,
                driver: "bridge",
                labels,
                ..Default::default()
            })
            .await?;
        self.attach_proxy(&net, &proxy).await?;
        Ok(net)
    }

    /// Detach the proxy and remove a job network (after its container is gone).
    pub(crate) async fn remove_job_network(&self, owner: &str, net: &str) {
        let _ = self
            .docker
            .disconnect_network(
                net,
                DisconnectNetworkOptions {
                    container: proxy_name(owner),
                    force: true,
                },
            )
            .await;
        if let Err(e) = self.docker.remove_network(net).await {
            tracing::debug!(network = %net, error = %e, "job network not removed");
        }
    }

    async fn job_networks(&self, owner: &str) -> Result<Vec<String>, ExecError> {
        let filters = HashMap::from([(
            "label",
            vec![
                format!("{LABEL_MANAGED}=true"),
                format!("{LABEL_OWNER}={owner}"),
                format!("{LABEL_ROLE}={ROLE_JOB_NET}"),
            ],
        )]);
        let filters: HashMap<&str, Vec<&str>> = filters
            .iter()
            .map(|(k, v)| (*k, v.iter().map(String::as_str).collect()))
            .collect();
        Ok(self
            .docker
            .list_networks(Some(ListNetworksOptions { filters }))
            .await?
            .into_iter()
            .filter_map(|n| n.name)
            .collect())
    }

    /// Crash recovery: remove every job network this agent created (call after its
    /// containers are removed).
    pub async fn remove_managed_networks(&self, owner: &str) -> Result<usize, ExecError> {
        let nets = self.job_networks(owner).await?;
        for n in &nets {
            self.remove_job_network(owner, n).await;
        }
        Ok(nets.len())
    }
}
