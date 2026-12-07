use anyhow::Result;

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
