use esurfing_uplink_core::singleinstance::Lock;
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn redundant_supervisor_exits_without_retrying_or_taking_over() {
    let dir = std::env::temp_dir().join(format!("esurfing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let config = dir.join("config.json");
    std::fs::write(&config, r#"{"ui_addr":"127.0.0.1:0","instances":[]}"#).unwrap();
    let owner = Lock::try_acquire(&Lock::name_for_state(&config))
        .unwrap()
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_esurfing-uplink"))
        .arg("-config")
        .arg(&config)
        .arg("supervise")
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("duplicate supervisor did not stand down");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let log = std::fs::read_to_string(dir.join("esurfing-uplink.log")).unwrap();
    assert!(log.contains("another daemon is already running"));
    assert!(!log.contains("restarting in"));
    assert!(!log.contains("daemon starting"));
    drop(owner);
    std::fs::remove_dir_all(dir).unwrap();
}
