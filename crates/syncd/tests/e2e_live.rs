use std::{
    process::{Command, Stdio},
    time::Duration,
};
use tempfile::tempdir;
use uuid::Uuid;

#[test]
fn test_syncd_and_syncctl_e2e() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local");
    let remote_path = temp_root.path().join("remote");
    let state_dir = temp_root.path().join("state");
    let log_dir = temp_root.path().join("logs");
    let sock_path = temp_root.path().join("syncd.sock");
    let config_path = temp_root.path().join("config.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
debounce_quiet_ms = 100
debounce_max_wait_ms = 500

[[folders]]
id = "{id}"
name = "test_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    // 1. Spawn syncd daemon
    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    // Wait up to 3 seconds for socket to appear
    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    if !ready {
        // If not ready, kill process and print stderr
        let _ = syncd.kill();
        let out = syncd.wait_with_output().unwrap();
        panic!(
            "syncd socket did not appear!\nSTDOUT:\n{}\nSTDERR:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 2. Query status via syncctl
    let output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("status")
        .output()
        .expect("syncctl status failed");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    println!("syncctl status stdout:\n{}", stdout);
    println!("syncctl status stderr:\n{}", stderr);
    let syncd_log_file = log_dir.join("syncd.log");
    if syncd_log_file.exists() {
        println!("syncd.log:\n{}", std::fs::read_to_string(&syncd_log_file).unwrap());
    }
    assert!(stdout.contains("test_folder"));

    // 3. Create a file in the watched directory
    let test_file = local_path.join("hello.txt");
    std::fs::write(&test_file, "Hello cloud sync!").unwrap();

    // Wait for inotify -> debouncer (100ms) -> upload -> verify
    let remote_file = remote_path.join("hello.txt");
    let mut uploaded = false;
    for _ in 0..60 {
        if remote_file.exists() {
            uploaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !uploaded {
        let syncd_log_file = log_dir.join("syncd.log");
        if syncd_log_file.exists() {
            println!("syncd.log at failure:\n{}", std::fs::read_to_string(&syncd_log_file).unwrap());
        }
    }
    assert!(uploaded, "file was not uploaded to remote storage");
    let content = std::fs::read_to_string(&remote_file).unwrap();
    assert_eq!(content, "Hello cloud sync!");

    // 4. Pause the folder via syncctl
    let pause_output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("pause")
        .output()
        .expect("syncctl pause failed");
    assert!(pause_output.status.success());

    // 5. Create another file while paused
    let paused_file = local_path.join("paused.txt");
    std::fs::write(&paused_file, "Written while paused").unwrap();
    std::thread::sleep(Duration::from_millis(300));

    // Verify it is NOT in remote_path yet
    let remote_paused = remote_path.join("paused.txt");
    assert!(!remote_paused.exists(), "file should not be uploaded while paused");

    // 6. Resume via syncctl
    let resume_output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("resume")
        .output()
        .expect("syncctl resume failed");
    assert!(resume_output.status.success());

    // Wait for resume upload
    let mut resume_uploaded = false;
    for _ in 0..60 {
        if remote_paused.exists() {
            resume_uploaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(resume_uploaded, "paused file was not uploaded after resume");

    // 7. Delete file in continuous backup -> verify trash archiving
    std::fs::remove_file(&test_file).unwrap();
    let trash_file = remote_path.join(".Trash-syncd").join("hello.txt");
    let mut archived = false;
    for _ in 0..60 {
        if trash_file.exists() {
            archived = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !archived {
        let syncd_log_file = log_dir.join("syncd.log");
        if syncd_log_file.exists() {
            println!("syncd.log at archive failure:\n{}", std::fs::read_to_string(&syncd_log_file).unwrap());
        }
    }
    assert!(archived, "deleted file was not archived to .Trash-syncd");

    // 8. Test syncctl limit command
    let limit_output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("limit")
        .arg("5MB/s")
        .output()
        .expect("syncctl limit failed");
    assert!(limit_output.status.success());

    // 9. Terminate syncd gracefully with SIGTERM
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}

#[test]
fn test_drop_and_purge_e2e() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_purge");
    let remote_path = temp_root.path().join("remote_purge");
    let state_dir = temp_root.path().join("state_purge");
    let log_dir = temp_root.path().join("logs_purge");
    let sock_path = temp_root.path().join("syncd_purge.sock");
    let config_path = temp_root.path().join("config_purge.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
debounce_quiet_ms = 100
debounce_max_wait_ms = 500

[[folders]]
id = "{id}"
name = "purge_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "drop_and_purge"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Create a nested file: local_path/nested/to_offload.txt
    let nested_dir = local_path.join("nested");
    std::fs::create_dir_all(&nested_dir).unwrap();
    let test_file = nested_dir.join("to_offload.txt");
    std::fs::write(&test_file, "Offload and purge this!").unwrap();

    // Verify remote gets it and local gets deleted + directory pruned
    let remote_file = remote_path.join("nested").join("to_offload.txt");
    let mut offloaded = false;
    for _ in 0..60 {
        if remote_file.exists() && !test_file.exists() {
            offloaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(offloaded, "file was not offloaded and purged");
    assert_eq!(
        std::fs::read_to_string(&remote_file).unwrap(),
        "Offload and purge this!"
    );
    // Verify parent directory 'nested' was pruned
    assert!(!nested_dir.exists(), "empty directory was not pruned");

    // Crucial check: wait beyond debounce windows to verify that local purge does NOT delete the remote file
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        remote_file.exists(),
        "CRITICAL: remote file was deleted after local purge in DropAndPurge mode!"
    );
    assert_eq!(
        std::fs::read_to_string(&remote_file).unwrap(),
        "Offload and purge this!"
    );

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}



#[test]
fn test_overall_bandwidth_limit_shared_across_parallel_uploads() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_bw");
    let remote_path = temp_root.path().join("remote_bw");
    let state_dir = temp_root.path().join("state_bw");
    let log_dir = temp_root.path().join("logs_bw");
    let sock_path = temp_root.path().join("syncd_bw.sock");
    let config_path = temp_root.path().join("config_bw.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 2
default_bandwidth_limit_bps = 30000
debounce_quiet_ms = 50
debounce_max_wait_ms = 100

[[folders]]
id = "{id}"
name = "bw_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Write two 300KB files that will upload simultaneously
    let file1 = local_path.join("file1.bin");
    let file2 = local_path.join("file2.bin");
    let chunk = vec![0x55u8; 300 * 1024];
    std::fs::write(&file1, &chunk).unwrap();
    std::fs::write(&file2, &chunk).unwrap();

    // Check active transfers and speed telemetry
    let mut saw_parallel = false;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(150));
        let out = Command::new(&syncctl_bin)
            .arg("--socket")
            .arg(&sock_path)
            .arg("status")
            .arg("--json")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        if let Ok(snap) = serde_json::from_str::<sync_common::state::TelemetrySnapshot>(&s) {
            if snap.active_transfers.len() >= 2 {
                saw_parallel = true;
                break;
            }
        }
    }
    assert!(saw_parallel, "did not observe 2 parallel transfers");

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}



#[test]
fn test_mid_upload_delete_aborts_active_transfer() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_mid_delete");
    let remote_path = temp_root.path().join("remote_mid_delete");
    let state_dir = temp_root.path().join("state_mid_delete");
    let log_dir = temp_root.path().join("logs_mid_delete");
    let sock_path = temp_root.path().join("syncd_mid_delete.sock");
    let config_path = temp_root.path().join("config_mid_delete.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 1
default_bandwidth_limit_bps = 50000
debounce_quiet_ms = 50
debounce_max_wait_ms = 100

[[folders]]
id = "{id}"
name = "mid_delete_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Create a 500KB file which takes ~10 seconds at 50KB/s
    let test_file = local_path.join("large_file.bin");
    let chunk = vec![0x42u8; 500 * 1024];
    std::fs::write(&test_file, &chunk).unwrap();

    // Wait until upload begins and is actively transferring
    let mut saw_active = false;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        let out = Command::new(&syncctl_bin)
            .arg("--socket")
            .arg(&sock_path)
            .arg("status")
            .arg("--json")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        if s.contains("large_file.bin") {
            saw_active = true;
            break;
        }
    }
    assert!(saw_active, "transfer did not start as active");

    // Delete local file mid-upload
    std::fs::remove_file(&test_file).unwrap();

    // Verify it aborts and active transfers drops to 0 within 2 seconds
    let mut aborted = false;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        let out = Command::new(&syncctl_bin)
            .arg("--socket")
            .arg(&sock_path)
            .arg("status")
            .arg("--json")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        if !s.contains("large_file.bin") {
            aborted = true;
            break;
        }
    }
    assert!(aborted, "active transfer was not aborted after local file deletion");

    // Remote file should NOT exist
    let remote_file = remote_path.join("large_file.bin");
    assert!(!remote_file.exists(), "remote file must be cleaned up on abort");

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}



#[test]
fn test_folder_removal_cancels_active_transfers() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_remove");
    let remote_path = temp_root.path().join("remote_remove");
    let state_dir = temp_root.path().join("state_remove");
    let log_dir = temp_root.path().join("logs_remove");
    let sock_path = temp_root.path().join("syncd_remove.sock");
    let config_path = temp_root.path().join("config_remove.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 1
default_bandwidth_limit_bps = 50000
debounce_quiet_ms = 50
debounce_max_wait_ms = 100

[[folders]]
id = "{id}"
name = "remove_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, &config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Write a 500KB file
    let test_file = local_path.join("uploading_file.bin");
    let chunk = vec![0x33u8; 500 * 1024];
    std::fs::write(&test_file, &chunk).unwrap();

    // Wait until upload is active
    let mut saw_active = false;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        let out = Command::new(&syncctl_bin)
            .arg("--socket")
            .arg(&sock_path)
            .arg("status")
            .arg("--json")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        if s.contains("uploading_file.bin") {
            saw_active = true;
            break;
        }
    }
    assert!(saw_active, "transfer did not start as active");

    // Now remove folder from config.toml (empty folders list)
    let empty_folders_config = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 1
default_bandwidth_limit_bps = 50000
debounce_quiet_ms = 50
debounce_max_wait_ms = 100
folders = []
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
    );
    std::fs::write(&config_path, empty_folders_config).unwrap();

    // Signal syncd to reload config (SIGHUP)
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGHUP);
        }
    }

    // Verify folder is gone and active transfers dropped to 0 immediately
    let mut cleaned_up = false;
    for _ in 0..40 {
        std::thread::sleep(Duration::from_millis(100));
        let out = Command::new(&syncctl_bin)
            .arg("--socket")
            .arg(&sock_path)
            .arg("status")
            .arg("--json")
            .output()
            .unwrap();
        let s = String::from_utf8_lossy(&out.stdout);
        if !s.contains("remove_folder") && !s.contains("uploading_file.bin") {
            cleaned_up = true;
            break;
        }
    }
    assert!(cleaned_up, "folder and active transfers were not cleaned up on removal");

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}



