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
//!
//! What is installed on an Intel or AMD computer does not run on an ARM one, so each processor
//! type among the group's computers has its own copy. In a group of one type there is nothing
//! to choose and the install starts when the job is submitted; with several, the copy to
//! install follows from where the job would run ([`Installed::next`]).

use crate::AppState;
use crate::auth::DeviceAuth;
use crate::error::{ApiResult, AppError};
use axum::Json;
use axum::extract::{Path, State};
use nc_api::control::{EnvironmentView, ObjectHeld, ObjectView};
use nc_core::environment::{ENV_FORMAT, ENV_OBJECT, EnvironmentKind, Packages};
use nc_core::job::{CheckpointSpec, ExecutionMode, JobSpec, PlacementHints, WorkEstimate};
use nc_core::resources::ResourceRequest;
use nc_core::{AccountId, DeviceId, JobId};
use nc_scheduler::{Candidate, JobRequest, arch_label};
use sqlx::{Postgres, Row, Transaction};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use uuid::Uuid;

/// An environment no job used for this long is released (its object with it).
pub const KEEP_UNUSED_DAYS: i64 = 14;

/// An install no computer has taken for this long no longer keeps computers of another
/// processor type from getting their own copy.
const STUCK: &str = "1 minute";

/// The program an installing job runs (in the image of the jobs that use the environment).
const INSTALL: &str = r##""""Install the packages a group's jobs list (ADR-0029) and publish them as object `env`."""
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
# Published as one archive: thousands of small files are slow to copy and to share (ADR-0033).
OUT = "/nc/out/objects/env"
# A folder on the engine's own disk; /nc/out may be a slow share of the owner's folder.
WORK = os.environ.get("NC_BUILD_DIR") or "/nc/out/.install"
TREE = os.path.join(WORK, "env")
# The Node.js job image leaves npm out; this release is fetched from the npm registry and
# checked against its published SHA-512 before it runs.
NPM_VERSION = "11.21.3"
NPM_SHA512 = "5Cf+jE+XctbhH/zjOOqXC+ity7eec/Tkk4Ql38tf6w+1htp2wYPHmE4c1R1Es3DY227Ac14+SLrlYJwkBicbTg=="
# Packages that come only as C or C++ source need a compiler, which the job images leave out.
# PyPI has one: Zig is a whole C and C++ compiler in one package. Fetched when a build fails
# without it, at this version, checked against these published checksums.
ZIG = """ziglang==0.17.1 \\
    --hash=sha256:ea6cc5d87b033cf0aedfbc8f9549a908cae6c50ac31f1698188fa48a74524b54 \\
    --hash=sha256:b7c5f02fccd40f89b999ee16a1f5ddced56e6182370f8affe494bcf8a28cf07e
"""
# The environment is shared with the group's other computers: build for any processor of this
# kind, whatever a package asks for, not for the one that happens to compile it.
COMPILER = """#!{python} -S
import os, sys
args = [a for a in sys.argv[1:] if a not in ("-march=native", "-mtune=native", "-mcpu=native")]
os.execv({zig!r}, [{zig!r}, {tool!r}, *{first!r}, *args, *{last!r}])
"""
# Last, so they win over a package's own -ffast-math or -Ofast: those let Clang assume that
# infinity never occurs. GCC, which such packages are written for, mostly tolerates code that
# uses it all the same; Clang returns wrong answers or crashes (annoy does).
CAREFUL = ["-fhonor-infinities", "-fhonor-nans"]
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
    cmd = [sys.executable, "-m", "pip", "install", "--target", TREE, "--no-compile", "--prefer-binary", "--retries", "10", "--timeout", "60",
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


# What pip says when a package's own build failed (not a download).
BUILD_FAILED = ("subprocess-exited-with-error", "metadata-generation-failed", "Failed building wheel", "Failed to build")
# ... unless it could not fetch what it needs for that: then another try helps, not a compiler.
LINK = ("Read timed out", "IncompleteRead", "Connection broken", "Max retries exceeded", "ProxyError", "DO NOT MATCH THE HASHES")


def get_compiler():
    """Put a C and C++ compiler on the installing environment's PATH. False if it cannot be had."""
    home = os.path.join(WORK, "compiler")
    listed = os.path.join(WORK, "compiler.txt")
    with open(listed, "w") as f:
        f.write(ZIG)
    print("a package has to be compiled: fetching a C and C++ compiler", flush=True)
    code = subprocess.run([sys.executable, "-m", "pip", "install", "--target", home, "--no-compile", "--only-binary=:all:", "--no-deps",
                           "--require-hashes", "--retries", "10", "--timeout", "60", "--progress-bar", "off", "-q", "-r", listed],
                          cwd=WORK, env=env).returncode
    zig = os.path.join(home, "ziglang", "zig")
    if code != 0 or not os.path.exists(zig):
        print("the compiler could not be fetched", file=sys.stderr, flush=True)
        return False
    libc = os.confstr("CS_GNU_LIBC_VERSION").split()[-1]
    target = ["-target", f"{os.uname().machine}-linux-gnu.{libc}", "-fno-sanitize=undefined"]
    tools = os.path.join(WORK, "bin")
    os.makedirs(tools, exist_ok=True)
    for name, tool in (("cc", "cc"), ("gcc", "cc"), ("c++", "c++"), ("g++", "c++"), ("ar", "ar"), ("ranlib", "ranlib")):
        path = os.path.join(tools, name)
        compiles = tool in ("cc", "c++")
        with open(path, "w") as f:
            f.write(COMPILER.format(python=sys.executable, zig=zig, tool=tool, first=target if compiles else [], last=CAREFUL if compiles else []))
        os.chmod(path, 0o755)
    env.update(PATH=tools + os.pathsep + env.get("PATH", os.defpath), CC=os.path.join(tools, "cc"), CXX=os.path.join(tools, "c++"),
               AR=os.path.join(tools, "ar"), RANLIB=os.path.join(tools, "ranlib"),
               ZIG_GLOBAL_CACHE_DIR=os.path.join(WORK, "zig-cache"), ZIG_LOCAL_CACHE_DIR=os.path.join(WORK, "zig-cache"))
    # Compilers and build tools start one process per processor core they see: on a computer
    # with many, more than this job's memory holds. It has one core's worth of time anyway.
    try:
        os.sched_setaffinity(0, sorted(os.sched_getaffinity(0))[-2:])
    except OSError as e:
        print(f"could not limit the build to two processor cores ({e})", file=sys.stderr, flush=True)
    return True


def install():
    p = subprocess.Popen(cmd, cwd=cwd, env=env, stderr=subprocess.PIPE, text=True, errors="replace")
    tail = []
    for line in p.stderr:
        sys.stderr.write(line)
        sys.stderr.flush()
        tail = (tail + [line])[-200:]
    return p.wait(), "".join(tail)


compiler = False
attempt = 0
while True:
    attempt += 1
    print("$ " + shown, flush=True)
    code, errors = install()
    if code == 0:
        break
    if KIND == "python" and any(m in errors for m in BUILD_FAILED) and not any(m in errors for m in LINK):
        if not compiler and get_compiler():
            compiler = True
            shutil.rmtree(TREE, ignore_errors=True)
            continue
        print("a package could not be compiled. C and C++ code works; a package that needs a system library, "
              "Fortran or Rust does not. Another version may come ready to use.", file=sys.stderr, flush=True)
        sys.exit(code)
    if attempt == ATTEMPTS or any(m in errors for m in FINAL):
        print(f"installing the packages failed (exit code {code})", file=sys.stderr, flush=True)
        sys.exit(code)
    print(f"installing the packages failed (exit code {code}); trying again", file=sys.stderr, flush=True)
    if KIND == "python":
        shutil.rmtree(TREE, ignore_errors=True)
    time.sleep(10 * attempt)
if KIND == "node":
    TREE = os.path.join(cwd, "node_modules")
    os.makedirs(TREE, exist_ok=True)
else:
    if not os.path.exists(os.path.join(TREE, "sitecustomize.py")):
        # The environment is on PYTHONPATH; this makes Python also read its .pth files.
        with open(os.path.join(TREE, "sitecustomize.py"), "w") as f:
            f.write("import os, site\nsite.addsitedir(os.path.dirname(os.path.abspath(__file__)))\n")
    # Compile once here: jobs see the environment read-only, so each would compile it again.
    # The files never change, so Python need not compare them with their sources either.
    ncompute.progress(0.6)
    print("compiling", flush=True)
    subprocess.run([sys.executable, "-m", "compileall", "-qq", "-j", "2", "--invalidation-mode", "unchecked-hash", TREE],
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
if KIND == "python":
    installed = sorted(d[: -len(".dist-info")] for d in os.listdir(TREE) if d.endswith(".dist-info"))
else:
    installed = []
    for d in sorted(os.listdir(TREE)):
        if d.startswith("@"):
            installed += [f"{d}/{x}" for x in sorted(os.listdir(os.path.join(TREE, d)))]
        elif not d.startswith("."):
            installed.append(d)
ncompute.progress(0.8)
print("packing", flush=True)
size = 0


def entry(t):
    """Plain files and folders only, the same bytes for the same packages."""
    global size
    if not (t.isreg() or t.isdir()) or os.path.islink(os.path.join(TREE, t.name)):
        return None
    t.uid = t.gid = 0
    t.uname = t.gname = ""
    t.mode = 0o755 if t.isdir() or t.mode & 0o100 else 0o644
    t.mtime = 0
    size += t.size
    return t


os.makedirs(OUT, exist_ok=True)
with tarfile.open(os.path.join(OUT, "env.tar"), "w", dereference=True, bufsize=1 << 20) as t:
    for name in sorted(os.listdir(TREE)):
        t.add(os.path.join(TREE, name), name, filter=entry)
shutil.rmtree(WORK, ignore_errors=True)
print(f"installed {len(installed)} packages, {size / 2**20:.1f} MiB", flush=True)
ncompute.result({"kind": KIND, "packages": installed, "bytes": size})
"##;

/// The environment's key: BLAKE3 over its format, kind, image and canonical packages.
pub fn key(p: &Packages, image: &str) -> Result<String, String> {
    let mut h = blake3::Hasher::new();
    let lock = p.canonical_lock().unwrap_or_default();
    for part in [ENV_FORMAT, p.kind.as_str(), image, &p.canonical()?, &lock] {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    Ok(h.finalize().to_hex().to_string())
}

/// The job that installs `p` for jobs running `image` on computers of processor type `arch`.
pub fn install_spec(
    p: &Packages,
    image: &str,
    arch: &str,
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
    // Named only where it is not the usual one.
    let on = match arch {
        "x86_64" => String::new(),
        "aarch64" => " (ARM)".into(),
        other => format!(" ({other})"),
    };
    let mut name = format!("Install {} packages{on}: {}", p.kind.label(), p.summary());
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
        placement: PlacementHints {
            arch: Some(arch.to_string()),
            ..Default::default()
        },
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
        team: None,
    };
    spec.validate()?;
    Ok(spec)
}

/// A job that lists packages was submitted. In a group of one processor type they are
/// installed at once; otherwise placing the job decides which copy it needs. Returns the
/// installing job (to place once the transaction commits).
pub(crate) async fn submitted(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    owner: AccountId,
    submitter_device: Option<DeviceId>,
    spec: &JobSpec,
) -> Result<Option<JobId>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    // A failed install is tried again for a new job, unless the packages work on computers of
    // another type: a package that does not exist for ARM would fail there every time.
    sqlx::query(
        "UPDATE environments e SET install_job = NULL FROM jobs j
         WHERE e.room_id = $1 AND e.key = $2
           AND j.id = e.install_job AND j.state IN ('FAILED','CANCELLED')
           AND NOT EXISTS (SELECT 1 FROM environments o JOIN jobs k ON k.id = o.install_job
                           WHERE o.room_id = $1 AND o.key = $2 AND k.state = 'SUCCEEDED')",
    )
    .bind(room)
    .bind(key(p, &spec.image).map_err(AppError::invalid)?)
    .execute(&mut **tx)
    .await?;
    let archs: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT d.arch FROM room_devices rd JOIN devices d ON d.id = rd.device_id
         WHERE rd.room_id = $1 AND d.revoked_at IS NULL",
    )
    .bind(room)
    .fetch_all(&mut **tx)
    .await?;
    match archs.as_slice() {
        [arch] => install(tx, room, owner, submitter_device, spec, arch).await,
        _ => Ok(None),
    }
}

