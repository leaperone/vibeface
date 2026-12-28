//! Protocols shared by the human CLI and the Vibeface core process.
//!
//! This crate deliberately contains no data store, network daemon, scheduler, or provider
//! executor.  It only knows bounded wire values and the direct App Server client used by both
//! processes.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, value::RawValue};
use std::{
    io::Write as _,
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
};

pub const UPDATE_PROTOCOL: u32 = 1;
pub const DATA_EPOCH: u32 = 1;
pub const MAX_CONTROL_PACKET: usize = 1024 * 1024;
const CONTROL_IO_TIMEOUT: Duration = Duration::from_secs(30);
const CONTROL_WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub mod discovery;
pub mod tool_preflight;

/// A bounded request handled by a standalone core process.  The core owns all data access and
/// turns these DTOs into its internal Config, identity and Store values.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlRequest {
    Init {
        options: Box<init::InitOptions>,
    },
    Inspect {
        data_dir: PathBuf,
    },
    DiscoverLocalNodes {
        app_profile_dir: PathBuf,
        #[serde(default)]
        remembered_data_dirs: Vec<PathBuf>,
    },
    Access {
        data_dir: PathBuf,
        json: bool,
    },
    LocalSetup {
        data_dir: PathBuf,
    },
    SetLocalAccess {
        data_dir: PathBuf,
        enabled: bool,
    },
    Join {
        data_dir: PathBuf,
        link: String,
        name: String,
    },
    Wallet {
        data_dir: PathBuf,
        operation: Value,
    },
    Mesh {
        data_dir: PathBuf,
        operation: Value,
    },
    /// Set one config.json value in the running Node or, stopped, in the file.
    ConfigSet {
        data_dir: PathBuf,
        key: String,
        value: Value,
    },
}

/// Read by owner processes only. A loopback connection does not prove an OS account.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalHttpCredential {
    pub origin: String,
    pub node_id: String,
    pub capability: String,
}

impl LocalHttpCredential {
    pub fn read(data_dir: &Path) -> Result<Self> {
        use vibeface_bridge::platform::privatefs;
        privatefs::ensure_private(data_dir, "the local Node directory")?;
        let credential: Self = serde_json::from_slice(&privatefs::read_private_bounded(
            &data_dir.join("local-access.json"),
            4096,
            "the local HTTP credential",
        )?)?;
        let token = |value: &str| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        };
        let url = reqwest::Url::parse(&credential.origin)?;
        ensure!(
            url.scheme() == "http"
                && url.host_str() == Some("127.0.0.1")
                && url.port().is_some()
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && token(&credential.node_id)
                && token(&credential.capability),
            "invalid local HTTP credential"
        );
        Ok(credential)
    }

    pub fn require_origin(&self, url: &reqwest::Url) -> Result<()> {
        ensure!(
            url.origin().ascii_serialization() == self.origin
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none(),
            "local HTTP credential belongs to another Node origin"
        );
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum ControlResponse {
    Success(Map<String, Value>),
    Failure(String),
}

#[derive(Serialize, Deserialize)]
#[serde(
    deny_unknown_fields,
    bound(deserialize = "R: Deserialize<'de>, E: Deserialize<'de>")
)]
struct ControlWireResponse<R, E> {
    ok: bool,
    #[serde(
        default,
        deserialize_with = "present_control_field",
        skip_serializing_if = "Option::is_none"
    )]
    result: Option<R>,
    #[serde(
        default,
        deserialize_with = "present_control_field",
        skip_serializing_if = "Option::is_none"
    )]
    error: Option<E>,
}

// The field's own type handles explicit null. An omitted field alone becomes None.
fn present_control_field<'de, D, T>(decoder: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(decoder).map(Some)
}

impl Serialize for ControlResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = match self {
            Self::Success(result) => ControlWireResponse {
                ok: true,
                result: Some(result),
                error: None,
            },
            Self::Failure(error) => ControlWireResponse {
                ok: false,
                result: None,
                error: Some(error.as_str()),
            },
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ControlResponse {
    fn deserialize<D: serde::Deserializer<'de>>(decoder: D) -> Result<Self, D::Error> {
        struct ResponseVisitor;

        impl<'de> serde::de::Visitor<'de> for ResponseVisitor {
            type Value = ControlResponse;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a core control response object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                let wire = ControlWireResponse::<Map<String, Value>, String>::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?;
                match (wire.ok, wire.result, wire.error) {
                    (true, Some(result), None) => Ok(ControlResponse::Success(result)),
                    (false, None, Some(error)) => Ok(ControlResponse::Failure(error)),
                    _ => Err(serde::de::Error::custom(
                        "core control response must carry exactly one matching payload",
                    )),
                }
            }
        }