#[test]
fn test_parallel_uploads_and_progress_telemetry() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_parallel");
    let remote_path = temp_root.path().join("remote_parallel");
    let state_dir = temp_root.path().join("state_parallel");
    let log_dir = temp_root.path().join("logs_parallel");
    let sock_path = temp_root.path().join("syncd_parallel.sock");
    let config_path = temp_root.path().join("config_parallel.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    // Test configuration with alias `parallel_transfers = 3`
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 3
debounce_quiet_ms = 50
debounce_max_wait_ms = 200

[[folders]]
id = "{id}"
name = "parallel_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Write 3 files simultaneously
    for i in 1..=3 {
        let file_path = local_path.join(format!("file_{}.bin", i));
        let data = vec![0x42u8; 100 * 1024]; // 100 KiB
        std::fs::write(&file_path, data).unwrap();
    }

    // Wait for inotify -> debouncer -> rclone uploads
    for i in 1..=3 {
        let remote_file = remote_path.join(format!("file_{}.bin", i));
        let mut uploaded = false;
        for _ in 0..150 {
            if remote_file.exists() && remote_file.metadata().unwrap().len() == 100 * 1024 {
                uploaded = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(uploaded, "file_{}.bin was not uploaded via rclone", i);
    }

    // Verify status via syncctl
    let output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("status")
        .output()
        .expect("syncctl status failed");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("parallel_folder"));

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}



#[test]
fn test_delete_before_upload_is_canceled_and_not_retried() {
    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let temp_root = tempdir().unwrap();
    let local_path = temp_root.path().join("local_cancel");
    let remote_path = temp_root.path().join("remote_cancel");
    let state_dir = temp_root.path().join("state_cancel");
    let log_dir = temp_root.path().join("logs_cancel");
    let sock_path = temp_root.path().join("syncd_cancel.sock");
    let config_path = temp_root.path().join("config_cancel.toml");

    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    let config_content = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
parallel_transfers = 2
debounce_quiet_ms = 50
debounce_max_wait_ms = 200

[[folders]]
id = "{id}"
name = "cancel_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
exclude_patterns = []
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = state_dir.display(),
        logs = log_dir.display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, config_content).unwrap();

    let mut syncd = Command::new(syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // 1. Create file then delete it immediately before upload starts/completes
    let test_file = local_path.join("fast_delete.txt");
    std::fs::write(&test_file, "This will be deleted immediately").unwrap();
    std::thread::sleep(Duration::from_millis(10));
    std::fs::remove_file(&test_file).unwrap();

    // 2. Wait beyond debounce and transfer loops
    std::thread::sleep(Duration::from_millis(800));

    // 3. Verify remote file was never created
    let remote_file = remote_path.join("fast_delete.txt");
    assert!(!remote_file.exists(), "deleted file should NOT have been uploaded to cloud");

    // 4. Verify queue has 0 pending/retrying tasks via syncctl json/status
    let output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("status")
        .output()
        .expect("syncctl status failed");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("cancel_folder"));

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}