/// Make sure the copy of `spec`'s packages for processor type `arch` exists or is being
/// installed. Returns an installing job created now (to place once the transaction commits).
pub(crate) async fn install(
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    owner: AccountId,
    submitter_device: Option<DeviceId>,
    spec: &JobSpec,
    arch: &str,
) -> Result<Option<JobId>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let key = key(p, &spec.image).map_err(AppError::invalid)?;
    sqlx::query(
        "INSERT INTO environments(id, room_id, key, arch, kind, image, summary)
         VALUES($1,$2,$3,$4,$5,$6,$7) ON CONFLICT (room_id, key, arch) DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .bind(room)
    .bind(&key)
    .bind(arch)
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
                  WHERE o.scope_job = e.install_job AND o.name = $4)
         FROM environments e LEFT JOIN jobs j ON j.id = e.install_job
         WHERE e.room_id = $1 AND e.key = $2 AND e.arch = $3 FOR UPDATE OF e",
    )
    .bind(room)
    .bind(&key)
    .bind(arch)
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
    let install_spec =
        install_spec(p, &spec.image, arch, spec.priority).map_err(AppError::invalid)?;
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
            detail: serde_json::json!({ "environment": env, "job": job, "kind": p.kind, "image": spec.image, "arch": arch }),
        },
    )
    .await?;
    tracing::info!(environment = %env, job = %job, packages = %p.summary(), arch, "installing a package environment");
    Ok(Some(job))
}

