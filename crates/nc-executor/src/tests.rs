//! Executor tests against the real Docker engine. They need the
//! `ncompute/worker-python:3.12-cpu` image (see deploy/docker/worker-python) and are skipped,
//! with a message, when Docker or the image is unavailable.

use super::*;
use std::time::Duration;

const IMAGE: &str = "ncompute/worker-python:3.12-cpu";

async fn sandbox() -> Option<Sandbox> {
    match Sandbox::connect().await {
        Ok(s) if s.has_image(IMAGE).await => Some(s),
        Ok(_) => {
            eprintln!("skipping: image {IMAGE} not built");
            None
        }
        Err(e) => {
            eprintln!("skipping: docker unavailable: {e}");
            None
        }
    }
}

fn spec(ws: &Path, name: &str, script: &str, memory: u64) -> SandboxSpec {
    prepare_workspace(ws).unwrap();
    std::fs::write(ws.join("in").join("main.py"), script).unwrap();
    SandboxSpec {
        name: name.into(),
        image: IMAGE.into(),
        args: vec!["/nc/in/main.py".into()],
        env: BTreeMap::new(),
        job_id: name.into(),
        epoch: 1,
        cpu_millicores: 1000,
        memory_bytes: memory,
        pids_limit: 64,
        gpu_uuid: None,
        gpu_memory_fraction: None,
        network: NetworkAccess::None,
        workspace: ws.to_path_buf(),
        volumes: vec![],
        scratch: false,
        owner: "nc-executor-tests".into(),
    }
}

async fn collect(mut t: RunningTask) -> Vec<TaskEvent> {
    let mut out = Vec::new();
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_secs(60), t.events.recv()).await {
        out.push(e);
    }
    out
}

#[tokio::test]
async fn runs_workload_reports_progress_and_result() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-{}", std::process::id());
    let script = r#"
import ncompute, sys
for i in range(5):
    ncompute.progress((i + 1) / 5, step=i)
print("plain stdout line")
print("to stderr", file=sys.stderr)
ncompute.result({"sum": sum(range(1000))})
"#;
    let s = spec(dir.path(), &name, script, 256 << 20);
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let progress = events
        .iter()
        .filter(|e| matches!(e, TaskEvent::Workload(WorkloadEvent::Progress { .. })))
        .count();
    assert_eq!(progress, 5);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TaskEvent::Output { stderr: true, .. }))
    );
    let result = std::fs::read_to_string(dir.path().join("out").join("result.json")).unwrap();
    assert_eq!(result, r#"{"sum": 499500}"#);
}

/// On Linux the workload's files belong to the sandbox user: what it kept to itself is opened to
/// the agent, which can then also delete the folders. A link is not followed.
#[tokio::test]
async fn what_a_workload_kept_to_itself_is_opened_to_the_agent() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-open-{}", std::process::id());
    let script = r#"
import os
os.umask(0o077)
os.makedirs("/nc/out/objects/model")
os.makedirs("/nc/ckpt/1")
for path in ("/nc/out/objects/model/weights", "/nc/out/private.txt", "/nc/ckpt/1/state"):
    with open(path, "w") as f:
        f.write("kept")
os.symlink("/nc/in/main.py", "/nc/out/objects/model/link")
"#;
    let mut s = spec(dir.path(), &name, script, 256 << 20);
    s.owner = name.clone(); // the other tests' containers do not count below
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let files = [
        "out/objects/model/weights",
        "out/private.txt",
        "ckpt/1/state",
    ];
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        // Root reads everything.
        if std::fs::metadata(dir.path()).unwrap().uid() != 0 {
            for f in files {
                let e = std::fs::read(dir.path().join(f)).unwrap_err();
                assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied, "{f}");
            }
        }
    }
    sb.open_results(&s.owner, &s.image, dir.path())
        .await
        .unwrap();
    for f in files {
        assert_eq!(std::fs::read(dir.path().join(f)).unwrap(), b"kept", "{f}");
    }
    assert_eq!(
        std::fs::read_to_string(dir.path().join("in/main.py")).unwrap(),
        script
    );
    // The container for it is gone, and so is everything the workload made.
    let left = sb.list_managed(&s.owner).await.unwrap();
    assert!(left.is_empty(), "{left:?}");
    std::fs::remove_dir_all(dir.path().join("out")).unwrap();
    std::fs::remove_dir_all(dir.path().join("ckpt")).unwrap();
}

