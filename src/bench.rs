use crate::{
    Config, Worker,
    audio::{self, Clip},
    backend::Runtime,
    playback::{Player, Probe},
};
use anyhow::{Context, Result, ensure};
use clap::Args;
use serde::Serialize;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    sync::oneshot,
    time::timeout,
};

const CASES: [(&str, &str); 3] = [
    ("en", "All twelve tests passed."),
    ("ja", "テストが12件すべて成功しました。"),
    ("mixed", "API のビルドが完了しました。"),
];

#[derive(Args)]
pub struct Options {
    /// Warm trials per prompt in addition to one fresh process per prompt.
    #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=1000))]
    trials: u32,
    /// Measure onset at an isolated PipeWire port. Never plays to speakers.
    #[arg(long)]
    pipewire: bool,
    /// New results directory (defaults to runs/<unix time>).
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Serialize, Debug)]
struct Trial {
    prompt: String,
    trial: u32,
    seed: u32,
    startup_ms: f64,
    first_pcm_ms: f64,
    first_signal_ms: f64,
    pipewire_ms: Option<f64>,
    pipewire_xruns: Option<u64>,
    synthesis_ms: f64,
    audio_ms: f64,
    rtf: f64,
    predicted_stalls: usize,
    predicted_gap_ms: f64,
    chunks: usize,
}

impl Trial {
    fn new(
        prompt: &str,
        trial: u32,
        seed: u32,
        startup_ms: f64,
        clip: &Clip,
        probe: Option<Probe>,
    ) -> Self {
        let (predicted_stalls, predicted_gap_ms) = clip.stalls();
        let audio_ms = clip.seconds() * 1000.;
        let index = audio::onset(&clip.pcm).unwrap();
        let first_signal_ms = clip
            .arrivals
            .iter()
            .find(|(_, bytes)| *bytes > 2 * index)
            .unwrap()
            .0;
        Trial {
            prompt: prompt.into(),
            trial,
            seed,
            startup_ms,
            first_pcm_ms: clip.first_ms,
            first_signal_ms,
            pipewire_ms: probe.as_ref().map(|p| p.onset_ms),
            pipewire_xruns: probe.map(|p| p.xruns),
            synthesis_ms: clip.generation_ms,
            audio_ms,
            rtf: clip.generation_ms / audio_ms,
            predicted_stalls,
            predicted_gap_ms,
            chunks: clip.arrivals.len(),
        }
    }
}

#[derive(Serialize, Debug)]
struct Summary {
    prompt: String,
    warm_trials: usize,
    cold_first_pcm_ms: f64,
    cold_pipewire_ms: Option<f64>,
    first_pcm_p50_ms: f64,
    first_pcm_p95_ms: f64,
    pipewire_p50_ms: Option<f64>,
    pipewire_p95_ms: Option<f64>,
    pipewire_xruns: Option<u64>,
    rtf_p50: f64,
    rtf_p95: f64,
    rtf_max: f64,
    predicted_stalls: usize,
}

fn percentile(values: impl Iterator<Item = f64>, pct: usize) -> Option<f64> {
    let mut sorted: Vec<_> = values.collect();
    sorted.sort_by(f64::total_cmp);
    if sorted.is_empty() {
        return None;
    }
    Some(sorted[(sorted.len() * pct).div_ceil(100) - 1])
}

fn summarize(rows: &[Trial]) -> Summary {
    let cold = &rows[0];
    let warm = &rows[1..];
    let p = |f: fn(&Trial) -> f64, pct| percentile(warm.iter().map(f), pct).unwrap();
    let pipe = |pct| percentile(warm.iter().filter_map(|t| t.pipewire_ms), pct);
    Summary {
        prompt: cold.prompt.clone(),
        warm_trials: warm.len(),
        cold_first_pcm_ms: cold.startup_ms + cold.first_pcm_ms,
        cold_pipewire_ms: cold.pipewire_ms.map(|x| x + cold.startup_ms),
        first_pcm_p50_ms: p(|t| t.first_pcm_ms, 50),
        first_pcm_p95_ms: p(|t| t.first_pcm_ms, 95),
        pipewire_p50_ms: pipe(50),
        pipewire_p95_ms: pipe(95),
        pipewire_xruns: warm.iter().map(|t| t.pipewire_xruns).sum(),
        rtf_p50: p(|t| t.rtf, 50),
        rtf_p95: p(|t| t.rtf, 95),
        rtf_max: p(|t| t.rtf, 100),
        predicted_stalls: warm.iter().map(|t| t.predicted_stalls).sum(),
    }
}