/// Where the packages a job lists stand for one processor type.
#[derive(Debug, Clone, PartialEq)]
enum Stand {
    Ready,
    /// Being installed: what a job waiting for it says. `stuck`: for [`STUCK`] no computer has
    /// taken the install.
    Installing {
        why: String,
        stuck: bool,
    },
    /// Why a job that needs it fails.
    Failed(String),
}

/// The packages a job lists, per processor type they are or were being installed for.
#[derive(Debug, Clone)]
pub(crate) struct Installed {
    by_arch: BTreeMap<String, Stand>,
    /// The installed copies as one input, for estimating transfers: whoever holds one has the
    /// copy for its own type.
    copy: Option<ObjectView>,
}

/// What a job does next when no computer can take it now.
#[derive(Debug, PartialEq)]
pub(crate) enum Next {
    /// Its packages are there: it waits for a computer.
    Wait,
    /// It waits for its packages, with this reason.
    WaitForPackages(String),
    /// Install them for this processor type.
    Install(String),
    /// They could not be installed: the job fails with this error.
    Fail(String),
}

impl Installed {
    /// The installed packages as an input of the job (`None`: not installed anywhere yet).
    pub fn copy(&self) -> Option<&ObjectView> {
        self.copy.as_ref()
    }

    /// Rule out the computers whose processor type has no copy.
    pub fn mark(&self, candidates: &mut [Candidate]) {
        for c in candidates {
            let what = match self.by_arch.get(&c.arch) {
                Some(Stand::Ready) => {
                    c.packages_missing = None;
                    continue;
                }
                Some(Stand::Installing { .. }) => "are being installed",
                Some(Stand::Failed(_)) => "could not be installed",
                None => "are not installed",
            };
            c.packages_missing = Some(format!(
                "its packages {what} for {} processor",
                arch_label(&c.arch)
            ));
        }
    }