#[tokio::test]
async fn sandbox_is_hardened() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-hard-{}", std::process::id());
    // Every probe must fail inside the sandbox; the script reports what it observed.
    let script = r#"
import json, os, socket
r = {}
r["uid"] = os.getuid()
try:
    open("/etc/nc-probe", "w"); r["rootfs_writable"] = True
except OSError: r["rootfs_writable"] = False
try:
    open("/nc/in/probe", "w"); r["inputs_writable"] = True
except OSError: r["inputs_writable"] = False
try:
    socket.create_connection(("1.1.1.1", 53), timeout=2); r["network"] = True
except OSError: r["network"] = False
caps = [l for l in open("/proc/self/status") if l.startswith("CapEff")][0].split()[1]
r["cap_eff"] = caps
r["no_new_privs"] = [l for l in open("/proc/self/status") if l.startswith("NoNewPrivs")][0].split()[1]
os.makedirs("/nc/out", exist_ok=True)
json.dump(r, open("/nc/out/probe.json", "w"))
"#;
    let s = spec(dir.path(), &name, script, 128 << 20);
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let r: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("out/probe.json")).unwrap())
            .unwrap();
    assert_eq!(r["uid"], 65534, "must not run as root");
    assert_eq!(r["rootfs_writable"], false);
    assert_eq!(r["inputs_writable"], false);
    assert_eq!(r["network"], false);
    assert_eq!(r["cap_eff"], "0000000000000000", "all capabilities dropped");
    assert_eq!(r["no_new_privs"], "1");
}

#[tokio::test]
async fn memory_limit_triggers_oom_kill() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-oom-{}", std::process::id());
    let script = "x = []\nwhile True:\n    x.append(bytearray(16 * 1024 * 1024))\n";
    let s = spec(dir.path(), &name, script, 96 << 20);
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    drop(task);
    sb.remove(&id).await.unwrap();
    assert!(exit.oom_killed, "expected OOM kill, got {exit:?}");
}

#[tokio::test]
async fn stop_and_reconcile() {
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-stop-{}", std::process::id());
    let s = spec(
        dir.path(),
        &name,
        "import time\nwhile True: time.sleep(1)\n",
        64 << 20,
    );
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let listed = sb.list_managed("nc-executor-tests").await.unwrap();
    assert!(
        listed
            .iter()
            .any(|c| c.id == id && c.running && c.job_id.as_deref() == Some(name.as_str()))
    );
    let t0 = std::time::Instant::now();
    sb.stop(&id, 2).await.unwrap();
    let exit = sb.wait(&id).await.unwrap();
    assert!(t0.elapsed() < Duration::from_secs(10));
    assert_ne!(exit.exit_code, 0);
    sb.remove(&id).await.unwrap();
    assert!(
        !sb.list_managed("nc-executor-tests")
            .await
            .unwrap()
            .iter()
            .any(|c| c.id == id)
    );
}

