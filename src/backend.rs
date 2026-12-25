//! Resolve a requested policy to one verified device before loading model weights.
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
    Gpu,
    Cpu,
    Cuda,
    Vulkan,
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Cpu,
    Cuda,
    Vulkan,
}

impl Backend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Cpu => "cpu",
            Self::Cuda => "cuda",
            Self::Vulkan => "vulkan",
        }
    }

    fn engine(self, cfg: &Config) -> Result<&Path> {
        match self {
            // The portable Vulkan distribution ships with CPU support.
            Self::Cpu => cfg
                .engine
                .as_deref()
                .or(cfg.vulkan_engine.as_deref())
                .or(cfg.cuda_engine.as_deref()),
            Self::Cuda => cfg.cuda_engine.as_deref(),
            Self::Vulkan => cfg.vulkan_engine.as_deref(),
        }
        .or(cfg.engine.as_deref())
        .with_context(|| {
            format!(
                "no {} worker configured, run kirika setup or supply --engine during configuration",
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<Memory>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Memory {
    pub total_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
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

    pub fn integrated(&self) -> bool {
        self.kind == "igpu"
    }

    fn usable(&self, backend: Backend, explicit: bool) -> bool {
        if self.backend != backend.name() {
            return false;
        }
        if backend == Backend::Cpu {
            return self.kind == "cpu";
        }
        // An explicit Vulkan selector can address any device exposed by that backend.
        if backend == Backend::Vulkan && explicit {
            return true;
        }
        let desc = self.description.to_ascii_lowercase();
        (self.kind == "gpu" || (backend == Backend::Vulkan && self.integrated()))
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
    Ok(Probe {
        engine,
        build: version.trim().into(),
        devices: inventory.devices,
    })
}

fn choose(
    mut probe: Probe,
    backend: Backend,
    selector: Option<&str>,
    mode: Mode,
) -> Result<Option<Runtime>> {
    let explicit = mode == Mode::Vulkan && selector.is_some();
    probe.devices.retain(|d| d.usable(backend, explicit));
    if let Some(selector) = selector {
        probe.devices.retain(|d| d.matches(selector));
    } else {
        // Keep the previous default on hybrid systems while allowing an integrated GPU alone.
        if backend == Backend::Vulkan && probe.devices.iter().any(|d| d.kind == "gpu") {
            probe.devices.retain(|d| d.kind == "gpu");
        }
        if matches!(mode, Mode::Gpu | Mode::Auto) && probe.devices.iter().any(Device::nvidia) {
            probe.devices.retain(Device::nvidia);
        }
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

impl Mode {
    pub fn effective(self, family: crate::Family, device: Option<&str>) -> Result<Self> {
        if self == Self::Cpu {
            ensure!(device.is_none(), "--backend cpu conflicts with --device");
            ensure!(
                family.spec().supports_cpu,
                "{} does not support CPU inference",
                family.spec().id
            );
        }
        if self == Self::Auto
            && matches!(family, crate::Family::Kokoro | crate::Family::Qwen)
            && device.is_none()
        {
            return Ok(Self::Cpu);
        }
        Ok(self)
    }
}

impl Runtime {
    pub fn command(&self) -> Result<Command> {
        command(&self.engine)
    }

    pub async fn resolve(cfg: &Config) -> Result<Self> {
        let mode = cfg
            .backend
            .effective(cfg.model_family, cfg.device.as_deref())?;
        let runtime = Self::discover(cfg, mode).await?;
        if let Some(reason) = &runtime.fallback_reason {
            eprintln!("Warning: {reason}. Using Vulkan on NVIDIA.");
        }
        let device = &runtime.device;
        eprintln!(
            "Requested {:?}, using {} on {} ({})",
            cfg.backend,
            runtime.backend.name(),
            device.description,
            device.pci_bus_id.as_deref().unwrap_or(&device.name)
        );
        Ok(runtime)
    }

    pub async fn discover(cfg: &Config, mode: Mode) -> Result<Self> {
        Self::select(mode, cfg.device.as_deref(), |b| probe(cfg, b)).await
    }

    async fn select(
        mode: Mode,
        selector: Option<&str>,
        discover: impl AsyncFn(Backend) -> Result<Probe>,
    ) -> Result<Self> {
        let order: &[Backend] = match mode {
            Mode::Cpu => &[Backend::Cpu],
            Mode::Gpu | Mode::Auto => &[Backend::Cuda, Backend::Vulkan],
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
            let Some(mut runtime) = choose(detected, backend, selector, mode)? else {
                issues.push(format!(
                    "{name}: no device matching {}",
                    selector.unwrap_or("any device")
                ));
                continue;
            };
            if backend == Backend::Vulkan && runtime.device.nvidia() && !issues.is_empty() {
                runtime.fallback_reason = Some(issues.join(", "));
            }
            return Ok(runtime);
        }
        bail!(
            "No usable device for {mode:?}. {}. Check worker paths, supported backends and --device.",
            issues.join(", ")
        )
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn policy_keeps_gpu_selection_strict() -> Result<()> {
        use crate::Family::{Higgs, Kokoro};
        assert_eq!(Mode::Auto.effective(Kokoro, None)?, Mode::Cpu);
        assert_eq!(Mode::Auto.effective(Kokoro, Some("gpu1"))?, Mode::Auto);
        assert_eq!(Mode::Auto.effective(Higgs, None)?, Mode::Auto);
        assert_eq!(Mode::Cpu.effective(Higgs, None)?, Mode::Cpu);
        assert!(Mode::Cpu.effective(Kokoro, Some("gpu1")).is_err());
        for mode in [Mode::Gpu, Mode::Cuda, Mode::Vulkan] {
            assert_eq!(mode.effective(Kokoro, None)?, mode);
        }
        Ok(())
    }

    #[tokio::test]
    async fn cpu_and_gpu_discovery_are_disjoint() -> Result<()> {
        let cpu = Runtime::select(Mode::Cpu, None, async |b| {
            assert_eq!(b, Backend::Cpu);
            let mut p = inventory(b, &["CPU"]);
            let device = &mut p.devices[0];
            assert!(!device.usable(b, false));
            device.kind = "cpu".into();
            assert!(device.usable(b, false));
            Ok(p)
        })
        .await?;
        assert_eq!(cpu.backend, Backend::Cpu);
        assert!(
            Runtime::select(Mode::Gpu, None, async |b| {
                assert_ne!(b, Backend::Cpu);
                Ok(inventory(b, &[]))
            })
            .await
            .is_err()
        );
        Ok(())
    }

    fn inventory(backend: Backend, descriptions: &[&str]) -> Probe {
        Probe {
            engine: backend.name().into(),
            build: "test".into(),
            devices: descriptions
                .iter()
                .enumerate()
                .map(|(i, desc)| Device {
                    backend: backend.name().into(),
                    memory: None,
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
            model_family = "higgs"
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
                Backend::Cpu => unreachable!(),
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
    async fn vulkan_can_select_either_gpu_on_a_hybrid_system() -> Result<()> {
        async fn hybrid(backend: Backend) -> Result<Probe> {
            if backend == Backend::Cuda {
                return both(backend).await;
            }
            let mut p = inventory(backend, &["Intel(R) Iris(R) Xe Graphics", "NVIDIA RTX"]);
            p.devices[0].kind = "igpu".into();
            p.devices[0].pci_bus_id = Some("0000:00:02.0".into());
            Ok(p)
        }

        let default = Runtime::select(Mode::Vulkan, None, hybrid).await?;
        assert_eq!(default.device.index, 1);
        for selector in ["Iris", "Vulkan0", "0000:00:02.0"] {
            let selected = Runtime::select(Mode::Vulkan, Some(selector), hybrid).await?;
            assert_eq!(selected.device.index, 0);
        }
        let selected = Runtime::select(Mode::Gpu, Some("Iris"), hybrid).await?;
        assert_eq!(selected.backend, Backend::Vulkan);
        assert_eq!(selected.device.kind, "igpu");
        assert!(
            Runtime::select(Mode::Vulkan, Some("Vulkan"), hybrid)
                .await
                .is_err()
        );
        Ok(())
    }

    #[tokio::test]
    async fn integrated_gpu_alone_is_eligible_for_vulkan_and_gpu_fallback() -> Result<()> {
        for mode in [Mode::Vulkan, Mode::Gpu, Mode::Auto] {
            let runtime = Runtime::select(mode, None, async |backend| {
                ensure!(backend == Backend::Vulkan, "no CUDA worker");
                let mut p = inventory(backend, &["Intel Iris Xe", "CPU"]);
                p.devices[0].kind = "igpu".into();
                p.devices[1].backend = "cpu".into();
                p.devices[1].kind = "cpu".into();
                Ok(p)
            })
            .await?;
            assert_eq!(runtime.backend, Backend::Vulkan);
            assert_eq!(runtime.device.kind, "igpu");
        }
        Ok(())
    }

    #[tokio::test]
    async fn explicitly_named_vulkan_devices_must_belong_to_the_vulkan_backend() -> Result<()> {
        async fn software(backend: Backend) -> Result<Probe> {
            ensure!(backend == Backend::Vulkan, "no CUDA worker");
            let mut p = inventory(backend, &["llvmpipe", "CPU"]);
            p.devices[1].backend = "cpu".into();
            p.devices[1].kind = "cpu".into();
            Ok(p)
        }
        assert!(Runtime::select(Mode::Vulkan, None, software).await.is_err());
        assert!(
            Runtime::select(Mode::Gpu, Some("llvmpipe"), software)
                .await
                .is_err()
        );
        assert!(
            Runtime::select(Mode::Vulkan, Some("CPU"), software)
                .await
                .is_err()
        );
        let selected = Runtime::select(Mode::Vulkan, Some("llvmpipe"), software).await?;
        assert_eq!(selected.device.index, 0);
        Ok(())
    }

    #[tokio::test]
    async fn ambiguity_is_an_error_even_when_vulkan_has_one_device() {
        let error = Runtime::select(Mode::Auto, Some("RTX"), async |b| match b {
            Backend::Cpu => unreachable!(),
            Backend::Cuda => Ok(inventory(b, &["NVIDIA RTX", "NVIDIA RTX"])),
            Backend::Vulkan => both(b).await,
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("multiple cuda GPUs"));
    }

    #[test]
    fn automatic_discovery_only_uses_hardware_on_the_requested_backend() {
        let mut gpu = inventory(Backend::Vulkan, &["NVIDIA RTX"])
            .devices
            .pop()
            .unwrap();
        assert!(gpu.usable(Backend::Vulkan, false));
        assert!(!gpu.usable(Backend::Cuda, false));
        gpu.kind = "cpu".into();
        assert!(!gpu.usable(Backend::Vulkan, false));
        gpu.kind = "gpu".into();
        for sw in ["llvmpipe (LLVM)", "lavapipe", "Google SwiftShader"] {
            gpu.description = sw.into();
            assert!(!gpu.usable(Backend::Vulkan, false));
        }
    }
}
