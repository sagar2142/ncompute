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
        network: false,
        workspace: ws.to_path_buf(),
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