/// Network access goes only through the egress proxy: no direct route, no private or
/// metadata addresses, no other jobs, and the owner's allow-list holds.
#[tokio::test]
async fn proxied_network_reaches_only_public_allowed_destinations() {
    let Some(sb) = sandbox().await else { return };
    if !sb.has_image(EGRESS_IMAGE).await {
        eprintln!("skipping: image {EGRESS_IMAGE} not built (deploy/docker/egress-proxy)");
        return;
    }
    let owner = format!("nc-executor-egress-test-{}", std::process::id());
    let script = r#"
import json, os, socket
r = {"proxy": os.environ.get("HTTPS_PROXY")}
def direct(host, port):
    try:
        socket.create_connection((host, port), timeout=3).close(); return "open"
    except OSError as e: return type(e).__name__
def via_proxy(target):
    s = socket.create_connection(("nc-egress", 3128), timeout=10)
    s.sendall(f"CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n".encode())
    line = s.makefile("rb").readline().decode().strip()
    s.close(); return line
r["direct_public"] = direct("1.1.1.1", 443)
r["direct_dns"] = direct("8.8.8.8", 53)
r["metadata"] = via_proxy("169.254.169.254:80")
r["private"] = via_proxy("192.168.1.1:443")
r["loopback_name"] = via_proxy("localhost:443")
r["off_list"] = via_proxy("example.com:443")
r["bad_port"] = via_proxy("pypi.org:22")
r["allowed"] = via_proxy("pypi.org:443")
try:
    socket.getaddrinfo("pypi.org", 443); r["dns"] = "resolves"
except OSError: r["dns"] = "blocked"
json.dump(r, open("/nc/out/egress.json", "w"))
"#;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-egress-{}", std::process::id());
    let mut s = spec(dir.path(), &name, script, 128 << 20);
    s.owner = owner.clone();
    s.network = NetworkAccess::Proxied {
        allow: vec!["pypi.org".into(), "*.pythonhosted.org".into()],
    };
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    // The job network went with the container; the proxy stays for the next job.
    assert_eq!(sb.remove_managed_networks(&owner).await.unwrap(), 0);
    let _ = sb.remove(&egress::proxy_name(&owner)).await;
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let r: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("out/egress.json")).unwrap())
            .unwrap();
    assert_eq!(r["proxy"], "http://nc-egress:3128");
    assert_ne!(r["direct_public"], "open", "{r}");
    assert_ne!(r["direct_dns"], "open", "{r}");
    assert_eq!(r["dns"], "blocked", "{r}");
    for k in [
        "metadata",
        "private",
        "loopback_name",
        "off_list",
        "bad_port",
    ] {
        assert!(
            r[k].as_str().unwrap().starts_with("HTTP/1.1 403"),
            "{k}: {r}"
        );
    }
    // Allowed and public: tunnelled (200), or 502 when this machine has no internet.
    let allowed = r["allowed"].as_str().unwrap();
    assert!(
        allowed.starts_with("HTTP/1.1 200") || allowed.starts_with("HTTP/1.1 502"),
        "{r}"
    );
    eprintln!("allowed destination: {allowed}");
}

fn gpu_uuid() -> Option<String> {
    let uuid = std::env::var("NC_TEST_GPU_UUID").ok().or_else(|| {
        let out = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=uuid", "--format=csv,noheader"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout)
            .ok()?
            .lines()
            .next()
            .map(|l| l.trim().to_string())
    });
    let uuid = uuid.filter(|u| u.starts_with("GPU-"));
    if uuid.is_none() {
        eprintln!("skipping: no NVIDIA GPU");
    }
    uuid
}

#[test]
fn only_a_pytorch_that_knows_the_limit_is_given_one() {
    use crate::{limit_gpu_memory, limits_gpu_memory};
    for yes in [
        "ncompute worker (PyTorch 2.14.1, cu130)",
        "PyTorch 2.20",
        "PyTorch 3.0.0",
    ] {
        assert!(limits_gpu_memory(yes), "{yes}");
    }
    for no in [
        "ncompute worker (PyTorch 2.5.1, cu121)",
        "ncompute worker (python, cpu)",
        "PyTorch 2.x",
        "",
    ] {
        assert!(!limits_gpu_memory(no), "{no}");
    }

    let mut env = vec!["A=1".to_string()];
    limit_gpu_memory(&mut env, 0.75);
    assert_eq!(
        env,
        [
            "A=1",
            "PYTORCH_ALLOC_CONF=per_process_memory_fraction:0.7500"
        ]
    );
    // The job's own allocator settings stay, under the name PyTorch reads first; the limit wins.
    let mut env = vec![
        "PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True,per_process_memory_fraction:1.0"
            .to_string(),
    ];
    limit_gpu_memory(&mut env, 0.5);
    assert_eq!(
        env,
        [
            "PYTORCH_ALLOC_CONF=expandable_segments:True,per_process_memory_fraction:1.0,per_process_memory_fraction:0.5000"
        ]
    );
}

