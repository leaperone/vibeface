//! A work dispatched with `isolation: "worktree"` runs in a git worktree the Node makes for it,
//! on a branch of its own, so it shares no directory with another writer. The Node only makes
//! the worktree: merging the branch and removing the checkout stay with the dispatching bot.

#![allow(clippy::disallowed_methods)] // TODO: migrate remaining Mutex::lock call sites to vibeface_protocol::lock

use super::execution_directory::{worktree_source_file, worktrees_dir};
use super::*;
use crate::store::admission::AdmissionRejected;

/// A checkout of a large repository takes a while; past this the dispatch fails instead.
const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const WORKTREE_INCLUDE_FILE: &str = ".worktreeinclude";
const MAX_WORKTREE_INCLUDE_BYTES: u64 = 256 * 1024;
const MAX_WORKTREE_INCLUDE_ENTRIES: usize = 1_000;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct WorktreeRemovalPreflight {
    pub work_id: String,
    pub worktree: PathBuf,
    pub liveness: ProcessLiveness,
    pub dirty_entries: Vec<String>,
    pub managed_links: Vec<String>,
    pub safe_to_remove: bool,
    pub blockers: Vec<String>,
}

fn worktree_links_file(data_dir: &Path, work_id: &str) -> PathBuf {
    worktrees_dir(data_dir).join(format!("{work_id}.links"))
}

fn read_worktree_include(repository: &Path) -> Vec<String> {
    let path = repository.join(WORKTREE_INCLUDE_FILE);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() || meta.len() > MAX_WORKTREE_INCLUDE_BYTES {
        tracing::warn!(
            event = "work.worktreeinclude_skipped",
            len = meta.len(),
            is_file = meta.file_type().is_file(),
            "skipping .worktreeinclude because it is not a regular file within 256 KiB"
        );
        return Vec::new();
    }
    let Ok(content) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let mut entries = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if entries.len() >= MAX_WORKTREE_INCLUDE_ENTRIES {
            tracing::warn!(
                event = "work.worktreeinclude_truncated",
                limit = MAX_WORKTREE_INCLUDE_ENTRIES,
                ".worktreeinclude exceeded maximum entry limit"
            );
            break;
        }
        match config::validate_relative_worktree_path(trimmed) {
            Ok(valid) => entries.push(valid),
            Err(error) => tracing::warn!(
                event = "work.worktreeinclude_invalid_entry",
                entry = trimmed,
                %error,
                "skipping invalid .worktreeinclude entry"
            ),
        }
    }
    entries
}

async fn is_git_ignored(repository: &Path, relative_path: &str) -> bool {
    let mut command = tokio::process::Command::new("git");
    command
        .arg("-C")
        .arg(repository)
        .args(["check-ignore", "--quiet", "--", relative_path])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    matches!(
        tokio::time::timeout(Duration::from_secs(10), command.status()).await,
        Ok(Ok(status)) if status.success()
    )
}

/// Validates that `rel` inside `repository` is not a symlink (nor traverses any symlink
/// ancestor), resolves strictly inside `repo_canonical` (not equal to repo root), and never
/// touches any `.git` segment after canonicalization.
fn safe_source_inside_repo(repository: &Path, repo_canonical: &Path, rel: &str) -> Option<PathBuf> {
    let mut current = repository.to_path_buf();
    for segment in rel.split('/') {
        current.push(segment);
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let resolved = current.canonicalize().ok()?;
    if !resolved.starts_with(repo_canonical) || resolved == repo_canonical {
        return None;
    }
    let rel_resolved = resolved.strip_prefix(repo_canonical).ok()?;
    for comp in rel_resolved.components() {
        if comp
            .as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(".git"))
        {
            return None;
        }
    }
    Some(resolved)
}

/// Ensures every parent directory between `worktree` and `rel` is a real directory (no symlink
/// traversal outside `worktree_canonical`), creating missing intermediate directories as needed.
fn ensure_safe_worktree_target_parent(
    worktree: &Path,
    worktree_canonical: &Path,
    rel: &str,
) -> Option<PathBuf> {
    let segments: Vec<&str> = rel.split('/').collect();
    let mut current = worktree.to_path_buf();
    for &segment in &segments[..segments.len().saturating_sub(1)] {
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
            }
            Err(_) => {
                std::fs::create_dir(&current).ok()?;
            }
        }
    }
    let parent_canonical = current.canonicalize().ok()?;
    if !parent_canonical.starts_with(worktree_canonical) {
        return None;
    }
    Some(worktree.join(rel))
}