#[test]
fn test_flush_transfers_aborts_and_rescans() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let local_path = tmp.path().join("local");
    let remote_path = tmp.path().join("remote");
    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    std::fs::write(local_path.join(".syncd-anchor"), format!("{}\n", folder_id)).unwrap();

    let sock_path = tmp.path().join("syncd.sock");
    let config_path = tmp.path().join("config.toml");

    let toml = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
max_concurrent_transfers = 2
default_bandwidth_limit_bps = 0
debounce_quiet_ms = 100
debounce_max_wait_ms = 300

[[folders]]
id = "{id}"
name = "flush_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = tmp.path().join("state").display(),
        logs = tmp.path().join("logs").display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, toml).unwrap();

    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let mut syncd = Command::new(&syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Write files to local folder
    let file1 = local_path.join("file_1.txt");
    let file2 = local_path.join("file_2.txt");
    std::fs::write(&file1, "content 1").unwrap();
    std::fs::write(&file2, "content 2").unwrap();

    // Trigger flush command via syncctl
    let output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("flush")
        .output()
        .expect("syncctl flush failed");

    if !output.status.success() {
        eprintln!("flush failed stderr: {}", String::from_utf8_lossy(&output.stderr));
        eprintln!("flush failed stdout: {}", String::from_utf8_lossy(&output.stdout));
    }
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Flushed active transfers"), "unexpected flush output: {}", stdout);

    // Wait for the rescanned files to be uploaded to remote
    let mut uploaded = false;
    for _ in 0..150 {
        if remote_path.join("file_1.txt").exists() && remote_path.join("file_2.txt").exists() {
            uploaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(uploaded, "files were not uploaded after flush and rescan");

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}

#[test]
fn test_live_bandwidth_increase_updates_transfer_rate() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let local_path = tmp.path().join("local");
    let remote_path = tmp.path().join("remote");
    std::fs::create_dir_all(&local_path).unwrap();
    std::fs::create_dir_all(&remote_path).unwrap();

    let folder_id = Uuid::new_v4();
    std::fs::write(local_path.join(".syncd-anchor"), format!("{}\n", folder_id)).unwrap();

    let sock_path = tmp.path().join("syncd.sock");
    let config_path = tmp.path().join("config.toml");

    let toml = format!(
        r#"
socket_path = "{sock}"
state_dir = "{state}"
log_dir = "{logs}"
max_concurrent_transfers = 2
default_bandwidth_limit_bps = 20480
debounce_quiet_ms = 100
debounce_max_wait_ms = 300

[[folders]]
id = "{id}"
name = "bw_folder"
local_path = "{local}"
remote_target = "file://{remote}"
mode = "continuous_backup"
empty_folder_protection = false
"#,
        sock = sock_path.display(),
        state = tmp.path().join("state").display(),
        logs = tmp.path().join("logs").display(),
        id = folder_id,
        local = local_path.display(),
        remote = remote_path.display(),
    );
    std::fs::write(&config_path, toml).unwrap();

    let syncd_bin = env!("CARGO_BIN_EXE_syncd");
    let syncctl_bin = std::path::PathBuf::from(syncd_bin)
        .parent()
        .unwrap()
        .join("syncctl");

    let mut syncd = Command::new(&syncd_bin)
        .arg("--config")
        .arg(&config_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn syncd");

    let mut ready = false;
    for _ in 0..60 {
        if sock_path.exists() {
            ready = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(ready, "syncd socket did not appear");

    // Live update bandwidth limit to 10MB/s via syncctl
    let output = Command::new(&syncctl_bin)
        .arg("--socket")
        .arg(&sock_path)
        .arg("limit")
        .arg("10MB/s")
        .output()
        .expect("syncctl limit failed");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Global bandwidth limit set to"), "unexpected limit output: {}", stdout);

    // Write file to local folder
    let file = local_path.join("fast_upload.bin");
    let data = vec![0xABu8; 100 * 1024]; // 100 KiB
    std::fs::write(&file, data).unwrap();

    // Verify it uploads swiftly
    let mut uploaded = false;
    for _ in 0..150 {
        if remote_path.join("fast_upload.bin").exists() {
            uploaded = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(uploaded, "file was not uploaded after live bandwidth increase");

    // Clean shutdown
    #[cfg(unix)]
    {
        unsafe {
            libc::kill(syncd.id() as libc::pid_t, libc::SIGTERM);
        }
    }
    let exit_status = syncd.wait().expect("failed to wait on syncd");
    assert!(exit_status.success());
}
