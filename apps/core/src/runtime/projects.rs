use super::*;
use crate::providers::{CatalogCoverage, ModelCatalog, ProviderProbeReadiness};
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct ProjectCache {
    roots: Vec<PathBuf>,
    scanned: Option<Instant>,
    paths: Vec<String>,
}

fn discover(roots: &[PathBuf]) -> Vec<String> {
    let mut paths = BTreeSet::new();
    let mut budget = 16 * 1024usize;
    let mut add = |path: &Path| {
        if let Some(s) = path.to_str()
            && !s.chars().any(char::is_control)
            && s.len() <= budget
            && paths.len() < 128
            && paths.insert(s.to_owned())
        {
            budget -= s.len();
        }
    };
    let allowed: Vec<_> = roots
        .iter()
        .take(128)
        .filter(|p| !p.to_string_lossy().to_lowercase().contains("trash"))
        .filter_map(|p| p.canonicalize().ok())
        .filter(|p| !p.to_string_lossy().to_lowercase().contains("trash") && p.is_dir())
        .collect();
    for path in &allowed {
        add(path);
    }
    let mut remaining = 2048;
    for root in allowed {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.take(remaining).flatten() {
            remaining -= 1;
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with('.')
                || name.contains("trash")
                || name == "node_modules"
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let path = entry.path();
            if [
                ".git",
                "Cargo.toml",
                "package.json",
                "pyproject.toml",
                "go.mod",
                "Package.swift",
                "build.gradle",
                "pom.xml",
            ]
            .iter()
            .any(|marker| {
                path.join(marker)
                    .symlink_metadata()
                    .is_ok_and(|m| !m.is_symlink())
            }) {
                add(&path);
            }
        }
        if remaining == 0 {
            break;
        }
    }
    paths.into_iter().collect()
}

impl Runtime {
    pub(super) async fn project_paths(&self, roots: &[PathBuf]) -> Vec<String> {
        let mut cache = self.project_cache.lock().await;
        if cache.roots == roots
            && cache
                .scanned
                .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
        {
            return cache.paths.clone();
        }
        let dirs = roots.to_vec();
        let paths = tokio::task::spawn_blocking(move || discover(&dirs))
            .await
            .unwrap_or_default();
        *cache = ProjectCache {
            roots: roots.to_vec(),
            scanned: Some(Instant::now()),
            paths: paths.clone(),
        };
        paths
    }

    pub(super) async fn agent_catalog(
        &self,
        enabled: &[&str],
    ) -> (Vec<String>, BTreeMap<String, Vec<String>>) {
        let mut unavailable = vec![];
        let mut models = BTreeMap::new();
        for name in enabled {
            let Ok(provider) = name.parse() else { continue };
            let probe = self.provider_probe_snapshot(provider).await;
            if matches!(
                probe.readiness(""),
                ProviderProbeReadiness::NeedsSetup { .. }
            ) {
                unavailable.push(name.to_string());
            } else if let ModelCatalog::Available {
                models: choices,
                coverage: CatalogCoverage::AccountAvailable,
            } = probe.catalog
                && choices.len() <= 128
                && choices.iter().map(|item| item.id.len()).sum::<usize>() <= 4096
            {
                models.insert(
                    name.to_string(),
                    choices.into_iter().map(|item| item.id).collect(),
                );
            }
        }
        (unavailable, models)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_authorized_roots_and_immediate_projects_are_offered() -> Result<()> {
        let temp = std::env::temp_dir().join(format!("vf-projects-{}", uuid::Uuid::new_v4()));
        let root = temp.join("allowed");
        for name in ["api", "tools/nested", ".private"] {
            std::fs::create_dir_all(root.join(name).join(".git"))?;
        }
        std::fs::create_dir_all(temp.join("outside/.git"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.join("outside"), root.join("escape"))?;
        let root = root.canonicalize()?;
        assert_eq!(
            discover(std::slice::from_ref(&root)),
            [root.to_string_lossy(), root.join("api").to_string_lossy()]
        );
        std::fs::remove_dir_all(temp)?;
        Ok(())
    }
}
