use anyhow::{Context as _, Result};

mod attachments;
mod coordination;
mod held_answers;
mod provider_settings;
mod sessions;
mod task_execution;
mod webhooks;
mod work_access;
mod work_dispatch;
mod work_lifecycle;

#[test]
fn rollout_discovery_is_capped_before_scan_dispatch() -> Result<()> {
    let root = std::env::temp_dir().join(format!("vibeface-rollouts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    for index in 0..260 {
        std::fs::write(root.join(format!("rollout-{index}.jsonl")), "{}\n")?;
    }
    let discovered = super::rollouts(&root, 0);
    assert!(discovered.len() >= 260);
    assert_eq!(
        discovered
            .into_iter()
            .take(super::MAX_ROLLOUT_FILES)
            .count(),
        256
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn rollout_window_limits_incremental_reads_and_skips_old_files() -> Result<()> {
    let path =
        std::env::temp_dir().join(format!("vibeface-rollout-window-{}", uuid::Uuid::new_v4()));
    std::fs::write(
        &path,
        "x".repeat((super::MAX_ROLLOUT_READ_BYTES + 1) as usize),
    )?;
    let limited = super::rollout_window(&path, Some(0), i64::MIN)?.context("window")?;
    assert!(limited.0.is_empty());
    std::fs::write(&path, "0123456789")?;
    let incremental = super::rollout_window(&path, Some(4), i64::MIN)?.context("incremental")?;
    assert_eq!(incremental.0, "456789");
    let old = super::rollout_window(&path, None, i64::MAX)?;
    assert!(old.is_none());
    std::fs::remove_file(path)?;
    Ok(())
}
