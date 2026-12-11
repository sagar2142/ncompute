//! Package environments (ADR-0029): the packages a job lists, installed once per group.
//!
//! A job with `spec.packages` needs an environment: the group's computers share one per
//! image and canonical package list (`key`). The first job that needs it creates an
//! installing job (`spec.installs`, run by a computer whose owner allows package installs,
//! reaching only PyPI or the npm registry), which publishes the installed packages as its
//! object `env`. Jobs are placed once that object exists; their computer fetches it
//! peer-to-peer and mounts it read-only (`/nc/in/env` or `/nc/in/node_modules`), then keeps a
//! copy as a holder, so the next job there needs no transfer. An environment nobody used for
//! [`KEEP_UNUSED_DAYS`] is released with its object; the next job installs it again. If the
//! install fails, the jobs waiting for it fail with its error; a job submitted later tries
//! again.

use crate::AppState;
use crate::auth::DeviceAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{EnvironmentView, ObjectHeld, ObjectView};
use nc_core::environment::{ENV_OBJECT, EnvironmentKind, Packages};
use nc_core::job::{CheckpointSpec, ExecutionMode, JobSpec, PlacementHints, WorkEstimate};
use nc_core::resources::ResourceRequest;
use nc_core::{AccountId, DeviceId, JobId};
use sqlx::{Postgres, Row, Transaction};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// An environment no job used for this long is released (its object with it).
pub const KEEP_UNUSED_DAYS: i64 = 14;

/// The program an installing job runs (in the image of the jobs that use the environment).
const INSTALL: &str = r#""""Install the packages a group's jobs list (ADR-0029) and publish them as object `env`."""
import base64
import hashlib
import http.client
import io
import os
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.request

import ncompute

KIND = os.environ["NC_ENV_KIND"]
OUT = "/nc/out/objects/env"
WORK = "/nc/out/.install"
# The Node.js job image leaves npm out; this release is fetched from the npm registry and
# checked against its published SHA-512 before it runs.
NPM_VERSION = "11.21.3"
NPM_SHA512 = "5Cf+jE+XctbhH/zjOOqXC+ity7eec/Tkk4Ql38tf6w+1htp2wYPHmE4c1R1Es3DY227Ac14+SLrlYJwkBicbTg=="
# Downloads are tried this many times before the install fails.
ATTEMPTS = 3


def npm_cli():
    if shutil.which("npm"):
        return ["npm"]
    url = f"https://registry.npmjs.org/npm/-/npm-{NPM_VERSION}.tgz"
    for attempt in range(1, ATTEMPTS + 1):
        print(f"fetching npm {NPM_VERSION}", flush=True)
        try:
            with urllib.request.urlopen(url, timeout=60) as r:
                data = r.read()
            break
        except (OSError, http.client.HTTPException) as e:
            if attempt == ATTEMPTS:
                sys.exit(f"could not fetch npm {NPM_VERSION}: {e}")
            print(f"fetching npm failed ({e}); trying again", file=sys.stderr, flush=True)
            time.sleep(10 * attempt)
    if base64.b64encode(hashlib.sha512(data).digest()).decode() != NPM_SHA512:
        sys.exit(f"npm {NPM_VERSION} from the registry does not match its published checksum")
    with tarfile.open(fileobj=io.BytesIO(data)) as t:
        t.extractall(os.path.join(WORK, "npm"), filter="data")
    return ["node", os.path.join(WORK, "npm", "package", "bin", "npm-cli.js")]


os.makedirs(WORK, exist_ok=True)
env = dict(
    os.environ,
    HOME=WORK,
    TMPDIR=WORK,
    PIP_CACHE_DIR=os.path.join(WORK, "pip-cache"),
    PIP_DISABLE_PIP_VERSION_CHECK="1",
    PIP_NO_INPUT="1",
    npm_config_cache=os.path.join(WORK, "npm-cache"),
    npm_config_update_notifier="false",
)
if KIND == "python":
    cmd = [sys.executable, "-m", "pip", "install", "--target", OUT, "--prefer-binary", "--retries", "10", "--timeout", "60",
           "--no-warn-script-location", "--progress-bar", "off", "-r", "/nc/in/requirements.txt"]
    cwd = WORK
    shown = "pip install -r requirements.txt"