    /// What a job that found no computer does. The first copy is for the type of computer that
    /// would run the job now, or else for the most common type that could. Computers of another
    /// type get one when they could run it now and nothing is on its way, so that a group's
    /// Raspberry Pi helps out while its PCs are busy or off, and installs nothing otherwise.
    pub fn next(&self, req: &JobRequest<'_>, candidates: &[Candidate]) -> Next {
        let mut could: Vec<&Candidate> = candidates
            .iter()
            .filter(|c| nc_scheduler::could_run(req, c))
            .collect();
        if could.is_empty() {
            could = candidates.iter().collect();
        }
        let archs: BTreeSet<&str> = could.iter().map(|c| c.arch.as_str()).collect();
        let stands: Vec<&Stand> = archs.iter().filter_map(|a| self.by_arch.get(*a)).collect();
        let on_its_way = stands
            .iter()
            .any(|s| matches!(s, Stand::Installing { stuck: false, .. }));
        if !on_its_way && let Some(arch) = self.pick(req, candidates, &could, stands.is_empty()) {
            return Next::Install(arch);
        }
        if stands.contains(&&Stand::Ready) {
            return Next::Wait;
        }
        let waiting = |long: bool| {
            stands.iter().find_map(|s| match s {
                Stand::Installing { why, stuck } if *stuck == long => Some(why.clone()),
                _ => None,
            })
        };
        if let Some(why) = waiting(false).or_else(|| waiting(true)) {
            return Next::WaitForPackages(why);
        }
        stands
            .iter()
            .find_map(|s| match s {
                Stand::Failed(why) => Some(Next::Fail(why.clone())),
                _ => None,
            })
            .unwrap_or(Next::Wait)
    }