        decoder.deserialize_map(ResponseVisitor)
    }
}

impl ControlResponse {
    pub fn into_result(self) -> Result<Value> {
        match self {
            Self::Success(result) => Ok(Value::Object(result)),
            Self::Failure(error) => bail!(error),
        }
    }
}

async fn read_bounded<R>(mut stream: R, limit: usize, label: &str, forward: bool) -> Result<Vec<u8>>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return Ok(bytes);
        }
        ensure!(
            bytes.len().saturating_add(count) <= limit,
            "core control {label} exceeds {limit} bytes"
        );
        if forward {
            let mut stderr = std::io::stderr().lock();
            let _ = stderr.write_all(&chunk[..count]);
            let _ = stderr.flush();
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
}

async fn wait_for_exit(child: &mut Child, timeout: Option<Duration>) -> Result<ExitStatus> {
    match timeout {
        Some(timeout) => tokio::time::timeout(timeout, child.wait())
            .await
            .context("core control process did not exit before the deadline")?
            .map_err(Into::into),
        None => Ok(child.wait().await?),
    }
}

/// Execute one bounded request in the sibling core binary and decode its single JSON response.
async fn request_output(core: &Path, request: &ControlRequest) -> Result<Vec<u8>> {
    ensure!(core.is_absolute(), "core executable path must be absolute");
    let mut child = Command::new(core)
        .arg("--control")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("start core control process: {}", core.display()))?;
    let mut stdin = child
        .stdin
        .take()
        .context("core control stdin unavailable")?;
    let mut bytes = serde_json::to_vec(request)?;
    bytes.push(b'\n');
    ensure!(
        bytes.len() <= MAX_CONTROL_PACKET,
        "core control request is too large"
    );
    match tokio::time::timeout(CONTROL_WRITE_TIMEOUT, stdin.write_all(&bytes)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error.into());
        }
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error).context("core control stdin timed out");
        }
    }
    drop(stdin);
    let stdout = child
        .stdout
        .take()
        .context("core control stdout unavailable")?;
    let stderr = child
        .stderr
        .take()
        .context("core control stderr unavailable")?;
    let forward_stderr = matches!(request, ControlRequest::Join { .. });
    let streams = async {
        tokio::try_join!(
            read_bounded(stdout, MAX_CONTROL_PACKET, "stdout", false),
            read_bounded(stderr, MAX_CONTROL_PACKET, "stderr", forward_stderr),
        )
    };
    let streams = if forward_stderr {
        streams.await
    } else {
        match tokio::time::timeout(CONTROL_IO_TIMEOUT, streams).await {
            Ok(streams) => streams,
            Err(_) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                bail!("core control request timed out; outcome may be unknown")
            }
        }
    };
    let (output, error_output) = match streams {
        Ok(streams) => streams,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error);
        }
    };
    let status = match wait_for_exit(&mut child, (!forward_stderr).then_some(CONTROL_IO_TIMEOUT))
        .await
    {
        Ok(status) => status,
        Err(error) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            return Err(error).context("core control request timed out; outcome may be unknown");
        }
    };
    if !status.success() {
        bail!(
            "core control process failed: {}",
            String::from_utf8_lossy(&error_output)
        );
    }
    Ok(output)
}