else:
    cwd = os.path.join(WORK, "app")
    os.makedirs(cwd)
    shutil.copy("/nc/in/package.json", cwd)
    locked = os.path.exists("/nc/in/package-lock.json")
    if locked:
        shutil.copy("/nc/in/package-lock.json", cwd)
    cmd = npm_cli() + [
        "ci" if locked else "install", "--omit=dev", "--ignore-scripts", "--no-bin-links",
        "--no-audit", "--no-fund"]
    shown = "npm " + ("ci" if locked else "install") + " --omit=dev --ignore-scripts"
# A download cut short on a slow or unreliable link fails the whole install (pip reports a
# hash mismatch): try again, reusing what was downloaded (the caches are in WORK). A package
# or version that does not exist, or packages that conflict, fail at once.
FINAL = ("No matching distribution", "Could not find a version", "ResolutionImpossible", "conflicting dependencies",
         "Invalid requirement", "E404", "ETARGET", "ERESOLVE", "EBADENGINE")


def install():
    p = subprocess.Popen(cmd, cwd=cwd, env=env, stderr=subprocess.PIPE, text=True, errors="replace")
    tail = []
    for line in p.stderr:
        sys.stderr.write(line)
        sys.stderr.flush()
        tail = (tail + [line])[-200:]
    return p.wait(), "".join(tail)


for attempt in range(1, ATTEMPTS + 1):
    print("$ " + shown, flush=True)
    code, errors = install()
    if code == 0:
        break
    if attempt == ATTEMPTS or any(m in errors for m in FINAL):
        print(f"installing the packages failed (exit code {code})", file=sys.stderr, flush=True)
        sys.exit(code)
    print(f"installing the packages failed (exit code {code}); trying again", file=sys.stderr, flush=True)
    if KIND == "python":
        shutil.rmtree(OUT, ignore_errors=True)
    time.sleep(10 * attempt)
if KIND == "node":
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    os.rename(os.path.join(cwd, "node_modules"), OUT)
elif not os.path.exists(os.path.join(OUT, "sitecustomize.py")):
    # The environment is on PYTHONPATH; this makes Python also read its .pth files.
    with open(os.path.join(OUT, "sitecustomize.py"), "w") as f:
        f.write("import os, site\nsite.addsitedir(os.path.dirname(os.path.abspath(__file__)))\n")
shutil.rmtree(WORK, ignore_errors=True)
size = sum(os.path.getsize(os.path.join(r, f)) for r, _, fs in os.walk(OUT) for f in fs)
if KIND == "python":
    installed = sorted(d[: -len(".dist-info")] for d in os.listdir(OUT) if d.endswith(".dist-info"))
else:
    installed = []
    for d in sorted(os.listdir(OUT)):
        if d.startswith("@"):
            installed += [f"{d}/{x}" for x in sorted(os.listdir(os.path.join(OUT, d)))]
        elif not d.startswith("."):
            installed.append(d)
print(f"installed {len(installed)} packages, {size / 2**20:.1f} MiB", flush=True)
ncompute.result({"kind": KIND, "packages": installed, "bytes": size})
"#;

/// The environment's key: BLAKE3 over its kind, image and canonical packages.
pub fn key(p: &Packages, image: &str) -> Result<String, String> {
    let mut h = blake3::Hasher::new();
    let lock = p.canonical_lock().unwrap_or_default();
    for part in [p.kind.as_str(), image, &p.canonical()?, &lock] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    Ok(h.finalize().to_hex().to_string())
}

/// The job that installs `p` for jobs running `image`.
pub fn install_spec(
    p: &Packages,
    image: &str,
    priority: nc_core::job::Priority,
) -> Result<JobSpec, String> {
    let mut inline = BTreeMap::from([("install.py".to_string(), INSTALL.to_string())]);
    match p.kind {
        EnvironmentKind::Python => {
            inline.insert("requirements.txt".into(), p.canonical()?);
        }
        EnvironmentKind::Node => {
            inline.insert("package.json".into(), p.canonical()?);
            if let Some(lock) = p.canonical_lock() {
                inline.insert("package-lock.json".into(), lock);
            }
        }
    }
    let mut name = format!("Install {} packages: {}", p.kind.label(), p.summary());
    if name.len() > 120 {
        let mut end = 117;
        while !name.is_char_boundary(end) {
            end -= 1;
        }
        name.truncate(end);
        name.push_str("...");
    }
    let spec = JobSpec {
        name,
        image: image.to_string(),
        command: vec!["/nc/in/install.py".into()],
        env: BTreeMap::from([("NC_ENV_KIND".to_string(), p.kind.as_str().to_string())]),
        resources: ResourceRequest {
            cpu_millicores: 1000,
            memory_bytes: 1024 * 1024 * 1024,
            storage_bytes: 0,
            gpu: None,
        },
        checkpoint: CheckpointSpec::default(),
        inputs: vec![],
        mode: ExecutionMode::Auto,
        placement: PlacementHints::default(),
        estimate: WorkEstimate {
            class: "install".into(),
            reference_runtime_s: Some(120),
            work_units: None,
            long_running: false,
        },
        max_retries: 1,
        network: false,
        partitions: None,
        max_partitions: None,
        reduce: false,
        objects: vec![],
        inline_files: inline,
        project: None,
        plan: None,
        collect_outputs: false,
        priority,
        packages: None,
        installs: Some(p.kind),
        after: vec![],
        service: None,
    };
    spec.validate()?;
    Ok(spec)
}