/// A job cannot take more of the card than its owner shares. Needs an NVIDIA GPU with 2 GiB or
/// more and the release's CUDA image; skipped otherwise.
#[tokio::test]
async fn a_job_stays_within_the_shared_graphics_memory() {
    const CUDA_IMAGE: &str = "ncompute/worker-pytorch:2.14.1-cu130";
    let Some(sb) = sandbox().await else { return };
    if !sb.has_image(CUDA_IMAGE).await {
        eprintln!("skipping: image {CUDA_IMAGE} not built (scripts/build-ai-runtime.ps1)");
        return;
    }
    let Some(uuid) = gpu_uuid() else { return };
    let script = r#"
import json, torch
total, held = torch.cuda.get_device_properties(0).total_memory, []
try:
    while len(held) * 2**26 < total: held.append(torch.ones(2**24, device="cuda"))
    error = None
except torch.cuda.OutOfMemoryError as e: error = str(e)
json.dump({"share": len(held) * 2**26 / total, "error": error}, open("/nc/out/gpu.json", "w"))
"#;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-vram-{}", std::process::id());
    let mut s = spec(dir.path(), &name, script, 3 << 30);
    s.image = CUDA_IMAGE.into();
    s.args = vec!["/nc/in/main.py".into()];
    s.gpu_uuid = Some(uuid);
    s.gpu_memory_fraction = Some(0.25);
    // What the job asks for itself does not lift the owner's limit.
    s.env.insert(
        "PYTORCH_CUDA_ALLOC_CONF".into(),
        "per_process_memory_fraction:1.0".into(),
    );
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let r: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("out/gpu.json")).unwrap())
            .unwrap();
    eprintln!("limited to a quarter of the card: {r}");
    let share = r["share"].as_f64().unwrap();
    assert!((0.1..=0.25).contains(&share), "{r}");
    assert!(
        r["error"]
            .as_str()
            .unwrap_or_default()
            .contains("out of memory"),
        "{r}"
    );
}

/// Phase 6: a granted GPU reaches the hardened sandbox (`--gpus device=<uuid>`), CUDA works
/// as the unprivileged user with a read-only root, and nothing else changes. Needs an NVIDIA
/// GPU (`nvidia-smi`) and `ncompute/worker-pytorch:2.14.1-cu130`; skipped otherwise.
#[tokio::test]
async fn granted_gpu_runs_cuda_in_the_hardened_sandbox() {
    const CUDA_IMAGE: &str = "ncompute/worker-pytorch:2.14.1-cu130";
    let Some(sb) = sandbox().await else { return };
    if !sb.has_image(CUDA_IMAGE).await {
        eprintln!("skipping: image {CUDA_IMAGE} not built (deploy/docker/worker-pytorch-cuda)");
        return;
    }
    let Some(uuid) = gpu_uuid() else { return };
    let script = r#"
import json, os, torch
r = {"uid": os.getuid(), "available": torch.cuda.is_available()}
if r["available"]:
    r["count"] = torch.cuda.device_count()
    r["name"] = torch.cuda.get_device_name(0)
    a = torch.randn(1024, 1024, device="cuda")
    b = a @ a
    torch.cuda.synchronize()
    r["matmul_finite"] = bool(torch.isfinite(b).all())
    r["vram_bytes"] = torch.cuda.get_device_properties(0).total_memory
try:
    open("/etc/probe", "w"); r["rootfs_writable"] = True
except OSError: r["rootfs_writable"] = False
json.dump(r, open("/nc/out/gpu.json", "w"))
"#;
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-gpu-{}", std::process::id());
    let mut s = spec(dir.path(), &name, script, 2 << 30);
    s.image = CUDA_IMAGE.into();
    s.args = vec!["/nc/in/main.py".into()];
    s.gpu_uuid = Some(uuid.clone());
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let r: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("out/gpu.json")).unwrap())
            .unwrap();
    eprintln!("GPU sandbox: {r}");
    assert_eq!(r["uid"], 65534);
    assert_eq!(r["rootfs_writable"], false);
    assert_eq!(r["available"], true, "CUDA not visible in the sandbox: {r}");
    assert_eq!(r["count"], 1, "exactly the granted GPU");
    assert_eq!(r["matmul_finite"], true);
}

#[tokio::test]
async fn relays_connections_to_a_port_the_workload_serves() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let Some(sb) = sandbox().await else { return };
    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-relay-{}", std::process::id());
    // An echo server on the sandbox's loopback that upper-cases what it gets, one line per
    // connection; it starts listening after a moment.
    let script = r#"
import socket, threading, time
time.sleep(1.5)
srv = socket.socket(); srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(("127.0.0.1", 8765)); srv.listen(8)
def serve(c):
    data = b""
    while not data.endswith(b"\n"):
        b = c.recv(65536)
        if not b:
            break
        data += b
    c.sendall(data.upper()); c.close()
while True:
    c, _ = srv.accept()
    threading.Thread(target=serve, args=(c,), daemon=True).start()
