use super::*;

#[test]
fn tls_material_is_a_complete_chain() {
    let t = TlsMaterial::generate().unwrap();
    for pem in [&t.ca_cert, &t.server_cert, &t.client_cert] {
        assert!(pem.starts_with("-----BEGIN CERTIFICATE-----"), "{pem}");
    }
    for pem in [&t.server_key, &t.client_key] {
        assert!(pem.contains("PRIVATE KEY-----"), "{pem}");
    }
    // Fresh every time: a captured certificate is useless for the next start.
    let u = TlsMaterial::generate().unwrap();
    assert_ne!(t.ca_cert, u.ca_cert);
    assert_ne!(t.client_key, u.client_key);
}

#[test]
fn bundle_has_every_section_in_order_and_no_client_key() {
    let t = TlsMaterial::generate().unwrap();
    let b = bundle(
        &t,
        47631,
        Path::new(r"C:\Users\x\AppData\Local\Ncompute\work"),
    );
    let heads: Vec<&str> = b
        .lines()
        .filter(|l| l.starts_with("-----NCOMPUTE "))
        .collect();
    assert_eq!(
        heads,
        [
            "-----NCOMPUTE ca.pem-----",
            "-----NCOMPUTE cert.pem-----",
            "-----NCOMPUTE key.pem-----",
            "-----NCOMPUTE port-----",
            "-----NCOMPUTE work-----",
            "-----NCOMPUTE end-----"
        ]
    );
    assert!(b.contains("\n47631\n"));
    assert!(b.contains(r"C:\Users\x\AppData\Local\Ncompute\work"));
    // The engine gets its own key, never the agent's.
    assert!(!b.contains(t.client_key.trim()));
    assert!(!b.contains('\r'));
}

#[test]
fn wsl_output_in_utf16_or_utf8() {
    let utf16: Vec<u8> = "ncompute-engine\r\nUbuntu\r\n"
        .encode_utf16()
        .flat_map(|u| u.to_le_bytes())
        .collect();
    assert_eq!(decode_wsl_output(&utf16), "ncompute-engine\r\nUbuntu\r\n");
    assert_eq!(decode_wsl_output(b"docker-desktop\n"), "docker-desktop\n");
}

#[test]
fn ready_line() {
    assert_eq!(
        parse_ready(" gpu=1 version=0.1.0-docker29.9.3"),
        (true, "0.1.0-docker29.9.3".to_string())
    );
    assert_eq!(parse_ready(" gpu=0 version=x"), (false, "x".to_string()));
}

#[test]
fn virtualization_errors_mean_wsl_is_not_ready() {
    assert!(mentions_virtualization(
        "Please enable the Virtual Machine Platform Windows feature and ensure virtualization is enabled in the BIOS."
    ));
    assert!(!mentions_virtualization(
        "The file cannot be accessed by the system."
    ));
}