fn create_dir_link(src: &Path, dst: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(src, dst)?;
        Ok(())
    }
}

fn remove_managed_symlink(link_path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        if std::fs::remove_dir(link_path).is_ok() {
            return Ok(());
        }
        std::fs::remove_file(link_path)?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::remove_file(link_path)?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
async fn same_apfs_volume(src: &Path, dst_parent: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let (Ok(src_meta), Ok(dst_meta)) = (std::fs::metadata(src), std::fs::metadata(dst_parent))
    else {
        return false;
    };
    if src_meta.dev() != dst_meta.dev() {
        return false;
    }
    static APFS_CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<u64, bool>>> =
        std::sync::OnceLock::new();
    let cache = APFS_CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let dev = src_meta.dev();
    if let Some(&cached) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&dev)
    {
        return cached;
    }
    let is_apfs = async {
        let df_out = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("/bin/df")
                .args(["-P"])
                .arg(src)
                .stdin(std::process::Stdio::null())
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !df_out.status.success() {
            return Some(false);
        }
        let stdout = String::from_utf8_lossy(&df_out.stdout);
        let device = stdout.lines().nth(1)?.split_whitespace().next()?;
        let info_out = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("/usr/sbin/diskutil")
                .args(["info", device])
                .stdin(std::process::Stdio::null())
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        if !info_out.status.success() {
            return Some(false);
        }
        let info = String::from_utf8_lossy(&info_out.stdout);
        Some(info.lines().any(|line| {
            let lower = line.to_ascii_lowercase();
            (lower.contains("type (bundle)") || lower.contains("file system personality"))
                && lower.contains("apfs")
        }))
    }
    .await
    .unwrap_or(false);
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(dev, is_apfs);
    is_apfs
}

#[cfg(target_os = "macos")]
async fn try_cow_clone(src: &Path, dst: &Path, is_dir: bool) -> bool {
    let Some(parent) = dst.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() || !same_apfs_volume(src, parent).await {
        return false;
    }
    if is_dir {
        if std::fs::create_dir(dst).is_err() {
            return false;
        }
        let mut src_dot = src.as_os_str().to_os_string();
        src_dot.push("/.");
        let ok = matches!(
            tokio::time::timeout(
                GIT_TIMEOUT,
                tokio::process::Command::new("/bin/cp")
                    .args(["-n", "-c", "-R"])
                    .arg(&src_dot)
                    .arg(dst)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .status(),
            )
            .await,
            Ok(Ok(status)) if status.success()
        );
        if !ok {
            let _ = std::fs::remove_dir(dst);
        }
        ok
    } else {
        let temp = parent.join(format!(".vibeface-clone-{}", uuid::Uuid::new_v4().simple()));
        let copied = matches!(
            tokio::time::timeout(
                Duration::from_secs(30),
                tokio::process::Command::new("/bin/cp")
                    .arg("-c")
                    .arg(src)
                    .arg(&temp)
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true)
                    .status(),
            )
            .await,
            Ok(Ok(status)) if status.success()
        );
        let linked = copied && std::fs::hard_link(&temp, dst).is_ok();
        let _ = std::fs::remove_file(&temp);
        linked
    }
}

#[cfg(target_os = "linux")]
async fn try_cow_clone(src: &Path, dst: &Path, _is_dir: bool) -> bool {
    let Some(parent) = dst.parent() else {
        return false;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return false;
    }
    matches!(
        tokio::time::timeout(
            GIT_TIMEOUT,
            tokio::process::Command::new("cp")
                .args(["--reflink=always", "-R", "--no-clobber"])
                .arg(src)
                .arg(dst)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await,
        Ok(Ok(status)) if status.success()
    )
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
async fn try_cow_clone(_src: &Path, _dst: &Path, _is_dir: bool) -> bool {
    false
}

struct CopyBudget {
    remaining_bytes: u64,
    remaining_entries: usize,
}

fn budgeted_copy_entry(src: &Path, dst: &Path, budget: &mut CopyBudget) -> Result<()> {
    ensure!(
        budget.remaining_entries > 0,
        "worktree materialization entry budget exceeded"
    );
    budget.remaining_entries -= 1;
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        let target = std::fs::read_link(src)?;
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, dst)?;
        #[cfg(windows)]
        {
            if src.is_dir() {
                std::os::windows::fs::symlink_dir(target, dst)?;
            } else {
                std::os::windows::fs::symlink_file(target, dst)?;
            }
        }
        return Ok(());
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            budgeted_copy_entry(&entry.path(), &dst.join(entry.file_name()), budget)?;
        }
        return Ok(());
    }
    let len = meta.len();
    ensure!(
        len <= budget.remaining_bytes,
        "worktree materialization byte budget exceeded"
    );
    budget.remaining_bytes -= len;
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}