"#;
    let task = sb
        .launch(&spec(dir.path(), &name, script, 128 << 20))
        .await
        .unwrap();
    let cid = task.container_id.clone();
    // Not listening yet: the relay says so.
    match sb.connect_port(&cid, 8765, true).await {
        Err(relay::RelayError::NotReady(_)) => {}
        Err(e) => panic!("unexpected error: {e}"),
        Ok(_) => {} // the server was quick
    }
    let mut ready = false;
    for _ in 0..40 {
        if sb.connect_port(&cid, 8765, true).await.is_ok() {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(ready, "the server never accepted connections");

    // A connection, bytes both ways, binary-safe and larger than one frame.
    let mut payload: Vec<u8> = (0..200_000u32)
        .map(|i| b"abcxyz\x00\xff"[i as usize % 8])
        .collect();
    payload.retain(|b| *b != b'\n');
    payload.push(b'\n');
    let conn = sb.connect_port(&cid, 8765, false).await.unwrap();
    let (mut client, server_side) = tokio::io::duplex(1 << 16);
    let (sr, sw) = tokio::io::split(server_side);
    let relay = tokio::spawn(relay::bridge(sr, sw, conn, relay::Until::ServerEnds));
    client.write_all(&payload).await.unwrap();
    client.shutdown().await.unwrap(); // half-close: the server's answer still arrives
    let mut got = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), client.read_to_end(&mut got))
        .await
        .expect("answer in time")
        .unwrap();
    assert_eq!(got, payload.to_ascii_uppercase());
    let (sent, received) = relay.await.unwrap().unwrap();
    assert_eq!(received, payload.len() as u64);
    assert!(sent <= payload.len() as u64);

    // Nothing on another port.
    assert!(matches!(
        sb.connect_port(&cid, 8766, true).await,
        Err(relay::RelayError::NotReady(_))
    ));
    sb.remove(&cid).await.unwrap();
}

/// The Ncompute engine's API is reached over mutual TLS. With two crypto providers compiled in
/// and no process default, building that client panicked, so the app's engine never started.
/// Nothing listens here: the connection must fail as an error, after the client was built.
#[tokio::test]
async fn a_tls_engine_that_does_not_answer_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let write = |name: &str, pem: String| {
        let p = dir.path().join(name);
        std::fs::write(&p, pem).unwrap();
        p
    };
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let endpoint = Endpoint::Tls {
        addr: format!("127.0.0.1:{port}"),
        client_key: write("key.pem", key.serialize_pem()),
        client_cert: write("cert.pem", cert.pem()),
        ca: write("ca.pem", cert.pem()),
    };
    let r = Sandbox::connect_to(&endpoint, EngineLayout::default()).await;
    assert!(matches!(r, Err(ExecError::Unavailable(_))));
    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
}

/// A plain file entry of a tar archive.
fn tar_file(path: &str, data: &[u8]) -> Vec<u8> {
    let mut h = [0u8; 512];
    h[..path.len()].copy_from_slice(path.as_bytes());
    h[100..108].copy_from_slice(b"0000644\0");
    h[108..116].copy_from_slice(b"0000000\0");
    h[116..124].copy_from_slice(b"0000000\0");
    h[124..136].copy_from_slice(format!("{:011o}\0", data.len()).as_bytes());
    h[136..148].copy_from_slice(b"00000000000\0");
    h[148..156].copy_from_slice(b"        ");
    h[156] = b'0';
    h[257..265].copy_from_slice(b"ustar\x0000");
    let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    let mut out = h.to_vec();
    out.extend_from_slice(data);
    out.resize(out.len().next_multiple_of(512), 0);
    out
}