    /// The processor type to install for now, among those of `could` that have no copy.
    fn pick(
        &self,
        req: &JobRequest<'_>,
        all: &[Candidate],
        could: &[&Candidate],
        first: bool,
    ) -> Option<String> {
        let installs = |arch: &str| {
            all.iter().any(|c| {
                c.arch == arch && c.policy.enabled && c.policy.workloads.allow_package_installs
            })
        };
        let mut open: Vec<Candidate> = could
            .iter()
            .filter(|c| !self.by_arch.contains_key(&c.arch))
            .map(|c| Candidate {
                packages_missing: None,
                ..(*c).clone()
            })
            .collect();
        // The first install may wait for an owner to allow it (the job says so); a further
        // one is only worth it where it can run.
        if !first || open.iter().any(|c| installs(&c.arch)) {
            open.retain(|c| installs(&c.arch));
        }
        let now = nc_scheduler::place(req, &open).chosen;
        if let Some(c) = open.iter().find(|c| Some(c.device_id) == now) {
            return Some(c.arch.clone());
        }
        if !first {
            return None;
        }
        let mut count: BTreeMap<&str, usize> = BTreeMap::new();
        for c in &open {
            *count.entry(&c.arch).or_default() += 1;
        }
        count
            .into_iter()
            .max_by_key(|(_, n)| *n)
            .map(|(arch, _)| arch.to_string())
    }
}

/// Where the packages `spec` lists stand (`None`: it lists none). No side effects.
pub(crate) async fn installed(
    s: &AppState,
    room: Uuid,
    spec: &JobSpec,
) -> Result<Option<Installed>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let key = key(p, &spec.image).map_err(AppError::invalid)?;
    let (label, packages) = (p.kind.label(), p.summary());
    let mut by_arch = BTreeMap::new();
    let mut copy: Option<ObjectView> = None;
    for r in sqlx::query(
        "SELECT e.arch, e.install_job, j.state, j.waiting_reason, d.name, j.error,
                j.created_at < now() - $4::interval,
                (SELECT o.id FROM objects o WHERE o.scope_job = e.install_job AND o.name = $3)
         FROM environments e JOIN jobs j ON j.id = e.install_job
         LEFT JOIN devices d ON d.id = j.lease_holder
         WHERE e.room_id = $1 AND e.key = $2",
    )
    .bind(room)
    .bind(&key)
    .bind(ENV_OBJECT)
    .bind(STUCK)
    .fetch_all(&s.pool)
    .await?
    {
        let stand = match r.get::<&str, _>(2) {
            "SUCCEEDED" => {
                let Some(object) = r.get::<Option<Uuid>, _>(7) else {
                    continue; // released: to be installed again
                };
                let v = crate::objects::view_of(s, object).await?;
                if v.holders.is_empty() {
                    continue; // every copy is gone: to be installed again
                }
                match &mut copy {
                    Some(c) => {
                        c.size_bytes = c.size_bytes.max(v.size_bytes);
                        c.holders.extend(v.holders);
                    }
                    None => copy = Some(v),
                }
                Stand::Ready
            }
            "FAILED" | "CANCELLED" => Stand::Failed(format!(
                "Its {label} packages ({packages}) could not be installed: {} (job {}). Submit it again to retry.",
                r.get::<Option<String>, _>(5)
                    .unwrap_or_else(|| "it was cancelled".into()),
                r.get::<Uuid, _>(1),
            )),
            "PENDING" | "LOST" => Stand::Installing {
                why: waits(
                    p,
                    r.get::<Option<&str>, _>(3)
                        .unwrap_or("no computer has taken the install yet"),
                ),
                stuck: r.get(6),
            },
            _ => Stand::Installing {
                why: match r.get::<Option<String>, _>(4) {
                    Some(name) => format!("Installing its {label} packages ({packages}) on {name}"),
                    None => format!("Installing its {label} packages ({packages})"),
                },
                stuck: false,
            },
        };
        by_arch.insert(r.get(0), stand);
    }
    Ok(Some(Installed { by_arch, copy }))
}