/// Make sure the environment `spec` needs exists or is being installed. Returns an installing
/// job created now (to place once the transaction commits).
pub(crate) async fn ensure(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    owner: AccountId,
    submitter_device: Option<DeviceId>,
    spec: &JobSpec,
) -> Result<Option<JobId>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let key = key(p, &spec.image).map_err(AppError::invalid)?;
    sqlx::query(
        "INSERT INTO environments(id, room_id, key, kind, image, summary) VALUES($1,$2,$3,$4,$5,$6)
         ON CONFLICT (room_id, key) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(room)
    .bind(&key)
    .bind(p.kind.as_str())
    .bind(&spec.image)
    .bind(p.summary())
    .execute(&mut **tx)
    .await?;
    let r = sqlx::query(
        "SELECT e.id, j.state, EXISTS (
                  SELECT 1 FROM objects o
                  JOIN object_replicas r ON r.object_id = o.id AND r.manifest_hash = o.manifest_hash
                  JOIN devices d ON d.id = r.device_id AND d.revoked_at IS NULL
                  WHERE o.scope_job = e.install_job AND o.name = $3)
         FROM environments e LEFT JOIN jobs j ON j.id = e.install_job
         WHERE e.room_id = $1 AND e.key = $2 FOR UPDATE OF e",
    )
    .bind(room)
    .bind(&key)
    .bind(ENV_OBJECT)
    .fetch_one(&mut **tx)
    .await?;
    let env: Uuid = r.get(0);
    let state: Option<String> = r.get(1);
    let published: bool = r.get(2);
    let install = match state.as_deref() {
        None | Some("FAILED" | "CANCELLED") => true,
        Some("SUCCEEDED") => !published,
        Some(_) => false, // being installed
    };
    if !install {
        sqlx::query("UPDATE environments SET last_used_at = now() WHERE id = $1")
            .bind(env)
            .execute(&mut **tx)
            .await?;
        return Ok(None);
    }
    let install_spec = install_spec(p, &spec.image, spec.priority).map_err(AppError::invalid)?;
    let job = JobId::new();
    sqlx::query(
        "INSERT INTO jobs(id, room_id, submitter_id, submitter_device, name, spec, state, max_retries, kind)
         VALUES($1,$2,$3,$4,$5,$6,'PENDING',$7,'single')",
    )
    .bind(job.0)
    .bind(room)
    .bind(owner.0)
    .bind(submitter_device.map(|d| d.0))
    .bind(&install_spec.name)
    .bind(serde_json::to_value(&install_spec).map_err(anyhow::Error::from)?)
    .bind(install_spec.max_retries as i32)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE environments SET install_job = $2, last_used_at = now() WHERE id = $1")
        .bind(env)
        .bind(job.0)
        .execute(&mut **tx)
        .await?;
    crate::audit::append_tx(
        tx,
        crate::audit::Event {
            actor_account: Some(owner),
            actor_device: submitter_device,
            action: "environment.install",
            target: Some(format!("room:{room}")),
            detail: serde_json::json!({ "environment": env, "job": job, "kind": p.kind, "image": spec.image }),
        },
    )
    .await?;
    tracing::info!(environment = %env, job = %job, packages = %p.summary(), "installing a package environment");
    Ok(Some(job))
}

/// What a job's packages mean for placing it now.
#[derive(Debug)]
pub(crate) enum Need {
    /// Installed: mount this object.
    Ready(ObjectView),
    /// Not yet: the job waits, with this reason.
    Wait(String),
    /// The install failed: the job fails with this error.
    Fail(String),
}

struct Row_ {
    id: Uuid,
    kind: EnvironmentKind,
    summary: String,
    install_job: Option<Uuid>,
    state: Option<String>,
    waiting_reason: Option<String>,
    holder: Option<String>,
    error: Option<String>,
    object: Option<Uuid>,
    created_at: chrono::DateTime<chrono::Utc>,
}

