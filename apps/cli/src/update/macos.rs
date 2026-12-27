use super::{PROGRAMS, owned_directory, privatefs};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Read, Seek},
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

const REQUIREMENT: &str = r#"=identifier "cn.leaperone.vibeface" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "5UAHRS482C""#;

async fn assess(tool: &str, args: &[&str], binary: &Path) -> Result<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(45),
        tokio::process::Command::new(tool)
            .args(args)
            .arg(binary)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("macOS update assessment timed out")??;
    ensure!(output.status.success(), "{tool} rejected the macOS update");
    Ok(String::from_utf8(output.stderr)?)
}

pub(super) async fn verify_programs(package: &Path) -> Result<()> {
    for name in PROGRAMS {
        let binary = package.join(name);
        assess(
            "/usr/bin/codesign",
            &["--verify", "--strict", "-R", REQUIREMENT],
            &binary,
        )
        .await?;
        let info = assess("/usr/bin/codesign", &["-dvvv"], &binary).await?;
        ensure!(
            info.lines().any(|line| line.starts_with("CodeDirectory ")
                && line.split(['(', ')', ',']).any(|flag| flag == "runtime")),
            "missing hardened runtime for {name}"
        );
        let gatekeeper = assess(
            "/usr/sbin/spctl",
            &[
                "-a",
                "-vvv",
                "-t",
                "open",
                "--context",
                "context:primary-signature",
            ],
            &binary,
        )
        .await?;
        ensure!(
            gatekeeper
                .lines()
                .any(|line| line == "source=Notarized Developer ID"),
            "missing Apple notarization for {name}"
        );
    }
    Ok(())
}