/// For a dry run: the packages the job lists would have to be installed first, and no computer
/// can do that now. Says what the job would say while it waits (`None`: nothing in the way).
pub(crate) async fn blocked(
    s: &AppState,
    tx: &mut Transaction<'_, Postgres>,
    room: Uuid,
    req: &JobRequest<'_>,
    candidates: &[Candidate],
) -> Result<Option<String>, AppError> {
    let Some(p) = &req.spec.packages else {
        return Ok(None);
    };
    let Some(i) = installed(s, room, req.spec).await? else {
        return Ok(None);
    };
    let mut candidates = candidates.to_vec();
    i.mark(&mut candidates);
    if nc_scheduler::place(req, &candidates).chosen.is_some() {
        return Ok(None);
    }
    let Next::Install(arch) = i.next(req, &candidates) else {
        return Ok(None);
    };
    let install =
        install_spec(p, &req.spec.image, &arch, req.spec.priority).map_err(AppError::invalid)?;
    let able = crate::placement::load_candidates(tx, s, room, &install, None).await?;
    let d = nc_scheduler::place(
        &JobRequest {
            spec: &install,
            excluded: &[],
            submitter_device: None,
            input_bytes: 0,
        },
        &able,
    );
    Ok(d.chosen.is_none().then(|| waits(p, &d.summary)))
}

/// What a job says while no computer has taken the install of its packages.
fn waits(p: &Packages, why: &str) -> String {
    format!(
        "Waiting for its {} packages ({}) to be installed: {why}",
        p.kind.label(),
        p.summary()
    )
}

/// A job uses its packages: they are not released yet.
pub(crate) async fn used(s: &AppState, room: Uuid, spec: &JobSpec) -> Result<(), AppError> {
    if let Some(p) = &spec.packages {
        sqlx::query("UPDATE environments SET last_used_at = now() WHERE room_id = $1 AND key = $2")
            .bind(room)
            .bind(key(p, &spec.image).map_err(AppError::invalid)?)
            .execute(&s.pool)
            .await?;
    }
    Ok(())
}

/// The packages `spec` lists, as `device` mounts them: the copy for its processor type.
pub(crate) async fn for_device(
    s: &AppState,
    room: Uuid,
    spec: &JobSpec,
    device: DeviceId,
) -> Result<Option<ObjectView>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let object: Option<Uuid> = sqlx::query_scalar(
        "SELECT o.id FROM environments e JOIN jobs j ON j.id = e.install_job
         JOIN objects o ON o.scope_job = e.install_job AND o.name = $4
         WHERE e.room_id = $1 AND e.key = $2 AND j.state = 'SUCCEEDED'
           AND e.arch = (SELECT arch FROM devices WHERE id = $3)",
    )
    .bind(room)
    .bind(key(p, &spec.image).map_err(AppError::invalid)?)
    .bind(device.0)
    .bind(ENV_OBJECT)
    .fetch_optional(&s.pool)
    .await?;
    let Some(object) = object else {
        return Ok(None);
    };
    let mut v = crate::objects::view_of(s, object).await?;
    v.mount = Some(p.kind.mount().to_string());
    Ok((!v.holders.is_empty()).then_some(v))
}

