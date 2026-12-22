//! Resolve a requested policy to one verified GPU before loading model weights.
use crate::Config;
use anyhow::{Context, Result, bail, ensure};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::{
    env,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{process::Command, time::timeout};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, ValueEnum, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Auto,
    Cuda,
    Vulkan,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cuda,
    Vulkan,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Vulkan => "vulkan",
        }
    }

    fn engine(self, cfg: &Config) -> Result<&Path> {
        match self {
            Self::Cuda => cfg.cuda_engine.as_deref(),
            Self::Vulkan => cfg.vulkan_engine.as_deref(),
        }
        .or(cfg.engine.as_deref())
        .with_context(|| {
            format!(
                "no {} worker configured, use init --{}-engine",
                self.name(),
                self.name()
            )
        })
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Device {
    backend: String,
    #[serde(rename = "type")]
    kind: String,
    pub index: u32,
    name: String,
    pub description: String,
    pub pci_bus_id: Option<String>,
}

impl Device {
    pub fn nvidia(&self) -> bool {
        self.backend == "cuda"
            || self.description.to_ascii_lowercase().contains("nvidia")
            || self.pci_bus_id.as_ref().is_some_and(|id| {
                std::fs::read_to_string(format!("/sys/bus/pci/devices/{id}/vendor"))
                    .is_ok_and(|s| s.trim() == "0x10de")
            })
    }

    fn usable(&self, backend: Backend) -> bool {
        let desc = self.description.to_ascii_lowercase();
        self.kind == "gpu"
            && self.backend == backend.name()
            && !["llvmpipe", "lavapipe", "swiftshader", "software rasterizer"]
                .iter()
                .any(|name| desc.contains(name))
    }

    fn matches(&self, selector: &str) -> bool {
        self.name.eq_ignore_ascii_case(selector)
            || self
                .description
                .to_ascii_lowercase()
                .contains(&selector.to_ascii_lowercase())
            || self.pci_bus_id.as_deref().is_some_and(|id| {
                id.trim_start_matches('0')
                    .eq_ignore_ascii_case(selector.trim_start_matches('0'))
            })
    }
}

#[derive(Debug, Serialize)]
pub struct Runtime {
    pub backend: Backend,
    pub device: Device,
    pub build: String,
    pub fallback_reason: Option<String>,
    #[serde(skip)]
    engine: PathBuf,
}

// Use the same binary, working directory and private library search path for
// discovery and inference. Do not alter the user's loader configuration.
fn command(engine: &Path) -> Result<Command> {
    let dir = engine.parent().context("invalid worker path")?;
    let mut cmd = crate::process::child(engine);
    cmd.current_dir(dir).stdin(Stdio::null());
    let libs = dir.join("lib");
    if libs.is_dir() {
        let inherited = env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        let paths = std::iter::once(libs)
            .chain(env::split_paths(&inherited).filter(|p| !p.as_os_str().is_empty()));
        cmd.env("LD_LIBRARY_PATH", env::join_paths(paths)?);
    }
    Ok(cmd)
}

async fn inspect(engine: &Path, args: &[&str]) -> Result<String> {
    let output = timeout(
        Duration::from_secs(20),
        command(engine)?.args(args).output(),
    )
    .await
    .context("device probe timed out")?
    .with_context(|| format!("run {}", engine.display()))?;
    ensure!(
        output.status.success(),
        "{} {args:?} failed ({}) {}",
        engine.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8(output.stdout)?)
}

#[derive(Deserialize)]
struct Inventory {
    devices: Vec<Device>,
}

struct Probe {
    engine: PathBuf,
    build: String,
    devices: Vec<Device>,
}

async fn probe(cfg: &Config, backend: Backend) -> Result<Probe> {
    let path = backend.engine(cfg)?;
    let engine = path
        .canonicalize()
        .with_context(|| format!("resolve {}", path.display()))?;
    let version = inspect(&engine, &["--version"]).await?;
    let name = backend.name();
    let enabled = version
        .lines()
        .find_map(|s| s.strip_prefix("backends:"))
        .context("missing worker backend list")?;
    ensure!(
        enabled.split(',').any(|s| s.trim() == name),
        "{} lacks {name} support (built with {})",
        engine.display(),
        enabled.trim()
    );
    let json = inspect(&engine, &["--backend", name, "--list-devices", "--json"]).await?;
    let inventory: Inventory = serde_json::from_str(&json).context("invalid worker device list")?;
    let devices = inventory
        .devices
        .into_iter()
        .filter(|d| d.usable(backend))
        .collect();
    Ok(Probe {
        engine,
        build: version.trim().into(),
        devices,
    })
}

fn choose(
    mut probe: Probe,
    backend: Backend,
    selector: Option<&str>,
    auto: bool,
) -> Result<Option<Runtime>> {
    if let Some(selector) = selector {
        probe.devices.retain(|d| d.matches(selector));
    } else if auto && probe.devices.iter().any(Device::nvidia) {
        probe.devices.retain(Device::nvidia);
    }
    ensure!(
        probe.devices.len() <= 1,
        "multiple {} GPUs match, use --device with a PCI ID or device name: {:?}",
        backend.name(),
        probe.devices
    );
    Ok(probe.devices.pop().map(|device| Runtime {
        backend,
        device,
        engine: probe.engine,
        build: probe.build,
        fallback_reason: None,
    }))
}

impl Runtime {
    pub fn command(&self) -> Result<Command> {
        command(&self.engine)
    }

    pub async fn resolve(cfg: &Config) -> Result<Self> {
        Self::select(cfg.backend, cfg.device.as_deref(), |b| probe(cfg, b)).await
    }

    async fn select(
        mode: Mode,
        selector: Option<&str>,
        discover: impl AsyncFn(Backend) -> Result<Probe>,
    ) -> Result<Self> {
        let order: &[Backend] = match mode {
            Mode::Auto => &[Backend::Cuda, Backend::Vulkan],
            Mode::Cuda => &[Backend::Cuda],
            Mode::Vulkan => &[Backend::Vulkan],
        };
        let mut issues = Vec::new();
        for &backend in order {
            let name = backend.name();
            let detected = match discover(backend).await {
                Ok(p) => p,
                Err(e) => {
                    issues.push(format!("{name}: {e:#}"));
                    continue;
                }
            };
            // Ambiguous selectors are user errors. Never resolve them by switching APIs.
            let Some(mut runtime) = choose(detected, backend, selector, mode == Mode::Auto)? else {
                issues.push(format!(
                    "{name}: no hardware GPU matching {}",
                    selector.unwrap_or("any device")
                ));
                continue;
            };
            if backend == Backend::Vulkan && runtime.device.nvidia() && !issues.is_empty() {
                let reason = issues.join(", ");
                eprintln!("Warning: {reason}. Using Vulkan on NVIDIA.");
                runtime.fallback_reason = Some(reason);
            }
            eprintln!(
                "Requested {mode:?}, using {name} on {} ({})",
                runtime.device.description,
                runtime
                    .device
                    .pci_bus_id
                    .as_deref()
                    .unwrap_or(&runtime.device.name)
            );
            return Ok(runtime);
        }
        bail!(
            "No usable GPU for {mode:?}. {}. Check worker paths, runtime libraries, GPU drivers and --device.",
            issues.join(", ")
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn inventory(backend: Backend, descriptions: &[&str]) -> Probe {
        Probe {
            engine: backend.name().into(),
            build: "test".into(),
            devices: descriptions
                .iter()
                .enumerate()
                .map(|(i, desc)| Device {
                    backend: backend.name().into(),
                    kind: "gpu".into(),
                    index: i as u32,
                    name: format!("{}{i}", backend.name()),
                    description: desc.to_string(),
                    pci_bus_id: Some(format!("0000:{:02x}:00.0", i + 1)),
                })
                .collect(),
        }
    }

    async fn both(backend: Backend) -> Result<Probe> {
        Ok(inventory(backend, &["NVIDIA GeForce RTX 3060"]))
    }

    pub async fn test_runtime() -> Runtime {
        Runtime::select(Mode::Auto, None, both).await.unwrap()
    }

    #[test]
    fn dedicated_path_takes_precedence_over_shared_worker() -> Result<()> {
        let cfg: Config = toml::from_str(
            r#"
            engine = "/shared"
            cuda_engine = "/cuda"
            voice_dir = "/voice"
            model = "/model"
        "#,
        )?;
        assert_eq!(cfg.backend, Mode::Auto);
        assert_eq!(Backend::Cuda.engine(&cfg)?, Path::new("/cuda"));
        assert_eq!(Backend::Vulkan.engine(&cfg)?, Path::new("/shared"));
        Ok(())
    }

    #[tokio::test]
    async fn prefers_cuda_and_honors_overrides() -> Result<()> {
        let runtime = test_runtime().await;
        assert_eq!(runtime.backend, Backend::Cuda);
        assert!(runtime.fallback_reason.is_none());
        let explicit = Runtime::select(Mode::Vulkan, None, both).await?;
        assert_eq!(explicit.backend, Backend::Vulkan);
        assert!(explicit.fallback_reason.is_none());
        assert!(
            Runtime::select(Mode::Auto, Some("absent"), both)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_auto_falls_back_and_reports_why() -> Result<()> {
        async fn unavailable(backend: Backend) -> Result<Probe> {
            ensure!(backend != Backend::Cuda, "CUDA runtime missing");
            both(backend).await
        }
        let runtime = Runtime::select(Mode::Auto, Some("rtx 3060"), unavailable).await?;
        assert_eq!(runtime.backend, Backend::Vulkan);
        assert!(
            runtime
                .fallback_reason
                .unwrap()
                .contains("CUDA runtime missing")
        );
        assert!(
            Runtime::select(Mode::Cuda, None, unavailable)
                .await
                .is_err()
        );
        assert!(
            Runtime::select(Mode::Auto, None, async |_| bail!("no hardware"))
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn selects_amd_via_vulkan_and_respects_pci_identity() -> Result<()> {
        async fn mixed(backend: Backend) -> Result<Probe> {
            match backend {
                Backend::Cuda => both(backend).await,
                Backend::Vulkan => Ok(inventory(
                    backend,
                    &["NVIDIA GeForce RTX 3060", "AMD Radeon"],
                )),
            }
        }
        for selector in ["00000000:02:00.0", "Radeon", "Vulkan1"] {
            let runtime = Runtime::select(Mode::Auto, Some(selector), mixed).await?;
            assert_eq!(runtime.backend, Backend::Vulkan);
            assert_eq!(runtime.device.index, 1);
            assert!(runtime.fallback_reason.is_none());
        }
        let amd = Runtime::select(Mode::Auto, None, async |b| {
            Ok(inventory(
                b,
                if b == Backend::Cuda {
                    &[]
                } else {
                    &["AMD Radeon"]
                },
            ))
        })
        .await?;
        assert_eq!(amd.backend, Backend::Vulkan);
        Ok(())
    }

    #[tokio::test]
    async fn ambiguity_is_an_error_even_when_vulkan_has_one_device() {
        let error = Runtime::select(Mode::Auto, Some("RTX"), async |b| match b {
            Backend::Cuda => Ok(inventory(b, &["NVIDIA RTX", "NVIDIA RTX"])),
            Backend::Vulkan => both(b).await,
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("multiple cuda GPUs"));
    }

    #[test]
    fn only_physical_gpus_of_the_requested_backend_are_eligible() {
        let mut gpu = inventory(Backend::Vulkan, &["NVIDIA RTX"])
            .devices
            .pop()
            .unwrap();
        assert!(gpu.usable(Backend::Vulkan));
        assert!(!gpu.usable(Backend::Cuda));
        gpu.kind = "cpu".into();
        assert!(!gpu.usable(Backend::Vulkan));
        gpu.kind = "gpu".into();
        for sw in ["llvmpipe (LLVM)", "lavapipe", "Google SwiftShader"] {
            gpu.description = sw.into();
            assert!(!gpu.usable(Backend::Vulkan));
        }
    }
}
