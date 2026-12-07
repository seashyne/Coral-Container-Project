//! True Zero-Downtime Live-Restore E2E test:
//! Proves that when `coral-daemon` stops and restarts (e.g. during `coral upgrade`),
//! running containers WITHOUT `--restart` keep their exact Linux PID, in-memory state,
//! and published TCP port serving traffic with 0 ms downtime, and the new daemon instance
//! seamlessly re-attaches full CRI control (`status`, `exec`, `stop`, `rm`).

use super::*;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;

async fn read_tcp_line(port: u16) -> Option<String> {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(2),
        TcpStream::connect(("127.0.0.1", port)),
    )
    .await
    .ok()?
    .ok()?;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut buf)).await;
    Some(String::from_utf8_lossy(&buf).trim().to_string())
}

#[tokio::test]
async fn cri_live_restore_keeps_container_pid_and_tcp_port_alive_across_daemon_restart_e2e() {
    let coral_bin = ensure_coral_binary().clone();
    let rootfs = alpine_rootfs();
    assert!(rootfs.join("bin/sh").exists());

    let daemon_dir = tempdir().unwrap();

    // --- Daemon #1 ---
    let svc1 = CoralDaemonService::new(CoralDaemonConfig {
        state_dir: daemon_dir.path().to_path_buf(),
        images_dir: None,
        coral_bin: coral_bin.clone(),
        default_rootfs: Some(rootfs.clone()),
    });
    svc1.start_boot_auto_resume();
    let listener1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr1 = listener1.local_addr().unwrap();
    let handle1 = tokio::spawn(async move {
        Server::builder()
            .add_service(RuntimeServiceServer::new(svc1.clone()))
            .add_service(ImageServiceServer::new(svc1))
            .serve_with_incoming(TcpListenerStream::new(listener1))
            .await
            .unwrap();
    });

    let mut rt1 = RuntimeServiceClient::connect(format!("http://{addr1}"))
        .await
        .unwrap();

    let pod_id = rt1
        .run_pod_sandbox(RunPodSandboxRequest {
            config: Some(PodSandboxConfig {
                metadata: Some(PodSandboxMetadata {
                    name: "live-restore-pod".into(),
                    uid: "lr-uid-1".into(),
                    namespace: "default".into(),
                    attempt: 0,
                }),
                hostname: "lr-box".into(),
                log_directory: String::new(),
                labels: HashMap::new(),
                annotations: HashMap::new(),
            }),
            runtime_handler: "coral".into(),
        })
        .await
        .unwrap()
        .into_inner()
        .pod_sandbox_id;

    // Start a bridge container with an ephemeral TCP port (`0:18080`) and NO restart policy.
    let mut annotations = HashMap::new();
    annotations.insert("coral.network".into(), "bridge".into());
    annotations.insert("coral.ports".into(), "0:18080/tcp".into());
    annotations.insert("coral.restart".into(), "no".into());

    let ctr_id = rt1
        .create_container(CreateContainerRequest {
            pod_sandbox_id: pod_id.clone(),
            config: Some(ContainerConfig {
                metadata: Some(ContainerMetadata {
                    name: "zero-downtime-web".into(),
                    attempt: 0,
                }),
                image: Some(ImageSpec {
                    image: "alpine:3.20".into(),
                    annotations: HashMap::new(),
                }),
                command: vec!["/bin/sh".into()],
                args: vec![
                    "-c".into(),
                    "echo SESSION_ALIVE_42 > /tmp/token && exec nc -lk -p 18080 -e /bin/sh -c 'echo LIVE_RESTORE_OK'".into(),
                ],
                working_dir: "/".into(),
                envs: vec![],
                labels: HashMap::new(),
                annotations,
                log_path: String::new(),
                linux: None,
            }),
            sandbox_config: None,
        })
        .await
        .unwrap()
        .into_inner()
        .container_id;

    rt1.start_container(StartContainerRequest {
        container_id: ctr_id.clone(),
    })
    .await
    .unwrap();

    // Wait for PID + resolved ephemeral host port + live TCP response.
    let mut pid_before: i32 = 0;
    let mut host_port: u16 = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let resp = rt1
            .container_status(ContainerStatusRequest {
                container_id: ctr_id.clone(),
                verbose: true,
            })
            .await
            .unwrap()
            .into_inner();
        let st = resp.status.as_ref().unwrap();
        if st.state == ContainerState::ContainerRunning as i32 {
            if let Some(mjson) = resp.info.get("metricsJson")
                && let Ok(m) = serde_json::from_str::<serde_json::Value>(mjson)
            {
                pid_before = m["pid"].as_i64().unwrap_or(0) as i32;
            }
            if let Some(raw_ports) = st.annotations.get("coral.ports")
                && let Some(first) = raw_ports.split(',').next()
                && let Ok(pm) = coral_net::PortMapping::parse(first)
            {
                host_port = pm.host_port;
            }
            if pid_before > 0
                && host_port > 0
                && read_tcp_line(host_port).await.as_deref() == Some("LIVE_RESTORE_OK")
            {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
    assert!(pid_before > 0, "container should have a live PID before daemon restart");
    assert!(host_port > 0, "ephemeral host port should be resolved");
    assert_eq!(
        read_tcp_line(host_port).await.as_deref(),
        Some("LIVE_RESTORE_OK"),
        "TCP port should answer before daemon restart"
    );

    // --- Kill Daemon #1 completely (simulating daemon upgrade / restart) ---
    handle1.abort();
    let _ = handle1.await;
    drop(rt1);
    tokio::time::sleep(Duration::from_millis(250)).await;

    // WHILE DAEMON IS DOWN: container PID and published TCP port MUST stay alive (0 ms downtime)!
    assert!(
        coral_runtime::store::is_process_alive(pid_before),
        "container PID {pid_before} must remain alive while coral-daemon is stopped"
    );
    assert_eq!(
        read_tcp_line(host_port).await.as_deref(),
        Some("LIVE_RESTORE_OK"),
        "published TCP port {host_port} must keep serving traffic while coral-daemon is down"
    );

    // --- Boot Daemon #2 on the exact same state_dir (simulating upgraded daemon) ---
    let svc2 = CoralDaemonService::new(CoralDaemonConfig {
        state_dir: daemon_dir.path().to_path_buf(),
        images_dir: None,
        coral_bin: coral_bin.clone(),
        default_rootfs: Some(rootfs),
    });
    svc2.start_boot_auto_resume();
    let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr2 = listener2.local_addr().unwrap();
    let handle2 = tokio::spawn(async move {
        Server::builder()
            .add_service(RuntimeServiceServer::new(svc2.clone()))
            .add_service(ImageServiceServer::new(svc2))
            .serve_with_incoming(TcpListenerStream::new(listener2))
            .await
            .unwrap();
    });

    let mut rt2 = RuntimeServiceClient::connect(format!("http://{addr2}"))
        .await
        .unwrap();

    // Verify Daemon #2 sees the exact same RUNNING container with identical PID & zero restarts.
    let status2 = rt2
        .container_status(ContainerStatusRequest {
            container_id: ctr_id.clone(),
            verbose: true,
        })
        .await
        .unwrap()
        .into_inner();
    let st2 = status2.status.as_ref().unwrap();
    assert_eq!(
        st2.state,
        ContainerState::ContainerRunning as i32,
        "live-restored container must remain RUNNING after daemon #2 boots"
    );
    let m2: serde_json::Value =
        serde_json::from_str(status2.info.get("metricsJson").unwrap()).unwrap();
    let pid_after = m2["pid"].as_i64().unwrap_or(0) as i32;
    assert_eq!(
        pid_after, pid_before,
        "live-restored container PID must be identical (never restarted)"
    );

    // Verify ExecSync + TCP port still work through Daemon #2.
    let exec_out = rt2
        .exec_sync(ExecSyncRequest {
            container_id: ctr_id.clone(),
            cmd: vec!["/bin/cat".into(), "/tmp/token".into()],
            timeout: 5,
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(exec_out.exit_code, 0);
    assert_eq!(
        String::from_utf8_lossy(&exec_out.stdout).trim(),
        "SESSION_ALIVE_42"
    );
    assert_eq!(
        read_tcp_line(host_port).await.as_deref(),
        Some("LIVE_RESTORE_OK"),
        "TCP port must keep serving after Daemon #2 re-attaches"
    );

    // Cleanly stop & remove the live-restored container via Daemon #2.
    rt2.stop_container(StopContainerRequest {
        container_id: ctr_id.clone(),
        timeout: 5,
    })
    .await
    .unwrap();
    rt2.remove_container(RemoveContainerRequest {
        container_id: ctr_id,
    })
    .await
    .unwrap();
    rt2.stop_pod_sandbox(StopPodSandboxRequest {
        pod_sandbox_id: pod_id.clone(),
    })
    .await
    .unwrap();
    rt2.remove_pod_sandbox(RemovePodSandboxRequest {
        pod_sandbox_id: pod_id,
    })
    .await
    .unwrap();

    assert!(
        !coral_runtime::store::is_process_alive(pid_before),
        "stopping live-restored container via Daemon #2 must terminate original PID"
    );

    handle2.abort();
    let _ = handle2.await;
}