/// Execute one request and decode the generic response envelope.
pub async fn request(core: &Path, request: &ControlRequest) -> Result<Value> {
    let output = request_output(core, request).await?;
    let response: ControlResponse =
        serde_json::from_slice(&output).context("invalid core control response")?;
    response.into_result()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawControlResponse {
    ok: bool,
    #[serde(default, deserialize_with = "present_control_field")]
    result: Option<Box<RawValue>>,
    #[serde(default, deserialize_with = "present_control_field")]
    error: Option<String>,
}

/// Discovery-specific response path. The result stays a `RawValue` until the shared Discovery
/// decoder sees it, preserving duplicate nested keys that generic `Value` decoding would erase.
pub async fn request_discovery(
    core: &Path,
    request: &ControlRequest,
) -> Result<discovery::Discovery> {
    ensure!(
        matches!(request, ControlRequest::DiscoverLocalNodes { .. }),
        "discovery request required"
    );
    let output = request_output(core, request).await?;
    let response: RawControlResponse =
        serde_json::from_slice(&output).context("invalid core control response")?;
    let result = match (response.ok, response.result, response.error) {
        (true, Some(result), None) if result.get().trim() != "null" => result,
        (false, None, Some(error)) => bail!(error),
        _ => bail!("core control response must carry exactly one matching payload"),
    };
    serde_json::from_str(result.get()).context("invalid Core discovery response")
}

/// Resolve the core executable installed next to the CLI.  Development builds use Cargo's
/// target directory, while packaged installs put both binaries in the same release directory.
pub fn sibling_core(cli: &Path) -> Result<PathBuf> {
    // macOS can return the PATH symlink in current_exe(). The Core lives with its target.
    #[cfg(unix)]
    let cli = cli.canonicalize().context("resolve installed CLI")?;
    let parent = cli.parent().context("CLI executable has no parent")?;
    let name = if cfg!(windows) {
        "vibeface-core.exe"
    } else {
        "vibeface-core"
    };
    Ok(parent.join(name))
}

pub mod agent;
pub mod init;
pub mod inspection;
pub mod maintenance;
pub mod managed_node;
pub mod mcp;
pub mod observation;
pub mod osc7501;
pub mod provider;
pub mod tool_receipt;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn installer_symlink_locates_the_core_in_the_selected_release() -> Result<()> {
        use std::{fs, os::unix::fs::symlink};
        let root = std::env::temp_dir().join(format!("vf-launch-{}", uuid::Uuid::new_v4()));
        let bin = root.join("command path");
        let package = root.join("releases/fixture");
        fs::create_dir_all(&bin)?;
        fs::create_dir_all(&package)?;
        fs::write(package.join("vibeface"), b"fixture")?;
        symlink("releases/fixture", root.join("current"))?;
        symlink(root.join("current/vibeface"), bin.join("vibeface"))?;
        assert_eq!(
            sibling_core(&bin.join("vibeface"))?,
            package.canonicalize()?.join("vibeface-core")
        );
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn control_response_has_one_matching_wire_payload() -> Result<()> {
        for text in [
            r#"{"ok":true,"result":{}}"#,
            r#"{"ok":true,"result":{"status":"running"}}"#,
            r#"{"ok":false,"error":"not initialized"}"#,
            r#"{"ok":false,"error":"core control response is too large"}"#,
        ] {
            let reply = serde_json::from_str::<ControlResponse>(text)?;
            assert_eq!(serde_json::to_string(&reply)?, text);
        }
        for text in [
            r#"[true,{}]"#,
            r#"null"#,
            r#"{"result":{}}"#,
            r#"{"ok":"true","result":{}}"#,
            r#"{"ok":true}"#,
            r#"{"ok":true,"result":null}"#,
            r#"{"ok":true,"result":[]}"#,
            r#"{"ok":true,"result":false}"#,
            r#"{"ok":true,"result":{},"error":null}"#,
            r#"{"ok":true,"result":{},"error":"contradiction"}"#,
            r#"{"ok":false}"#,
            r#"{"ok":false,"error":null}"#,
            r#"{"ok":false,"error":5}"#,
            r#"{"ok":false,"result":null,"error":"contradiction"}"#,
            r#"{"ok":false,"result":{},"error":"contradiction"}"#,
            r#"{"ok":true,"ok":true,"result":{}}"#,
            r#"{"ok":true,"result":{},"result":{}}"#,
            r#"{"ok":false,"error":"one","error":"two"}"#,
            r#"{"ok":true,"result":{},"extra":1}"#,
        ] {
            assert!(
                serde_json::from_str::<ControlResponse>(text).is_err(),
                "{text}"
            );
        }
        Ok(())
    }

    #[test]
    fn discover_local_nodes_control_request_has_a_strict_wire_shape() -> Result<()> {
        let request = ControlRequest::DiscoverLocalNodes {
            app_profile_dir: PathBuf::from("/controlled/profile"),
            remembered_data_dirs: vec![PathBuf::from("/controlled/node")],
        };
        assert_eq!(
            serde_json::to_value(request)?,
            serde_json::json!({
                "command":"discover_local_nodes",
                "app_profile_dir":"/controlled/profile",
                "remembered_data_dirs":["/controlled/node"]
            })
        );
        Ok(())
    }

    #[test]
    fn local_http_credentials_require_owner_protection_and_bind_the_origin() -> Result<()> {
        use vibeface_bridge::platform::privatefs;
        let dir =
            std::env::temp_dir().join(format!("vibeface-local-http-{}", uuid::Uuid::new_v4()));
        privatefs::create_dir(&dir)?;
        let path = dir.join("local-access.json");
        let credential = LocalHttpCredential {
            origin: "http://127.0.0.1:4791".into(),
            node_id: "a".repeat(64),
            capability: "b".repeat(64),
        };
        privatefs::write_atomic(&path, &serde_json::to_vec(&credential)?)?;
        let read = LocalHttpCredential::read(&dir)?;
        read.require_origin(&reqwest::Url::parse(&credential.origin)?)?;
        for origin in [
            "http://127.0.0.1:4792",
            "https://remote.example",
            "http://secret@127.0.0.1:4791",
            "http://127.0.0.1:4791/?redirect=remote",
        ] {
            assert!(read.require_origin(&reqwest::Url::parse(origin)?).is_err());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
            assert!(
                LocalHttpCredential::read(&dir).is_err(),
                "credentials readable by another account are rejected"
            );
            std::fs::remove_file(&path)?;
            let target = dir.join("credential");
            privatefs::write_atomic(&target, &serde_json::to_vec(&credential)?)?;
            std::os::unix::fs::symlink(&target, &path)?;
            assert!(
                LocalHttpCredential::read(&dir).is_err(),
                "a credential symlink is rejected"
            );
        }
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    enum FixtureKind {
        Output,
        Status,
        Contradictory,
        DiscoveryDuplicate,
    }

    struct ChildFixture {
        directory: PathBuf,
        executable: PathBuf,
    }

    fn fixture(kind: FixtureKind) -> Result<ChildFixture> {
        let directory =
            std::env::temp_dir().join(format!("vibeface-control-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory)?;
        let executable = directory.join(if cfg!(windows) { "core.cmd" } else { "core" });
        #[cfg(unix)]
        {
            let script = match kind {
                FixtureKind::Output
                | FixtureKind::Contradictory
                | FixtureKind::DiscoveryDuplicate => "output.sh",
                FixtureKind::Status => "status.sh",
            };
            std::os::unix::fs::symlink(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures")
                    .join(script),
                &executable,
            )?;
        }
        #[cfg(windows)]
        std::fs::write(
            &executable,
            match kind {
                FixtureKind::Output
                | FixtureKind::Contradictory
                | FixtureKind::DiscoveryDuplicate => {
                    "@echo off\r\nmore > nul\r\ntype \"%~dp0stdout\"\r\n"
                }
                FixtureKind::Status => {
                    "@echo off\r\nmore > nul\r\necho {\"ok\":true,\"result\":{}}\r\nexit /b 7\r\n"
                }
            },
        )?;
        let stdout = directory.join("stdout");
        match kind {
            FixtureKind::Output => std::fs::write(stdout, vec![b'.'; MAX_CONTROL_PACKET + 1])?,
            FixtureKind::Contradictory => std::fs::write(
                stdout,
                b"{\"ok\":true,\"result\":{},\"error\":\"contradiction\"}\n",
            )?,
            FixtureKind::DiscoveryDuplicate => std::fs::write(
                stdout,
                br#"{"ok":true,"result":{"nodes":[{"status":"stopped","status":"stopped","device_id":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","data_dir":"/tmp/node","sources":["remembered"],"local_listen":"127.0.0.1:1","listen":"127.0.0.1:2","web_enabled":true,"core_version":"0.0.1"}],"warnings":[],"user_service_registered":false}}
"#,
            )?,
            FixtureKind::Status => {}
        }
        Ok(ChildFixture {
            directory,
            executable,
        })
    }

    /// A child that stays alive after closing its streams, used to reach the wait deadline.
    fn lingering_child() -> Result<tokio::process::Child> {
        #[cfg(unix)]
        let mut command = Command::new("sh");
        #[cfg(unix)]
        command.args(["-c", "exec sleep 1"]);
        #[cfg(windows)]
        let mut command = Command::new("cmd");
        // `waitfor` returns once its deadline passes, with no signal ever sent.
        #[cfg(windows)]
        command.args(["/c", "waitfor /t 1 vibeface-control-test"]);
        Ok(command
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?)
    }

    #[tokio::test]
    async fn control_client_bounds_child_output_before_waiting_for_exit() -> Result<()> {
        let fixture = fixture(FixtureKind::Output)?;
        let error = request(
            &fixture.executable,
            &ControlRequest::Inspect {
                data_dir: std::env::temp_dir().join("vibeface-control-test"),
            },
        )
        .await
        .expect_err("oversized child output must be rejected");
        assert!(error.to_string().contains("stdout exceeds"), "{error:#}");
        std::fs::remove_dir_all(fixture.directory)?;
        Ok(())
    }

    #[tokio::test]
    async fn control_client_rejects_ok_response_from_nonzero_child() -> Result<()> {
        let fixture = fixture(FixtureKind::Status)?;
        let error = request(
            &fixture.executable,
            &ControlRequest::Init {
                options: Box::new(init::InitOptions::new(
                    std::env::temp_dir().join("vibeface-control-test"),
                )),
            },
        )
        .await
        .expect_err("nonzero child must not prove an accepted result");
        assert!(
            error.to_string().contains("core control process failed"),
            "{error:#}"
        );
        std::fs::remove_dir_all(fixture.directory)?;
        Ok(())
    }

    #[tokio::test]
    async fn control_client_rejects_contradictory_response_from_zero_exit_child() -> Result<()> {
        let fixture = fixture(FixtureKind::Contradictory)?;
        let result = request(
            &fixture.executable,
            &ControlRequest::Inspect {
                data_dir: std::env::temp_dir().join("vibeface-control-test"),
            },
        )
        .await;
        std::fs::remove_dir_all(fixture.directory)?;
        let error = result.expect_err("a zero exit status must not validate a contradictory reply");
        assert_eq!(error.to_string(), "invalid core control response");
        assert!(
            error
                .root_cause()
                .to_string()
                .contains("exactly one matching payload"),
            "{error:#}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn discovery_client_preserves_and_rejects_nested_duplicate_fields() -> Result<()> {
        let fixture = fixture(FixtureKind::DiscoveryDuplicate)?;
        let request = ControlRequest::DiscoverLocalNodes {
            app_profile_dir: PathBuf::from("/tmp/profile"),
            remembered_data_dirs: Vec::new(),
        };
        let error = request_discovery(&fixture.executable, &request)
            .await
            .expect_err("duplicate nested discovery fields must be rejected");
        assert!(
            error
                .root_cause()
                .to_string()
                .contains("duplicate discovery field"),
            "{error:#}"
        );
        std::fs::remove_dir_all(fixture.directory)?;
        Ok(())
    }

    #[test]
    fn discovery_response_rejects_explicit_counterpart_nulls() {
        let error_null = r#"{"ok":true,"result":{"nodes":[],"warnings":[],"user_service_registered":false},"error":null}"#;
        assert!(serde_json::from_str::<RawControlResponse>(error_null).is_err());
        let result_null = serde_json::from_str::<RawControlResponse>(
            r#"{"ok":false,"result":null,"error":"discovery failed"}"#,
        )
        .expect("RawValue preserves explicit result null");
        assert!(!matches!(
            (result_null.ok, result_null.result, result_null.error),
            (false, None, Some(_))
        ));
    }

    #[tokio::test]
    async fn control_client_bounds_a_child_that_closes_streams_but_keeps_running() -> Result<()> {
        let mut child = lingering_child()?;
        let error = wait_for_exit(&mut child, Some(Duration::from_millis(20)))
            .await
            .expect_err("a hanging child must hit the wait deadline");
        let _ = child.kill().await;
        let _ = child.wait().await;
        assert!(error.to_string().contains("deadline"), "{error:#}");
        Ok(())
    }
}