fn unchanged(source: &mut fs::File, destination: &Path) -> Result<bool> {
    let mut previous = match privatefs::open_no_follow(destination) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err.into()),
    };
    let metadata = previous.metadata()?;
    ensure!(
        metadata.is_file() && privatefs::owned_by_current_account(destination)?,
        "unexpected service executable"
    );
    if metadata.len() != source.metadata()?.len() || metadata.permissions().mode() & 0o7777 != 0o700
    {
        return Ok(false);
    }
    let (mut left, mut right) = ([0; 32768], [0; 32768]);
    loop {
        let size = source.read(&mut left)?;
        if size == 0 {
            return Ok(previous.read(&mut right)? == 0);
        }
        previous.read_exact(&mut right[..size])?;
        if left[..size] != right[..size] {
            return Ok(false);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServiceCore {
    pub(crate) binary: PathBuf,
    pub(crate) web_dir: Option<PathBuf>,
}

fn canonical_web_dir(package: &Path) -> Option<PathBuf> {
    let web = package.join("web");
    web.is_dir().then_some(web)
}

// launchd follows current into a different releases directory on every update.
// Keep the executable itself at a fixed path. Never overwrite a running Mach-O in place.
pub(crate) fn service_core(core: &Path) -> Result<ServiceCore> {
    // The launcher may supply either current/... or its resolved releases/<version>/... path.
    let package = core
        .parent()
        .context("missing Core directory")?
        .canonicalize()?;
    let Some(releases) = package.parent().filter(|p| p.ends_with("releases")) else {
        return Ok(ServiceCore {
            binary: core.to_owned(),
            web_dir: None,
        });
    };
    let root = releases.parent().context("missing installation root")?;
    let current = root.join("current");
    if !current.is_symlink() || fs::canonicalize(&current)? != package {
        return Ok(ServiceCore {
            binary: core.to_owned(),
            web_dir: None,
        });
    }
    owned_directory(root)?;
    owned_directory(releases)?;
    owned_directory(&package)?;
    let dir = root.join("service-runtime");
    match privatefs::create_dir_new(&dir) {
        Ok(()) => (),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => (),
        Err(err) => return Err(err.into()),
    }
    owned_directory(&dir)?;
    privatefs::ensure_private(&dir, "service runtime")?;
    let lock = privatefs::open_or_create(&dir.join("prepare.lock"))?;
    lock.lock()?;
    for name in [PROGRAMS[0], "web"] {
        let link = dir.join(name);
        let target = current.join(name);
        if let Err(err) = symlink(&target, &link) {
            ensure!(
                err.kind() == io::ErrorKind::AlreadyExists && fs::read_link(&link)? == target,
                "unexpected service runtime entry {name}"
            );
        }
    }
    let destination = dir.join(PROGRAMS[1]);
    let mut input = privatefs::open_no_follow(&package.join(PROGRAMS[1]))?;
    ensure!(input.metadata()?.is_file(), "invalid managed Core");
    if unchanged(&mut input, &destination)? {
        ensure!(
            fs::canonicalize(&current)? == package,
            "active release changed during startup"
        );
        return Ok(ServiceCore {
            binary: destination,
            web_dir: canonical_web_dir(&package),
        });
    }
    input.rewind()?;
    let temp = dir.join(format!(".core-{}", uuid::Uuid::new_v4()));
    let mut output = privatefs::create_new(&temp)?;
    let result = (|| -> Result<()> {
        io::copy(&mut input, &mut output)?;
        output.set_permissions(fs::Permissions::from_mode(0o700))?;
        output.sync_all()?;
        drop(output);
        ensure!(
            fs::canonicalize(&current)? == package,
            "active release changed during startup"
        );
        privatefs::durable_rename(&temp, &destination)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    Ok(ServiceCore {
        binary: destination,
        web_dir: canonical_web_dir(&package),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_service_keeps_a_real_path_through_update_and_rollback() -> Result<()> {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        let _guard = TempDirGuard(dir.clone());
        let releases = dir.join("releases");
        fs::create_dir_all(&releases)?;
        let stable = dir.join("service-runtime/vibeface-core");
        for version in ["one", "two", "one"] {
            let package = releases.join(version);
            fs::create_dir_all(package.join("web"))?;
            let source = package.join("vibeface-core");
            let success = version == "one";
            fs::copy(
                if success {
                    "/usr/bin/true"
                } else {
                    "/usr/bin/false"
                },
                &source,
            )?;
            fs::write(package.join("vibeface"), version)?;
            privatefs::point_dir_link(&package, &dir.join("current"))?;
            let service = service_core(&dir.join("current/vibeface-core"))?;
            let path = service.binary;
            assert_eq!(path.canonicalize()?, stable);
            assert_eq!(service.web_dir, Some(package.join("web")));
            assert_eq!(
                fs::read(path.with_file_name("vibeface"))?,
                version.as_bytes()
            );
            assert_eq!(
                path.with_file_name("web").canonicalize()?,
                package.join("web")
            );
            assert_eq!(fs::read(&source)?, fs::read(&path)?);
            assert_eq!(
                std::process::Command::new(&path).status()?.success(),
                success
            );
            use std::os::unix::fs::MetadataExt;
            let inode = path.metadata()?.ino();
            assert_eq!(service_core(&source)?.binary.metadata()?.ino(), inode);
        }
        let one = releases.join("one");
        fs::remove_dir_all(one.join("web"))?;
        assert_eq!(service_core(&one.join("vibeface-core"))?.web_dir, None);
        fs::write(one.join("web"), b"not a directory")?;
        assert_eq!(service_core(&one.join("vibeface-core"))?.web_dir, None);
        fs::remove_file(&stable)?;
        symlink("/usr/bin/true", &stable)?;
        assert!(service_core(&releases.join("one/vibeface-core")).is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a downloaded signed macOS release"]
    async fn accepts_published_programs() -> Result<()> {
        let package = PathBuf::from(
            std::env::var_os("VIBEFACE_TEST_SIGNED_PACKAGE").context("missing signed fixture")?,
        );
        verify_programs(&package).await?;
        let dir = std::env::temp_dir()
            .canonicalize()?
            .join(uuid::Uuid::new_v4().to_string());
        let managed = dir.join("releases/signed");
        fs::create_dir_all(&managed)?;
        for name in PROGRAMS {
            fs::copy(package.join(name), managed.join(name))?;
        }
        privatefs::point_dir_link(&managed, &dir.join("current"))?;
        service_core(&managed.join(PROGRAMS[1]))?;
        verify_programs(&dir.join("service-runtime")).await?;
        fs::copy("/usr/bin/true", managed.join(PROGRAMS[1]))?;
        assert!(
            verify_programs(&managed)
                .await
                .unwrap_err()
                .to_string()
                .contains("codesign rejected")
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn rejects_different_signer_before_executing_candidate() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        fs::copy("/usr/bin/true", dir.join(PROGRAMS[0])).unwrap();
        assert!(
            verify_programs(&dir)
                .await
                .unwrap_err()
                .to_string()
                .contains("codesign rejected")
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