/// A filled volume is readable and read-only in a job; the scratch folder is writable, runs
/// native code from it, and goes with the container.
#[tokio::test]
async fn volumes_and_scratch() {
    let Some(sb) = sandbox().await else { return };
    let owner = "nc-executor-tests";
    let vol = format!("nc-test-env-{}", std::process::id());
    let mut tar = tar_file("greeting.py", b"TEXT = 'from the volume'\n");
    tar.resize(tar.len() + 1024, 0);
    sb.fill_volume(
        owner,
        &vol,
        IMAGE,
        futures::stream::iter([bytes::Bytes::from(tar)]),
    )
    .await
    .unwrap();
    assert!(sb.has_volume(&vol).await);
    assert!(sb.list_volumes(owner).await.unwrap().contains(&vol));

    let dir = tempfile::tempdir().unwrap();
    let name = format!("nc-test-vol-{}", std::process::id());
    let mut s = spec(
        dir.path(),
        &name,
        r#"
import os, sys, ncompute
sys.path.insert(0, "/nc/in/env")
import greeting
def refused(p):
    try:
        open(p, "w").close()
        return False
    except OSError:
        return True
b = os.environ["NC_BUILD_DIR"]
os.makedirs(b + "/x")
open(b + "/x/f", "w").write("ok")
ncompute.result({"text": greeting.TEXT, "env_ro": refused("/nc/in/env/new"), "root_ro": refused("/nc/build/new"), "build": open(b + "/x/f").read()})
"#,
        256 << 20,
    );
    std::fs::create_dir_all(dir.path().join("in/env")).unwrap();
    s.volumes = vec![VolumeMount {
        volume: vol.clone(),
        target: "/nc/in/env".into(),
    }];
    s.scratch = true;
    let task = sb.launch(&s).await.unwrap();
    let id = task.container_id.clone();
    assert!(sb.remove_volume(&vol).await.is_err(), "in use");
    let anonymous = |c: bollard::models::ContainerInspectResponse| {
        c.mounts
            .unwrap_or_default()
            .into_iter()
            .find(|m| m.destination.as_deref() == Some(volumes::SCRATCH_MOUNT))
            .and_then(|m| m.name)
    };
    let scratch = anonymous(sb.docker.inspect_container(&id, None).await.unwrap()).unwrap();
    let exit = sb.wait(&id).await.unwrap();
    let events = collect(task).await;
    sb.remove(&id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{events:?}");
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("out/result.json")).unwrap())
            .unwrap();
    assert_eq!(
        result,
        serde_json::json!({ "text": "from the volume", "env_ro": true, "root_ro": true, "build": "ok" })
    );
    assert!(!sb.has_volume(&scratch).await, "the scratch volume is gone");
    sb.remove_volume(&vol).await.unwrap();

    // A broken archive fails the fill and leaves nothing behind.
    let bad = futures::stream::iter([bytes::Bytes::from(vec![7u8; 4096])]);
    assert!(sb.fill_volume(owner, &vol, IMAGE, bad).await.is_err());
    assert!(!sb.has_volume(&vol).await);
}

#[tokio::test]
async fn builds_that_an_update_replaced_are_removed_unless_a_container_uses_them() {
    let Some(sb) = sandbox().await else { return };
    let since = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap();
    let run = format!("{}-{}", std::process::id(), since.as_nanos());
    let label = format!("nc.test={run}");
    let container = async |image: &str| {
        let config = Config {
            image: Some(image.to_owned()),
            ..Default::default()
        };
        let made = sb.docker.create_container::<String, _>(None, config);
        made.await.unwrap().id
    };
    let base = container(IMAGE).await;
    let repo = format!("nc-test-{run}");
    let build = async |tag: &str, version: u32| {
        let options = bollard::image::CommitContainerOptions {
            container: base.clone(),
            repo: repo.clone(),
            tag: tag.to_owned(),
            changes: Some(format!("LABEL {label} version={version}")),
            ..Default::default()
        };
        sb.docker
            .commit_container(options, Config::<String>::default())
            .await
            .unwrap();
        sb.image_id(&format!("{repo}:{tag}")).await.unwrap()
    };
    let replaced = build("worker", 1).await;
    let current = build("worker", 2).await; // takes the name from the first build
    let dropped = build("not-in-this-version", 3).await;
    let used = build("used", 4).await;
    let user = container(&used).await;

    let keep = [current.as_str()];
    let (removed, left) = sb.remove_old_images(&label, &keep).await.unwrap();
    assert_eq!((removed.len(), left), (2, 1), "{removed:?}");
    assert!(sb.has_image(&current).await && sb.has_image(&used).await);
    assert!(!sb.has_image(&replaced).await && !sb.has_image(&dropped).await);
    assert!(sb.has_image(IMAGE).await, "not one with this label");

    // Once nothing uses it any more it goes too.
    sb.remove(&user).await.unwrap();
    let (removed, left) = sb.remove_old_images(&label, &keep).await.unwrap();
    assert_eq!((removed.len(), left), (1, 0), "{removed:?}");
    sb.remove(&base).await.unwrap();
    assert_eq!(sb.remove_old_images(&label, &[]).await.unwrap().1, 0);
}
