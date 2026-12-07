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
fn rollout_discovery_keeps_the_most_recently_modified_files_when_capped() -> Result<()> {
    let root = std::env::temp_dir().join(format!("vibeface-rollouts-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root)?;
    let epoch = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    for index in 0..260u64 {
        let path = root.join(format!("rollout-{index}.jsonl"));
        let file = std::fs::File::create(&path)?;
        file.set_modified(epoch + std::time::Duration::from_secs(index))?;
    }
    assert!(super::rollouts(&root, 0).len() >= 260);
    let kept = super::newest_rollouts(&root, 0);
    assert_eq!(kept.len(), super::MAX_ROLLOUT_FILES);
    assert_eq!(kept[0], root.join("rollout-259.jsonl"));
    assert!(kept.contains(&root.join("rollout-4.jsonl")));
    assert!(
        !kept.contains(&root.join("rollout-3.jsonl")),
        "the oldest files are the ones left out"
    );
    std::fs::remove_dir_all(root)?;
    Ok(())
}
