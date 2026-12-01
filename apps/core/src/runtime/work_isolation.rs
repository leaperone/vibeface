//! A work dispatched with `isolation: "worktree"` runs in a git worktree the Node makes for it,
//! on a branch of its own, so it shares no directory with another writer. The Node only makes
//! the worktree: merging the branch and removing the checkout stay with the dispatching bot.
use super::execution_directory::{worktree_source_file, worktrees_dir};
use super::*;
use crate::store::admission::AdmissionRejected;

/// A checkout of a large repository takes a while; past this the dispatch fails instead.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs `git -C dir args` and returns its standard output, or what git said went wrong.
async fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let mut command = tokio::process::Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(GIT_TIMEOUT, command.output())
        .await
        .with_context(|| format!("git {} timed out", args[0]))?
        .context("git could not be run on this device")?;
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

impl Runtime {
    /// The worktree of `work_id` and the directory in it that mirrors `source`, an allowed
    /// directory inside a git repository. Its path and branch come from the work ID, so a
    /// retried dispatch finds the worktree its first call made instead of making another.
    pub(super) async fn isolate_work(
        &self,
        work_id: &str,
        source: &Path,
    ) -> Result<(String, WorkIsolation)> {
        // A retry of the same dispatch waits for the first call's checkout instead of racing it.
        let _making = self
            .peer_delivery_locks
            .lock(&format!("worktree:{work_id}"))
            .await;
        let located = git(source, &["rev-parse", "--show-toplevel", "--show-prefix"])
            .await
            .map_err(|error| {
                AdmissionRejected::new(format!(
                    "isolation needs cwd inside a git repository: {error:#}"
                ))
            })?;
        let mut located = located.lines();
        let repository = PathBuf::from(located.next().context("git named no repository")?);
        let prefix = located.next().unwrap_or_default();
        // The worktree checks out the whole repository, so all of it must be allowed.
        self.allowed_path(
            repository
                .to_str()
                .context("the repository path is not UTF-8")?,
        )
        .map_err(|error| {
            AdmissionRejected::new(format!(
                "isolation needs the whole git repository inside an allowed directory: {error:#}"
            ))
        })?;
        let source = source.to_str().context("cwd is not UTF-8")?;
        config::private_dir(&worktrees_dir(&self.data_dir))?;
        // Written before the worktree, so the directory is under its source's grant from the
        // moment it exists.
        let source_file = worktree_source_file(&self.data_dir, work_id);
        match std::fs::read_to_string(&source_file) {
            Ok(made_from) => ensure!(
                made_from == source,
                "work ID reused with a different request; changed: cwd. Retry with the same values or use a new call_ref"
            ),
            Err(_) => config::private_write(&source_file, source.as_bytes())?,
        }
        let worktree = worktrees_dir(&self.data_dir).join(work_id);
        let branch = format!("vibeface/{work_id}");
        if !worktree.join(".git").exists() {
            let path = worktree
                .to_str()
                .context("the data directory is not UTF-8")?;
            // An earlier call may have made the branch and stopped before the checkout.
            let made = git(
                &repository,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .await
            .is_ok();
            let added = if made {
                git(&repository, &["worktree", "add", path, &branch]).await
            } else {
                git(
                    &repository,
                    &["worktree", "add", "-b", &branch, path, "HEAD"],
                )
                .await
            };
            added.map_err(|error| {
                AdmissionRejected::new(format!("the worktree could not be created: {error:#}"))
            })?;
            tracing::info!(
                event = "work.worktree_created",
                work_id,
                branch,
                "made a worktree for the work"
            );
        }
        let cwd = worktree.join(prefix);
        // A directory with nothing committed in it is not in the new checkout.
        std::fs::create_dir_all(&cwd)?;
        let text = |path: PathBuf| -> Result<String> {
            Ok(path
                .canonicalize()?
                .to_str()
                .context("the worktree path is not UTF-8")?
                .to_owned())
        };
        Ok((
            text(cwd)?,
            WorkIsolation::Worktree {
                source: source.to_owned(),
                worktree: text(worktree)?,
                branch,
            },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::test_support::{bot, manager_settings, node, start_reply};

    fn fixture_git(dir: &Path, args: &[&str]) -> Result<String> {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    /// A repository with one commit and one uncommitted file, both in `sub`.
    fn repository(projects: &Path) -> Result<PathBuf> {
        let repository = projects.join("repo");
        std::fs::create_dir_all(repository.join("sub"))?;
        std::fs::write(repository.join("sub/kept.txt"), "committed")?;
        fixture_git(&repository, &["init", "-q"])?;
        fixture_git(&repository, &["add", "."])?;
        fixture_git(&repository, &["commit", "-q", "-m", "fixture"])?;
        std::fs::write(repository.join("sub/dirty.txt"), "uncommitted")?;
        Ok(repository.canonicalize()?)
    }

    fn worktrees(repository: &Path) -> Result<usize> {
        Ok(
            fixture_git(repository, &["worktree", "list", "--porcelain"])?
                .lines()
                .filter(|line| line.starts_with("worktree "))
                .count(),
        )
    }

    /// A Node with a Codex bot in a running turn, whose only allowed root holds a repository.
    async fn dispatching() -> Result<(Arc<Runtime>, PathBuf, PathBuf, AgentAccess, String)> {
        let (node, admin, dir) = node().await?;
        let projects = dir.join("projects");
        std::fs::create_dir(&projects)?;
        let projects = projects.canonicalize()?;
        let repository = repository(&projects)?;
        {
            let mut settings = node.settings.lock().unwrap();
            settings.manager = Some(manager_settings(
                Provider::Codex,
                std::env::temp_dir(),
                "fixture".into(),
            ));
            settings.roots = vec![projects];
        }
        bot(&node, &admin, "c", "前端", &[]).await?;
        let network = node.network_id().await?;
        let (trigger, attempt) = start_reply(&node, &admin, "m1").await?;
        let access = AgentAccess::ReadOnly {
            network_id: network,
            conversation_id: "c".into(),
        };
        let access = node
            .manager_access_fixture("token", access, &attempt, &trigger, Provider::Codex)
            .await?;
        Ok((node, dir, repository, access, trigger))
    }

    async fn close(node: Arc<Runtime>, dir: PathBuf) -> Result<()> {
        node.shutdown().await;
        drop(node);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn an_isolated_work_runs_in_a_worktree_made_once_and_reports_where() -> Result<()> {
        let (node, dir, repository, access, trigger) = dispatching().await?;
        let source = repository.join("sub");
        let asked =
            json!({"cwd":source,"isolation":"worktree","call_ref":"i1","title":"t","prompt":"p"});
        let first = node
            .tool(access.clone(), "track_work", asked.clone())
            .await?;
        let work_id = first["work_id"].as_str().context("work")?.to_owned();
        assert_eq!(work_id, crate::work::WorkSpec::id("c", &trigger, "i1"));
        let worktree = dir.join("works").join(&work_id).canonicalize()?;
        assert_eq!(
            first["isolation"],
            json!({"kind":"worktree","source":source,"worktree":worktree,
                "branch":format!("vibeface/{work_id}")})
        );
        assert_eq!(first["cwd"], json!(worktree.join("sub")));
        assert_eq!(
            first["may_send"], true,
            "the worktree stands under its source's root grant"
        );
        assert!(worktree.join("sub/kept.txt").is_file());
        assert!(
            !worktree.join("sub/dirty.txt").exists(),
            "the worktree starts from HEAD"
        );
        assert!(
            !fixture_git(&repository, &["status", "--porcelain"])?.contains("works"),
            "nothing of the worktree shows in the repository"
        );
        assert_eq!(worktrees(&repository)?, 2);
        assert_eq!(
            fixture_git(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim(),
            format!("vibeface/{work_id}")
        );

        let retried = node
            .tool(access.clone(), "track_work", asked.clone())
            .await?;
        assert_eq!(retried["work_id"], first["work_id"]);
        assert_eq!(retried["may_send"], false, "a retry only reads back");
        assert_eq!(retried["isolation"], first["isolation"]);
        assert_eq!(
            worktrees(&repository)?,
            2,
            "a retry makes no second worktree"
        );

        let mut moved = asked.clone();
        moved["cwd"] = json!(repository);
        let moved = node.tool(access.clone(), "track_work", moved).await;
        assert!(format!("{:#}", moved.expect_err("another directory")).contains("changed"));

        let beside = node
            .tool(
                access.clone(),
                "track_work",
                json!({"cwd":source,"call_ref":"p1","title":"t","prompt":"p"}),
            )
            .await?;
        assert_eq!(
            beside["may_send"], true,
            "the isolated work leaves the repository to another writer"
        );

        let status = node
            .tool(access.clone(), "work_status", json!({"work_id":work_id}))
            .await?;
        assert_eq!(status["isolation"], first["isolation"]);
        assert_eq!(status["cwd"], first["cwd"]);
        let listed = node.tool(access, "work_status", json!({})).await?;
        assert!(
            listed["works"]
                .as_array()
                .context("works")?
                .iter()
                .any(|row| row["work_id"] == first["work_id"]
                    && row["isolation"] == first["isolation"]),
            "{listed}"
        );

        node.settings.lock().unwrap().roots.clear();
        assert!(
            node.allowed_path(first["cwd"].as_str().context("cwd")?)
                .is_err(),
            "removing the source's root revokes the worktree"
        );
        close(node, dir).await
    }

    #[tokio::test]
    async fn isolation_is_refused_before_anything_is_made() -> Result<()> {
        let (node, dir, repository, access, trigger) = dispatching().await?;
        let plain = repository.parent().context("projects")?.join("plain");
        std::fs::create_dir(&plain)?;
        // The fixture lies inside this checkout; a broken link keeps git from finding it.
        std::fs::write(plain.join(".git"), "")?;
        let asks = |call_ref: &str, extra: Value| {
            let mut args = json!({"cwd":repository,"isolation":"worktree","call_ref":call_ref,
                "title":"t","prompt":"p"});
            args.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            node.tool(access.clone(), "track_work", args)
        };
        for (call_ref, extra, why) in [
            ("r1", json!({"cwd":plain}), "git repository"),
            ("r2", json!({"thread":"t-1"}), "follow-up"),
            // An unknown earlier work is refused by the scope check, still before anything.
            ("r3", json!({"continues":"w-0"}), "task scope"),
            ("r4", json!({"target_node":"another-device"}), "this device"),
            ("r5", json!({"agent":"claude"}), "claude"),
            ("r6", json!({"isolation":"copy"}), "worktree"),
        ] {
            let refused = format!("{:#}", asks(call_ref, extra).await.expect_err(why));
            assert!(
                refused.to_lowercase().contains(why),
                "{call_ref}: {refused}"
            );
            let work_id = crate::work::WorkSpec::id("c", &trigger, call_ref);
            assert!(
                !dir.join("works").join(&work_id).exists(),
                "{call_ref} left no worktree"
            );
            let registered = node
                .store
                .call("isolation.test.record", move |store| {
                    store.work_record(&work_id)
                })
                .await?;
            assert!(registered.is_none(), "{call_ref} left no work");
        }
        assert_eq!(worktrees(&repository)?, 1);
        assert!(fixture_git(&repository, &["branch", "--list", "vibeface/*"])?.is_empty());
        close(node, dir).await
    }

    #[tokio::test]
    async fn a_worktree_made_before_its_work_was_registered_is_found_again() -> Result<()> {
        let (node, dir, repository, _, _) = dispatching().await?;
        let made = node.isolate_work("work-crashed", &repository).await?;
        assert_eq!(node.isolate_work("work-crashed", &repository).await?, made);
        assert_eq!(worktrees(&repository)?, 2);
        let other = node
            .isolate_work("work-crashed", &repository.join("sub"))
            .await
            .expect_err("the work ID names another directory");
        assert!(format!("{other:#}").contains("changed: cwd"));
        close(node, dir).await
    }
}