#[derive(Debug, Serialize)]
struct Gpu {
    name: String,
    driver: String,
    initial_mib: u32,
    peak_mib: u32,
    max_util_percent: u32,
    samples: u32,
}

// Monitor the whole board, including desktop activity. Samples are not process counters.
async fn monitor(
    output: PathBuf,
    pci_id: String,
    ready: oneshot::Sender<()>,
    mut stop: oneshot::Receiver<()>,
) -> Result<Gpu> {
    let mut proc = crate::process::child("stdbuf")
        .args([
            "-oL",
            "nvidia-smi",
            &format!("--id={pci_id}"),
            "--query-gpu=name,driver_version,memory.used,utilization.gpu",
            "--format=csv,noheader,nounits",
            "--loop-ms=100",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .context("start nvidia-smi")?;
    let mut lines = BufReader::new(proc.stdout.take().unwrap()).lines();
    let mut file = fs::File::create_new(output)?;
    writeln!(file, "elapsed_ms,used_mib,util_percent")?;
    let mut gpu = None;
    let mut ready = Some(ready);
    let start = Instant::now();
    loop {
        let line = tokio::select! {
            _ = &mut stop => break,
            line = lines.next_line() => line?.context("nvidia-smi exited early")?,
        };
        let parts: Vec<_> = line.split(',').map(str::trim).collect();
        ensure!(parts.len() == 4, "unexpected nvidia-smi output: {line}");
        let used: u32 = parts[2].parse()?;
        let util: u32 = parts[3].parse()?;
        let gpu = gpu.get_or_insert_with(|| Gpu {
            name: parts[0].into(),
            driver: parts[1].into(),
            initial_mib: used,
            peak_mib: used,
            max_util_percent: util,
            samples: 0,
        });
        gpu.peak_mib = gpu.peak_mib.max(used);
        gpu.max_util_percent = gpu.max_util_percent.max(util);
        gpu.samples += 1;
        writeln!(file, "{},{used},{util}", start.elapsed().as_millis())?;
        if let Some(ready) = ready.take() {
            let _ = ready.send(());
        }
    }
    proc.kill().await?;
    gpu.context("no GPU data")
}

struct Monitor {
    stop: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<Result<Gpu>>,
}

impl Monitor {
    async fn start(runtime: &Runtime, path: PathBuf) -> Result<Self> {
        ensure!(
            runtime.device.nvidia(),
            "only NVIDIA telemetry is supported"
        );
        let id = runtime
            .device
            .pci_bus_id
            .clone()
            .context("missing PCI address")?;
        let (started, ready) = oneshot::channel();
        let (stop, finished) = oneshot::channel();
        let task = tokio::spawn(monitor(path, id, started, finished));
        match timeout(Duration::from_secs(10), ready).await {
            Ok(Ok(())) => Ok(Self { stop, task }),
            Ok(Err(_)) => {
                task.await??;
                anyhow::bail!("missing GPU baseline")
            }
            Err(_) => {
                task.abort();
                anyhow::bail!("GPU telemetry timed out")
            }
        }
    }

    async fn finish(self) -> Result<Gpu> {
        let _ = self.stop.send(());
        self.task.await?
    }
}

fn telemetry<T>(result: Result<T>) -> Option<T> {
    result
        .map_err(|e| eprintln!("Warning: GPU counters unavailable ({e:#})."))
        .ok()
}

pub async fn run(cfg: &Config, runtime: &Runtime, opts: Options) -> Result<()> {
    let voices = crate::voices::Library::configured(cfg, false)?;
    let prompts = match cfg.model_family {
        crate::Family::Kokoro => vec![crate::voices::sample(&voices.default_voice)?],
        crate::Family::Higgs | crate::Family::Qwen => CASES.to_vec(),
    };
    let dir = opts.out.unwrap_or_else(|| {
        crate::paths::home()
            .cloned()
            .unwrap_or_default()
            .join("runs")
            .join(
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_secs()
                    .to_string(),
            )
    });
    if let Some(parent) = dir.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(&dir).with_context(|| format!("create new directory {}", dir.display()))?;
    eprintln!("Saving measurements in {}", dir.display());
    let monitor = if runtime.backend == crate::backend::Backend::Cpu {
        None
    } else {
        telemetry(Monitor::start(runtime, dir.join("gpu.csv")).await)
    };
    let mut peak_rss_kib = None;
    let mut results = Vec::new();
    let mut raw = fs::File::create_new(dir.join("trials.jsonl"))?;
    for &(lang, text) in &prompts {
        let mut trials = Vec::new();
        let start = Instant::now();
        let worker = Worker::start(cfg, runtime, Some(&voices)).await?;
        let startup = start.elapsed().as_secs_f64() * 1000.;
        for i in 0..=opts.trials {
            let seed = 42 + i;
            let mut player = opts.pipewire.then(|| Player::new(Some(Instant::now())));
            let clip = worker
                .synthesize(
                    text,
                    None,
                    (lang != "mixed").then_some(lang),
                    seed,
                    |bytes| {
                        if let Some(p) = &mut player {
                            p.push(bytes)?;
                        }
                        Ok(())
                    },
                )
                .await
                .with_context(|| format!("{lang} trial {i}"))?;
            let pipewire = match player {
                Some(p) => p.finish().await?,
                None => None,
            };
            let row = Trial::new(
                lang,
                i,
                seed,
                if i == 0 { startup } else { 0. },
                &clip,
                pipewire,
            );
            writeln!(raw, "{}", serde_json::to_string(&row)?)?;
            if i == 0 || i == 1 {
                let phase = if i == 0 { "cold" } else { "warm" };
                clip.save(&dir.join(format!("{lang}-{phase}.wav")))?;
            }
            eprintln!(
                "{lang} {i:02}  PCM {:6.0}ms  port {:>7}  RTF {:.3}  {:.2}s  gaps {}",
                row.first_pcm_ms,
                row.pipewire_ms
                    .map(|ms| format!("{ms:.0}ms"))
                    .unwrap_or_default(),
                row.rtf,
                clip.seconds(),
                row.predicted_stalls
            );
            trials.push(row);
        }
        peak_rss_kib = peak_rss_kib.max(worker.peak_rss_kib());
        worker.stop().await?;
        results.push(summarize(&trials));
    }
    let gpu = match monitor {
        Some(monitor) => telemetry(monitor.finish().await),
        None => None,
    };
    let activity = gpu.as_ref().map(|gpu| {
        gpu.peak_mib
            > gpu.initial_mib
                + if cfg.model_family == crate::Family::Kokoro {
                    32
                } else {
                    1024
                }
            && gpu.max_util_percent > 0
    });
    let summary = serde_json::json!({
        "gpu": gpu, "gpu_activity_confirmed":activity, "backend": runtime.backend,
        "requested_backend":cfg.backend, "device":runtime.device, "worker_build":runtime.build,
        "fallback_reason":runtime.fallback_reason, "prompts": prompts, "model_family":cfg.model_family, "peak_rss_kib":peak_rss_kib, "default_voice":voices.default_voice, "results": results,
        "model_file": cfg.model.file_name().and_then(|s| s.to_str()),
        "sample_rate": audio::RATE, "prebuffer_ms": audio::PREBUFFER_MS, "threshold": audio::THRESHOLD
    });
    let json = serde_json::to_string_pretty(&summary)?;
    fs::write(dir.join("summary.json"), &json)?;
    println!("{json}");
    ensure!(activity != Some(false), "GPU activity not confirmed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn missing_pci_id_disables_monitor_without_using_index_zero() {
        let mut runtime = crate::backend::tests::test_runtime().await;
        runtime.device.pci_bus_id = None;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gpu.csv");
        assert!(telemetry(Monitor::start(&runtime, path.clone()).await).is_none());
        assert!(!path.exists());
    }

    #[test]
    fn nearest_rank() {
        assert_eq!(percentile((1..=30).rev().map(f64::from), 95), Some(29.));
        assert_eq!(percentile(std::iter::empty(), 50), None);
    }

    #[test]
    fn report_excludes_cold_start_from_warm_latency() -> Result<()> {
        let mut clip = Clip::default();
        clip.push(&vec![2; 4800], 20.)?;
        clip.generation_ms = 50.;
        let cold = Trial::new(
            "ja",
            0,
            42,
            1500.,
            &clip,
            Some(Probe {
                onset_ms: 500.,
                xruns: 1,
                recording: vec![],
            }),
        );
        let warm = Trial::new(
            "ja",
            1,
            43,
            0.,
            &clip,
            Some(Probe {
                onset_ms: 110.,
                xruns: 0,
                recording: vec![],
            }),
        );
        let summary = summarize(&[cold, warm]);
        assert_eq!(summary.cold_first_pcm_ms, 1520.);
        assert_eq!(summary.cold_pipewire_ms, Some(2000.));
        assert_eq!(summary.pipewire_p95_ms, Some(110.));
        assert_eq!(summary.pipewire_xruns, Some(0));
        assert_eq!(summary.rtf_p50, 0.5);
        Ok(())
    }
}