async fn lookup(s: &AppState, room: Uuid, key: &str) -> Result<Option<Row_>, AppError> {
    Ok(sqlx::query(
        "SELECT e.id, e.kind, e.summary, e.install_job, j.state, j.waiting_reason, d.name, j.error,
                (SELECT o.id FROM objects o WHERE o.scope_job = e.install_job AND o.name = $3),
                e.created_at
         FROM environments e LEFT JOIN jobs j ON j.id = e.install_job
         LEFT JOIN devices d ON d.id = j.lease_holder
         WHERE e.room_id = $1 AND e.key = $2",
    )
    .bind(room)
    .bind(key)
    .bind(ENV_OBJECT)
    .fetch_optional(&s.pool)
    .await?
    .map(|r| Row_ {
        id: r.get(0),
        kind: EnvironmentKind::parse(&r.get::<String, _>(1)).unwrap_or(EnvironmentKind::Python),
        summary: r.get(2),
        install_job: r.get(3),
        state: r.get(4),
        waiting_reason: r.get(5),
        holder: r.get(6),
        error: r.get(7),
        object: r.get(8),
        created_at: r.get(9),
    }))
}

/// The installed environment `spec` needs, if it is ready (no side effects).
pub(crate) async fn ready(
    s: &AppState,
    room: Uuid,
    spec: &JobSpec,
) -> Result<Option<ObjectView>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let Ok(key) = key(p, &spec.image) else {
        return Ok(None);
    };
    let Some(e) = lookup(s, room, &key).await? else {
        return Ok(None);
    };
    if e.state.as_deref() != Some("SUCCEEDED") {
        return Ok(None);
    }
    let Some(object) = e.object else {
        return Ok(None);
    };
    let mut v = crate::objects::view_of(s, object).await?;
    if v.holders.is_empty() {
        return Ok(None);
    }
    v.mount = Some(e.kind.mount().to_string());
    Ok(Some(v))
}

/// What placing a job with packages depends on (`None`: it lists none). Installs the
/// environment again if it was released or lost its last holder.
pub(crate) async fn need(
    s: &AppState,
    room: Uuid,
    job: JobId,
    spec: &JobSpec,
) -> Result<Option<Need>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let key = key(p, &spec.image).map_err(AppError::invalid)?;
    let label = p.kind.label();
    if let Some(v) = ready(s, room, spec).await? {
        sqlx::query("UPDATE environments SET last_used_at = now() WHERE room_id = $1 AND key = $2")
            .bind(room)
            .bind(&key)
            .execute(&s.pool)
            .await?;
        return Ok(Some(Need::Ready(v)));
    }
    let e = lookup(s, room, &key).await?;
    let state = e.as_ref().and_then(|e| e.state.clone());
    match state.as_deref() {
        Some("FAILED" | "CANCELLED") => {
            let e = e.expect("state comes from the row");
            let why = e.error.unwrap_or_else(|| "it was cancelled".into());
            return Ok(Some(Need::Fail(format!(
                "Its {label} packages ({}) could not be installed: {why} (job {}). Submit it again to retry.",
                e.summary,
                e.install_job.map(|j| j.to_string()).unwrap_or_default()
            ))));
        }
        None | Some("SUCCEEDED") => {
            // Never installed here, released, or every copy is gone: install it (again).
            let (owner, device): (Uuid, Option<Uuid>) =
                sqlx::query_as("SELECT submitter_id, submitter_device FROM jobs WHERE id = $1")
                    .bind(job.0)
                    .fetch_one(&s.pool)
                    .await?;
            // The placement loop places the installing job.
            let mut tx = s.pool.begin().await?;
            ensure(&mut tx, room, AccountId(owner), device.map(DeviceId), spec).await?;
            tx.commit().await?;
            return Ok(Some(Need::Wait(format!(
                "Installing its {label} packages ({})",
                p.summary()
            ))));
        }
        _ => {}
    }
    let e = e.expect("state comes from the row");
    let why = match (e.state.as_deref(), &e.holder) {
        (Some("PENDING" | "LOST"), _) => format!(
            "Waiting for its {label} packages ({}) to be installed: {}",
            e.summary,
            e.waiting_reason
                .unwrap_or_else(|| "no computer has taken the install yet".into())
        ),
        (_, Some(name)) => format!("Installing its {label} packages ({}) on {name}", e.summary),
        _ => format!("Installing its {label} packages ({})", e.summary),
    };
    Ok(Some(Need::Wait(why)))
}