/// Materializes configured shared gitignored directories (symlinks) and `.worktreeinclude` /
/// `copy_paths` (verified CoW clone or budgeted copy) into a newly created worktree.
async fn materialize_worktree_dependencies(
    repository: &Path,
    worktree: &Path,
    data_dir: &Path,
    work_id: &str,
    settings: &config::WorktreeConfig,
) {
    let (Ok(repo_canonical), Ok(worktree_canonical)) =
        (repository.canonicalize(), worktree.canonicalize())
    else {
        return;
    };
    let mut managed_links = BTreeSet::new();
    let mut materialized = BTreeSet::new();

    // Layer 1: shared_directories — symlink / junction only, strictly gitignored directories.
    for raw in &settings.shared_directories {
        let Ok(rel) = config::validate_relative_worktree_path(raw) else {
            continue;
        };
        if !materialized.insert(rel.clone()) {
            continue;
        }
        let Some(dst) = ensure_safe_worktree_target_parent(worktree, &worktree_canonical, &rel)
        else {
            continue;
        };
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        let Some(canonical_src) = safe_source_inside_repo(repository, &repo_canonical, &rel) else {
            continue;
        };
        if !canonical_src.is_dir() || !is_git_ignored(repository, &rel).await {
            continue;
        }
        match create_dir_link(&canonical_src, &dst) {
            Ok(()) => {
                managed_links.insert(rel);
            }
            Err(error) => tracing::warn!(
                event = "work.worktree_share_failed",
                work_id,
                path = rel,
                %error,
                "failed to link shared directory into worktree"
            ),
        }
    }

    if !managed_links.is_empty() {
        let links_vec: Vec<String> = managed_links.into_iter().collect();
        if let Ok(encoded) = serde_json::to_vec(&links_vec) {
            let _ = config::private_write(&worktree_links_file(data_dir, work_id), &encoded);
        }
    }

    // Layer 2: .worktreeinclude + config.worktree.copy_paths — verified CoW clone or budgeted copy.
    let mut copy_candidates = read_worktree_include(repository);
    for raw in &settings.copy_paths {
        if let Ok(rel) = config::validate_relative_worktree_path(raw) {
            copy_candidates.push(rel);
        }
    }
    let mut budget = CopyBudget {
        remaining_bytes: settings.copy_budget_bytes,
        remaining_entries: settings.copy_budget_entries,
    };
    for rel in copy_candidates {
        if !materialized.insert(rel.clone()) {
            continue;
        }
        let Some(dst) = ensure_safe_worktree_target_parent(worktree, &worktree_canonical, &rel)
        else {
            continue;
        };
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        let Some(canonical_src) = safe_source_inside_repo(repository, &repo_canonical, &rel) else {
            continue;
        };
        if !is_git_ignored(repository, &rel).await {
            tracing::debug!(
                event = "work.worktree_copy_not_ignored",
                work_id,
                path = rel,
                "skipping non-gitignored path during worktree materialization"
            );
            continue;
        }
        let is_dir = canonical_src.is_dir();
        if settings.cow_clone && try_cow_clone(&canonical_src, &dst, is_dir).await {
            continue;
        }
        if let Err(error) = budgeted_copy_entry(&canonical_src, &dst, &mut budget) {
            tracing::warn!(
                event = "work.worktree_copy_failed",
                work_id,
                path = rel,
                %error,
                "failed to copy path into worktree"
            );
        }
    }
}

fn load_managed_links(data_dir: &Path, work_id: &str) -> Vec<String> {
    let path = worktree_links_file(data_dir, work_id);
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
        .unwrap_or_default()
}