/// The environment shown on a job that lists packages: the copy for the computer that ran it
/// last, or else one that is ready, or else the newest.
pub(crate) async fn view(
    s: &AppState,
    room: Uuid,
    job: Uuid,
    spec: &JobSpec,
) -> Result<Option<EnvironmentView>, AppError> {
    let Some(p) = &spec.packages else {
        return Ok(None);
    };
    let Ok(key) = key(p, &spec.image) else {
        return Ok(None);
    };
    let Some(r) = sqlx::query(
        "SELECT e.id, e.summary, e.install_job, j.state, e.created_at,
                (SELECT o.id FROM objects o WHERE o.scope_job = e.install_job AND o.name = $3)
         FROM environments e LEFT JOIN jobs j ON j.id = e.install_job
         WHERE e.room_id = $1 AND e.key = $2
         ORDER BY (e.arch IS NOT DISTINCT FROM (
                      SELECT d.arch FROM job_executions x JOIN devices d ON d.id = x.device_id
                      WHERE x.job_id = $4 ORDER BY x.epoch DESC LIMIT 1)) DESC,
                  (j.state IS NOT DISTINCT FROM 'SUCCEEDED') DESC, e.created_at DESC
         LIMIT 1",
    )
    .bind(room)
    .bind(&key)
    .bind(ENV_OBJECT)
    .bind(job)
    .fetch_optional(&s.pool)
    .await?
    else {
        return Ok(None);
    };
    let object = match r.get::<Option<Uuid>, _>(5) {
        Some(o) => Some(crate::objects::view_of(s, o).await?),
        None => None,
    };
    let state = match r.get::<Option<String>, _>(3).as_deref() {
        Some("SUCCEEDED") if object.as_ref().is_some_and(|o| !o.holders.is_empty()) => "ready",
        Some("FAILED" | "CANCELLED") => "failed",
        _ => "installing",
    };
    Ok(Some(EnvironmentView {
        id: r.get(0),
        kind: p.kind,
        summary: r.get(1),
        state: state.into(),
        install_job: r.get::<Option<Uuid>, _>(2).map(JobId),
        size_bytes: object.as_ref().map(|o| o.size_bytes),
        holders: object.map_or(0, |o| o.holders.len() as u32),
        created_at: r.get(4),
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
            "x86_64",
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
        let s = install_spec(&node, nc_core::job::NODE_IMAGE, "aarch64", Priority::Normal).unwrap();
        assert!(s.inline_files.contains_key("package-lock.json"));
        assert_eq!(s.placement.arch.as_deref(), Some("aarch64"));
        assert_eq!(s.name, "Install Node.js packages (ARM): ms");
        let long = py(&(0..40)
            .map(|i| format!("package-with-a-long-name-{i}\n"))
            .collect::<String>());
        assert!(
            install_spec(&long, "img", "x86_64", Priority::Normal)
                .unwrap()
                .name
                .len()
                <= 120
        );
    }

    fn group(pc_used: u64, pi_used: u64, installs: [bool; 2]) -> Vec<Candidate> {
        use crate::fairshare::tests::computer;
        let mut pc = computer("pc", pc_used);
        let mut pi = computer("pi", pi_used);
        pi.arch = "aarch64".into();
        pc.policy.workloads.allow_package_installs = installs[0];
        pi.policy.workloads.allow_package_installs = installs[1];
        vec![pc, pi]
    }

    fn stands<const N: usize>(list: [(&str, Stand); N]) -> Installed {
        Installed {
            by_arch: list.into_iter().map(|(a, s)| (a.into(), s)).collect(),
            copy: None,
        }
    }

    /// What the job does next, as placement asks: the computers without a copy are ruled out
    /// first. `None`: a computer takes the job.
    fn next(i: &Installed, spec: &JobSpec, mut group: Vec<Candidate>) -> Option<Next> {
        i.mark(&mut group);
        let req = JobRequest {
            spec,
            excluded: &[],
            submitter_device: None,
            input_bytes: 0,
        };
        match nc_scheduler::place(&req, &group).chosen {
            Some(_) => None,
            None => Some(i.next(&req, &group)),
        }
    }

    #[test]
    fn each_processor_type_gets_its_own_packages_where_jobs_need_them() {
        let spec = crate::fairshare::tests::spec(4000, Priority::Normal);
        let install = |a: &str| Some(Next::Install(a.into()));
        let coming = |stuck| Stand::Installing {
            why: "soon".into(),
            stuck,
        };
        let failed = || Stand::Failed("no such package".into());
        let none = stands([]);

        // Where the job would run now; only an owner who allows installs counts, if any does.
        assert_eq!(
            next(&none, &spec, group(8000, 0, [true, true])),
            install("aarch64")
        );
        assert_eq!(
            next(&none, &spec, group(0, 8000, [true, true])),
            install("x86_64")
        );
        assert_eq!(
            next(&none, &spec, group(0, 0, [false, true])),
            install("aarch64")
        );
        // Everyone busy: the type most computers have. Nobody allows it: the job says so.
        let mut three = group(8000, 8000, [true, true]);
        three.push(three[0].clone());
        assert_eq!(next(&none, &spec, three), install("x86_64"));
        assert!(matches!(
            next(&none, &spec, group(0, 8000, [false, false])),
            Some(Next::Install(a)) if a == "x86_64"
        ));
        assert_eq!(next(&none, &spec, vec![]), Some(Next::Wait));

        // Installed for the PC only: it runs there, never on the Pi.
        let pc = stands([("x86_64", Stand::Ready)]);
        assert_eq!(next(&pc, &spec, group(0, 0, [true, true])), None);
        let mut marked = group(0, 0, [true, true]);
        pc.mark(&mut marked);
        assert_eq!(marked[0].packages_missing, None);
        assert_eq!(
            marked[1].packages_missing.as_deref(),
            Some("its packages are not installed for an ARM processor")
        );
        // The PC is busy: the idle Pi gets its own copy, if its owner allows installs.
        assert_eq!(
            next(&pc, &spec, group(8000, 0, [true, true])),
            install("aarch64")
        );
        assert_eq!(
            next(&pc, &spec, group(8000, 0, [true, false])),
            Some(Next::Wait)
        );
        assert_eq!(
            next(&pc, &spec, group(8000, 8000, [true, true])),
            Some(Next::Wait)
        );
        // A job that may only run on the Pi needs its copy.
        let mut only_pi = spec.clone();
        let both = group(0, 0, [true, true]);
        only_pi.placement.pin_device = Some(both[1].device_id);
        assert_eq!(next(&pc, &only_pi, both), install("aarch64"));

        // One on its way is enough, unless no computer takes it.
        let soon = stands([("x86_64", coming(false))]);
        assert_eq!(
            next(&soon, &spec, group(0, 0, [true, true])),
            Some(Next::WaitForPackages("soon".into()))
        );
        let stuck = stands([("x86_64", coming(true))]);
        assert_eq!(
            next(&stuck, &spec, group(0, 0, [false, true])),
            install("aarch64")
        );
        assert_eq!(
            next(&stuck, &spec, group(0, 0, [false, false])),
            Some(Next::WaitForPackages("soon".into()))
        );

        // Not to be had for one type: the other may work. For none: the job fails.
        let bad = stands([("aarch64", failed())]);
        assert_eq!(
            next(&bad, &spec, group(0, 0, [true, true])),
            install("x86_64")
        );
        assert_eq!(
            next(&bad, &only_pi, group(0, 0, [false, true])),
            Some(Next::Fail("no such package".into()))
        );
        let worse = stands([("aarch64", failed()), ("x86_64", failed())]);
        assert_eq!(
            next(&worse, &spec, group(0, 0, [true, true])),
            Some(Next::Fail("no such package".into()))
        );
        let one_works = stands([("aarch64", failed()), ("x86_64", Stand::Ready)]);
        assert_eq!(
            next(&one_works, &spec, group(8000, 0, [true, true])),
            Some(Next::Wait)
        );
    }
}