/// End to end on a real Windows machine with WSL 2 (opt-in):
///
/// ```text
/// $env:NC_ENGINE_ROOTFS = "...\resources\engine\engine-rootfs.tar.gz"
/// $env:NC_ENGINE_TEST_IMAGE = "...\worker-python.tar"   # docker save ncompute/worker-python:3.12-cpu
/// cargo test -p nc-engine -- --ignored --nocapture
/// ```
///
/// Installs a throwaway distro, starts it, loads the image over the TLS API, runs a
/// hardened job whose output must appear in the Windows job folder, then removes it all.
#[tokio::test]
#[ignore = "needs Windows, WSL 2 and the engine bundle (see doc comment)"]
async fn engine_end_to_end() {
    use nc_executor::{NetworkAccess, SandboxSpec, prepare_workspace};
    let (Ok(rootfs), Ok(image_tar)) = (
        std::env::var("NC_ENGINE_ROOTFS"),
        std::env::var("NC_ENGINE_TEST_IMAGE"),
    ) else {
        eprintln!("skipping: set NC_ENGINE_ROOTFS and NC_ENGINE_TEST_IMAGE");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::from_bundle(
        PathBuf::from(rootfs),
        tmp.path().join("engine"),
        tmp.path().join("work"),
    )
    .unwrap();
    cfg.distro = format!("ncompute-engine-test-{}", std::process::id());
    let engine = ManagedEngine::new(cfg.clone());

    let t0 = std::time::Instant::now();
    let started = engine.start().await.unwrap();
    eprintln!(
        "engine {} up in {:?} (gpu: {})",
        started.version,
        t0.elapsed(),
        started.gpu
    );
    assert!(matches!(engine.status(), EngineStatus::Running { .. }));
    let sb = started.sandbox;

    let image = "ncompute/worker-python:3.12-cpu";
    let t1 = std::time::Instant::now();
    sb.load_image(Path::new(&image_tar)).await.unwrap();
    let id = sb.image_id(image).await.expect("image loaded");
    eprintln!("loaded {image} ({id}) in {:?}", t1.elapsed());

    let ws = cfg.work_dir.join("job-1");
    prepare_workspace(&ws).unwrap();
    std::fs::write(
        ws.join("in").join("main.py"),
        r#"
import json, os, socket
r = {"uid": os.getuid(), "mounts": open("/proc/mounts").read().count("drvfs") }
try:
    open("/etc/probe", "w"); r["rootfs_writable"] = True
except OSError: r["rootfs_writable"] = False
try:
    socket.create_connection(("1.1.1.1", 53), timeout=2); r["network"] = True
except OSError: r["network"] = False
r["windows_drive_visible"] = os.path.exists("/mnt/c")
json.dump(r, open("/nc/out/probe.json", "w"))
"#,
    )
    .unwrap();
    let spec = SandboxSpec {
        name: format!("nc-engine-test-{}", std::process::id()),
        image: image.into(),
        args: vec!["/nc/in/main.py".into()],
        env: Default::default(),
        job_id: "job-1".into(),
        epoch: 1,
        cpu_millicores: 1000,
        memory_bytes: 256 << 20,
        pids_limit: 64,
        gpu_uuid: None,
        gpu_memory_fraction: None,
        network: NetworkAccess::None,
        workspace: ws.clone(),
        volumes: vec![],
        scratch: false,
        owner: "nc-engine-tests".into(),
    };
    let task = sb.launch(&spec).await.unwrap();
    let exit = sb.wait(&task.container_id).await.unwrap();
    sb.remove(&task.container_id).await.unwrap();
    assert_eq!(exit.exit_code, 0, "{exit:?}");
    let probe: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ws.join("out").join("probe.json")).unwrap())
            .unwrap();
    eprintln!("probe: {probe}");
    assert_eq!(probe["uid"], 65534);
    assert_eq!(probe["rootfs_writable"], false);
    assert_eq!(probe["network"], false);
    assert_eq!(probe["windows_drive_visible"], false);

    // GPU (optional): NC_ENGINE_TEST_GPU_IMAGE = docker save of ncompute/worker-pytorch:2.14.1-cu130.
    if let Ok(gpu_tar) = std::env::var("NC_ENGINE_TEST_GPU_IMAGE")
        && started.gpu
    {
        let uuid = std::process::Command::new("nvidia-smi")
            .args(["--query-gpu=uuid", "--format=csv,noheader"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.lines().next().map(|l| l.trim().to_string()))
            .expect("nvidia-smi lists a GPU");
        let gpu_image = "ncompute/worker-pytorch:2.14.1-cu130";
        let t2 = std::time::Instant::now();
        sb.load_image(Path::new(&gpu_tar)).await.unwrap();
        eprintln!("loaded {gpu_image} in {:?}", t2.elapsed());
        let ws = cfg.work_dir.join("job-gpu");
        prepare_workspace(&ws).unwrap();
        std::fs::write(
            ws.join("in").join("main.py"),
            r#"
import json, torch
r = {"cuda": torch.cuda.is_available(), "count": torch.cuda.device_count()}
if r["cuda"]:
    r["name"] = torch.cuda.get_device_name(0)
    g = torch.Generator(device="cuda").manual_seed(7)
    a = torch.randn(1024, 1024, device="cuda", generator=g)
    r["matmul_finite"] = bool(torch.isfinite(a @ a).all().item())
json.dump(r, open("/nc/out/gpu.json", "w"))
"#,
        )
        .unwrap();
        let spec = SandboxSpec {
            name: format!("nc-engine-test-gpu-{}", std::process::id()),
            image: gpu_image.into(),
            job_id: "job-gpu".into(),
            memory_bytes: 2 << 30,
            gpu_uuid: Some(uuid),
            gpu_memory_fraction: None,
            workspace: ws.clone(),
            volumes: vec![],
            scratch: false,
            ..spec
        };
        let task = sb.launch(&spec).await.unwrap();
        let exit = sb.wait(&task.container_id).await.unwrap();
        sb.remove(&task.container_id).await.unwrap();
        assert_eq!(exit.exit_code, 0, "{exit:?}");
        let gpu: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(ws.join("out").join("gpu.json")).unwrap(),
        )
        .unwrap();
        eprintln!("gpu: {gpu}");
        assert_eq!(gpu["cuda"], true);
        assert_eq!(gpu["count"], 1);
        assert_eq!(gpu["matmul_finite"], true);
    }

    engine.stop().await;
    assert_eq!(engine.status(), EngineStatus::Stopped);
    engine.remove().await.unwrap();
    assert!(!distros().await.contains(&cfg.distro));
}