/// The environment shown on a job that lists packages.
pub(crate) async fn view(
    s: &AppState,
    room: Uuid,
    spec: &JobSpec,
) -> Result<Option<EnvironmentView>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let Ok(key) = key(p, &spec.image) else {
        return Ok(None);
    };
    let Some(e) = lookup(s, room, &key).await? else {
        return Ok(None);
    };
    let object = match e.object {
        Some(o) => Some(crate::objects::view_of(s, o).await?),
        None => None,
    };
    let state = match e.state.as_deref() {
        Some("SUCCEEDED") if object.as_ref().is_some_and(|o| !o.holders.is_empty()) => "ready",
        Some("FAILED" | "CANCELLED") => "failed",
        _ => "installing",
    };
    Ok(Some(EnvironmentView {
        id: e.id,
        kind: e.kind,
        summary: e.summary,
        state: state.into(),
        install_job: e.install_job.map(JobId),
        size_bytes: object.as_ref().map(|o| o.size_bytes),
        holders: object.map_or(0, |o| o.holders.len() as u32),
        created_at: e.created_at,
    }))
}

/// A device fetched an environment for a job and keeps it: it becomes a holder, so placement
/// prefers it and other computers can fetch from it too.
pub async fn held(
    State(s): State<Arc<AppState>>,
    dev: DeviceAuth,
    Path(object): Path<Uuid>,
    Json(req): Json<ObjectHeld>,
) -> ApiResult<ObjectView> {
    let allowed = sqlx::query(
        "SELECT 1 FROM objects o JOIN environments e ON e.install_job = o.scope_job
         JOIN room_devices rd ON rd.room_id = e.room_id AND rd.device_id = $2
         WHERE o.id = $1",
    )
    .bind(object)
    .bind(dev.device_id.0)
    .fetch_optional(&s.pool)
    .await?
    .is_some();
    if !allowed {
        return Err(AppError::not_found(
            "no such environment in this computer's groups",
        ));
    }
    let mut tx = s.pool.begin().await?;
    crate::objects::add_replica(&mut tx, object, dev.device_id, &req.manifest_hash).await?;
    tx.commit().await?;
    Ok(Json(crate::objects::view_of(&s, object).await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nc_core::job::Priority;

    fn py(text: &str) -> Packages {
        Packages {
            kind: EnvironmentKind::Python,
            manifest: text.into(),
            lock: None,
        }
    }

    #[test]
    fn the_same_packages_in_any_order_share_an_environment_per_image() {
        let a = key(&py("pandas\nnumpy==2.1.3\n"), "img:1").unwrap();
        assert_eq!(a, key(&py("# x\nnumpy==2.1.3\npandas"), "img:1").unwrap());
        assert_ne!(a, key(&py("pandas\nnumpy==2.1.3\n"), "img:2").unwrap());
        assert_ne!(a, key(&py("pandas\nnumpy==2.1.2\n"), "img:1").unwrap());
    }

    #[test]
    fn the_install_job_reaches_only_the_registry_and_publishes_env() {
        let s = install_spec(
            &py("tabulate==0.9.0\n"),
            "ncompute/worker-python:3.12-cpu",
            Priority::Low,
        )
        .unwrap();
        assert_eq!(s.installs, Some(EnvironmentKind::Python));
        assert!(!s.network && s.packages.is_none());
        assert_eq!(s.inline_files["requirements.txt"], "tabulate==0.9.0\n");
        assert_eq!(s.command, ["/nc/in/install.py"]);
        assert_eq!(s.priority, Priority::Low);
        assert_eq!(s.name, "Install Python packages: tabulate");
        assert!(s.inline_files["install.py"].contains("/nc/out/objects/env"));
        let node = Packages {
            kind: EnvironmentKind::Node,
            manifest: r#"{"dependencies":{"ms":"2.1.3"}}"#.into(),
            lock: Some(r#"{"lockfileVersion":3}"#.into()),
        };
        let s = install_spec(&node, nc_core::job::NODE_IMAGE, Priority::Normal).unwrap();
        assert!(s.inline_files.contains_key("package-lock.json"));
        let long = py(&(0..40)
            .map(|i| format!("package-with-a-long-name-{i}\n"))
            .collect::<String>());
        assert!(
            install_spec(&long, "img", Priority::Normal)
                .unwrap()
                .name
                .len()
                <= 120
        );
    }
}