fn is_verified_managed_symlink(
    repo_canonical: &Path,
    worktree_canonical: &Path,
    worktree: &Path,
    rel: &str,
) -> Option<PathBuf> {
    let valid = config::validate_relative_worktree_path(rel).ok()?;
    let segments: Vec<&str> = valid.split('/').collect();
    let mut parent = worktree.to_path_buf();
    for &segment in &segments[..segments.len().saturating_sub(1)] {
        parent.push(segment);
        let meta = std::fs::symlink_metadata(&parent).ok()?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return None;
        }
    }
    if !parent.canonicalize().ok()?.starts_with(worktree_canonical) {
        return None;
    }
    let target_path = worktree.join(&valid);
    let meta = std::fs::symlink_metadata(&target_path).ok()?;
    if !meta.file_type().is_symlink() {
        return None;
    }
    let resolved = target_path.canonicalize().ok()?;
    if !resolved.starts_with(repo_canonical) || resolved == repo_canonical {
        return None;
    }
    let rel_resolved = resolved.strip_prefix(repo_canonical).ok()?;
    for comp in rel_resolved.components() {
        if comp
            .as_os_str()
            .to_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(".git"))
        {
            return None;
        }
    }
    Some(target_path)
}

async fn git_dirty_entries(
    worktree: &Path,
    ignored_links: &BTreeSet<String>,
) -> Result<Vec<String>> {
    let mut command = tokio::process::Command::new("git");
    command
        .arg("-C")
        .arg(worktree)
        .args([
            "status",
            "--porcelain",
            "-z",
            "--untracked-files=all",
            "--ignore-submodules=none",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(30), command.output())
        .await
        .context("git status timed out during worktree preflight")?
        .context("git status failed during worktree preflight")?;
    ensure!(
        output.status.success(),
        "git status failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let mut dirty = Vec::new();
    let mut records = output.stdout.split(|b| *b == 0);
    while let Some(raw) = records.next() {
        if raw.len() < 4 {
            continue;
        }
        let status = &raw[..2];
        let path = String::from_utf8_lossy(&raw[3..])
            .trim_end_matches('/')
            .to_owned();
        // Renames/copies emit an extra NUL-terminated path record.
        if status.contains(&b'R') || status.contains(&b'C') {
            let _ = records.next();
        }
        if ignored_links.contains(&path) {
            continue;
        }
        dirty.push(path);
    }
    Ok(dirty)
}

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
        materialize_worktree_dependencies(
            &repository,
            &worktree,
            &self.data_dir,
            work_id,
            &self.config.worktree,
        )
        .await;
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

    /// Evaluates whether an isolated worktree can be safely removed:
    /// 1. The associated work MUST have provably exited (`ProcessLiveness::Destroyed`); silence,
    ///    timeouts, `Unverified`, or a business settlement while a local process is live all block.
    /// 2. Checks `git status --porcelain -z --untracked-files=all --ignore-submodules=none`,
    ///    excluding verified Node-managed shared symlinks.
    pub async fn worktree_removal_preflight(
        &self,
        network: &str,
        work_id: &str,
    ) -> Result<WorktreeRemovalPreflight> {
        let worktree = worktrees_dir(&self.data_dir).join(work_id);
        let source_file = worktree_source_file(&self.data_dir, work_id);
        ensure!(worktree.exists(), "worktree for {work_id} does not exist");
        let source_text = std::fs::read_to_string(&source_file)
            .with_context(|| format!("missing worktree source metadata for {work_id}"))?;
        let repo_root = PathBuf::from(
            git(Path::new(&source_text), &["rev-parse", "--show-toplevel"])
                .await?
                .trim(),
        );
        let repo_canonical = repo_root.canonicalize()?;
        let worktree_canonical = worktree.canonicalize()?;

        let net = network.to_owned();
        let wid = work_id.to_owned();
        let liveness = self
            .store
            .call("worktree.liveness", move |store| {
                let attested_settlement = store.work_finish_is_attested(&net, &wid)?;
                if let Some(run) = store.work_record(&wid)? {
                    // User business settlement (Settled) never proves the underlying process exited (Destroyed).
                    if attested_settlement {
                        return Ok(ProcessLiveness::Unverified);
                    }
                    return Ok(run.liveness());
                }
                if let Some(work) = store.work(&net, &wid)? {
                    if attested_settlement {
                        return Ok(ProcessLiveness::Unverified);
                    }
                    return Ok(match work.outcome {
                        Some(outcome) if outcome.is_provably_destroyed() => {
                            ProcessLiveness::Destroyed
                        }
                        Some(WorkOutcome::Unverified) => ProcessLiveness::Unverified,
                        None => ProcessLiveness::Live,
                        _ => ProcessLiveness::Unverified,
                    });
                }
                Ok(ProcessLiveness::Unverified)
            })
            .await?;

        let mut blockers = Vec::new();
        if liveness != ProcessLiveness::Destroyed {
            blockers.push(format!(
                "work {work_id} is not provably destroyed (liveness={liveness:?})"
            ));
        }
        let managed_links: Vec<String> = load_managed_links(&self.data_dir, work_id)
            .into_iter()
            .filter(|rel| {
                is_verified_managed_symlink(&repo_canonical, &worktree_canonical, &worktree, rel)
                    .is_some()
            })
            .collect();
        let ignored_set: BTreeSet<String> = managed_links.iter().cloned().collect();
        let dirty_entries = git_dirty_entries(&worktree, &ignored_set).await?;
        if !dirty_entries.is_empty() {
            blockers.push(format!(
                "worktree has {} uncommitted or untracked path(s)",
                dirty_entries.len()
            ));
        }
        let safe_to_remove = blockers.is_empty();
        Ok(WorktreeRemovalPreflight {
            work_id: work_id.to_owned(),
            worktree,
            liveness,
            dirty_entries,
            managed_links,
            safe_to_remove,
            blockers,
        })
    }

    /// Removes an isolated worktree after passing destruction and cleanliness preflight.
    /// Never removes a worktree whose work is not provably `Destroyed`, even if `force_dirty` is true.
    pub async fn remove_worktree(
        &self,
        network: &str,
        work_id: &str,
        force_dirty: bool,
    ) -> Result<WorktreeRemovalPreflight> {
        let _lock = self
            .peer_delivery_locks
            .lock(&format!("worktree:{work_id}"))
            .await;
        let preflight = self.worktree_removal_preflight(network, work_id).await?;
        ensure!(
            preflight.liveness == ProcessLiveness::Destroyed,
            "refusing to remove worktree for {work_id}: process is not provably destroyed ({:?})",
            preflight.liveness
        );
        ensure!(
            preflight.dirty_entries.is_empty() || force_dirty,
            "refusing to remove dirty worktree for {work_id}: {}",
            preflight.dirty_entries.join(", ")
        );
        let source_file = worktree_source_file(&self.data_dir, work_id);
        let source_text = std::fs::read_to_string(&source_file)?;
        let repo_root = PathBuf::from(
            git(Path::new(&source_text), &["rev-parse", "--show-toplevel"])
                .await?
                .trim(),
        );
        let repo_canonical = repo_root.canonicalize()?;
        let worktree_canonical = preflight.worktree.canonicalize()?;

        // Unlink only verified managed symlinks before removing the worktree checkout.
        for rel in &preflight.managed_links {
            if let Some(link_path) = is_verified_managed_symlink(
                &repo_canonical,
                &worktree_canonical,
                &preflight.worktree,
                rel,
            ) {
                remove_managed_symlink(&link_path).with_context(|| {
                    format!(
                        "failed to unlink managed shared directory {rel:?} before worktree removal"
                    )
                })?;
            }
        }
        let wt_str = preflight
            .worktree
            .to_str()
            .context("worktree path is not UTF-8")?;
        if force_dirty {
            git(&repo_root, &["worktree", "remove", "--force", wt_str]).await?;
        } else {
            git(&repo_root, &["worktree", "remove", wt_str]).await?;
        }
        let _ = std::fs::remove_file(&source_file);
        let _ = std::fs::remove_file(worktree_links_file(&self.data_dir, work_id));
        Ok(preflight)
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

    #[tokio::test]
    async fn worktree_materializes_shared_dirs_and_worktreeinclude_and_enforces_destroyed_removal()
    -> Result<()> {
        let (node, dir, repository, access, _trigger) = dispatching().await?;
        let network = node
            .store
            .call("net", |store| store.network())
            .await?
            .unwrap();

        // Set up .gitignore, shared ignored directory, .worktreeinclude ignored file, and a non-ignored file.
        std::fs::write(repository.join(".gitignore"), "node_modules/\n.env.local\n")?;
        std::fs::write(
            repository.join(".worktreeinclude"),
            "# local private env copy\n.env.local\ntracked.txt\n../escape\n.git/config\n",
        )?;
        std::fs::write(repository.join("tracked.txt"), "tracked")?;
        fixture_git(
            &repository,
            &["add", ".gitignore", ".worktreeinclude", "tracked.txt"],
        )?;
        fixture_git(&repository, &["commit", "-m", "add ignore and include"])?;

        std::fs::create_dir_all(repository.join("node_modules/pkg"))?;
        std::fs::write(
            repository.join("node_modules/pkg/index.js"),
            "module.exports = 1;",
        )?;
        std::fs::write(repository.join(".env.local"), "LOCAL_FLAG=1\n")?;

        // Configure shared_directories on the node's config via a fresh worktree call.
        let mut custom_settings = node.config.worktree.clone();
        custom_settings.shared_directories = vec!["node_modules".into()];

        let result = node
            .tool(
                access.clone(),
                "track_work",
                json!({
                    "cwd": repository,
                    "isolation": "worktree",
                    "call_ref": "mat-1",
                    "title": "materialize",
                    "prompt": "test"
                }),
            )
            .await?;
        let work_id = result["work_id"].as_str().context("work_id")?.to_owned();
        let wt_path = PathBuf::from(
            result["isolation"]["worktree"]
                .as_str()
                .context("worktree")?,
        );

        // Materialize shared_directories explicitly as well (testing Layer 1 + Layer 2 together).
        materialize_worktree_dependencies(
            &repository,
            &wt_path,
            &node.data_dir,
            &work_id,
            &custom_settings,
        )
        .await;

        // .env.local was materialized via .worktreeinclude (independent copy/clone, not symlink).
        let env_meta = std::fs::symlink_metadata(wt_path.join(".env.local"))?;
        assert!(env_meta.is_file() && !env_meta.file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(wt_path.join(".env.local"))?,
            "LOCAL_FLAG=1\n"
        );

        // node_modules was materialized via shared_directories as a symlink.
        let nm_meta = std::fs::symlink_metadata(wt_path.join("node_modules"))?;
        assert!(nm_meta.file_type().is_symlink());

        // Removal preflight MUST refuse while work is still Live (Accepted).
        let live_preflight = node.worktree_removal_preflight(&network, &work_id).await?;
        assert_eq!(live_preflight.liveness, ProcessLiveness::Live);
        assert!(!live_preflight.safe_to_remove);
        assert!(
            node.remove_worktree(&network, &work_id, true)
                .await
                .is_err()
        );

        // Move work to Unverified -> MUST STILL refuse removal even with force_dirty=true!
        node.signal_work(
            &network,
            &work_id,
            crate::work::Signal::Concluded {
                outcome: WorkOutcome::Unverified,
                text: String::new(),
                reason: Some("lost".into()),
                failure: None,
            },
        )
        .await?;
        let unverified_preflight = node.worktree_removal_preflight(&network, &work_id).await?;
        assert_eq!(unverified_preflight.liveness, ProcessLiveness::Unverified);
        assert!(!unverified_preflight.safe_to_remove);
        assert!(
            node.remove_worktree(&network, &work_id, true)
                .await
                .is_err()
        );

        // Settle work cleanly as Completed (Destroyed) -> dirty worktree still blocked when force_dirty=false.
        node.signal_work(
            &network,
            &work_id,
            crate::work::Signal::Settled(WorkOutcome::Completed),
        )
        .await?;
        std::fs::write(wt_path.join("untracked_edit.txt"), "dirty")?;
        let dirty_preflight = node.worktree_removal_preflight(&network, &work_id).await?;
        assert_eq!(dirty_preflight.liveness, ProcessLiveness::Destroyed);
        assert!(
            dirty_preflight
                .dirty_entries
                .contains(&"untracked_edit.txt".to_owned())
        );
        assert!(!dirty_preflight.safe_to_remove);
        assert!(
            node.remove_worktree(&network, &work_id, false)
                .await
                .is_err()
        );

        // Clean untracked file -> preflight passes even with managed node_modules symlink & .env.local present!
        std::fs::remove_file(wt_path.join("untracked_edit.txt"))?;
        let clean_preflight = node.worktree_removal_preflight(&network, &work_id).await?;
        assert!(clean_preflight.safe_to_remove, "{clean_preflight:?}");
        node.remove_worktree(&network, &work_id, false).await?;
        assert!(!wt_path.exists());
        // Main repo's shared node_modules directory MUST remain intact!
        assert!(repository.join("node_modules/pkg/index.js").exists());

        close(node, dir).await
    }
}