#[test]
fn in_place_updates_keep_engine_data_and_run_without_a_shell() {
    let a = update_args("ncompute-engine");
    assert_eq!(
        &a[..6],
        ["-d", "ncompute-engine", "-u", "root", "-e", "tar"],
        "tar runs directly, not through a shell"
    );
    let anchored = a.iter().position(|x| x == "--anchored").unwrap();
    let first_exclude = a.iter().position(|x| x.starts_with("--exclude=")).unwrap();
    assert!(anchored < first_exclude, "exclusions are anchored");
    for keep in [
        "--exclude=var/lib/ncompute",
        "--exclude=./var/lib/ncompute",
        "--exclude=nc-work",
        "--exclude=proc",
        "--exclude=dev",
    ] {
        assert!(a.iter().any(|x| x == keep), "{keep}");
    }
    // The data root the exclusion protects is the one the engine uses.
    let daemon: serde_json::Value =
        serde_json::from_str(include_str!("../../../deploy/engine/daemon.json")).unwrap();
    assert!(
        daemon["data-root"]
            .as_str()
            .unwrap()
            .starts_with("/var/lib/ncompute/")
    );
}

/// An engine update keeps loaded images (opt-in, same requirements as `engine_end_to_end`):
/// installs a throwaway distro, loads the image, pretends the installed engine is older,
/// starts again (the in-place update runs) and checks the image is still there.
#[tokio::test]
#[ignore = "needs Windows, WSL 2 and the engine bundle (see engine_end_to_end)"]
async fn engine_update_keeps_job_environments() {
    let (Ok(rootfs), Ok(image_tar)) = (
        std::env::var("NC_ENGINE_ROOTFS"),
        std::env::var("NC_ENGINE_TEST_IMAGE"),
    ) else {
        eprintln!("skipping: set NC_ENGINE_ROOTFS and NC_ENGINE_TEST_IMAGE");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut cfg = EngineConfig::from_bundle(
        PathBuf::from(rootfs),
        tmp.path().join("engine"),
        tmp.path().join("work"),
    )
    .unwrap();
    cfg.distro = format!("ncompute-engine-update-{}", std::process::id());
    let engine = ManagedEngine::new(cfg.clone());
    let image = "ncompute/worker-python:3.12-cpu";
    let sb = engine.start().await.unwrap().sandbox;
    sb.load_image(Path::new(&image_tar)).await.unwrap();
    let id = sb.image_id(image).await.expect("image loaded");
    engine.stop().await;

    let out = run(
        [
            "-d",
            cfg.distro.as_str(),
            "-u",
            "root",
            "-e",
            "sh",
            "-c",
            "echo older > /opt/ncompute/VERSION",
        ],
        Duration::from_secs(120),
    )
    .await
    .unwrap();
    assert!(out.ok, "{}", out.text());

    let t0 = std::time::Instant::now();
    let started = engine.start().await.unwrap();
    eprintln!("updated and started in {:?}", t0.elapsed());
    assert_eq!(started.version, cfg.version);
    assert_eq!(
        started.sandbox.image_id(image).await.as_deref(),
        Some(id.as_str()),
        "the image survived the update"
    );
    engine.remove().await.unwrap();
}
