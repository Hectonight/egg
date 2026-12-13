mod summary;

use std::env;
use std::fs::{self, File};
use std::hint::black_box;
use std::num::{NonZeroU64, NonZeroUsize};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand, ValueEnum};
use egg::{ClassCleanupMode, StopReason};
use egg_benchmarks::{
    DEFAULT_CHUNK_SIZE, Scheduler, make_runner,
    workloads::{COMPARISON_SIZES, EggRunner, WORKLOADS, Workload},
};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SWEEP: [usize; 4] = [128, 256, 512, 1024];

#[derive(Debug, Parser)]
#[command(about = "Paired comparisons and CPU profiles for egg's scheduler suite")]
struct Cli {
    #[command(subcommand)]
    command: Mode,
}

#[derive(Debug, Subcommand)]
enum Mode {
    Compare(CompareArgs),
    Profile(ProfileArgs),
    #[command(hide = true)]
    Worker {
        output: PathBuf,
        pass: usize,
    },
}

#[derive(Debug, Args)]
struct CompareArgs {
    /// Print the selected case IDs and exit.
    #[arg(long)]
    list: bool,
    /// Select an exact workload/size ID. Repeat to select several.
    #[arg(long)]
    case: Vec<String>,
    /// Include the smaller historical cases alongside the default sizes.
    #[arg(long, conflicts_with = "case")]
    all_sizes: bool,
    /// Set the chunk size (default: BENCH_CHUNK_SIZE or 512).
    #[arg(long, conflicts_with_all = ["sweep_chunks", "aa"])]
    chunk_size: Option<NonZeroUsize>,
    /// Compare chunks of 128, 256, 512, and 1024 in each round.
    #[arg(long, conflicts_with = "aa")]
    sweep_chunks: bool,
    /// Compare two identical serial configurations.
    #[arg(long)]
    aa: bool,
    /// Compare class cleanup modes using the serial rewrite scheduler.
    #[arg(long, conflicts_with_all = ["aa", "chunk_size", "sweep_chunks"])]
    rebuild_cleanup: bool,
    /// Compare original and direct locked rebuild using the serial rewrite scheduler.
    #[arg(long, conflicts_with_all = ["rebuild_cleanup", "aa", "chunk_size", "sweep_chunks"])]
    direct_rebuild: bool,
    /// Number of fresh processes to run.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..=3), conflicts_with = "smoke")]
    processes: u8,
    /// Validate with one process and one measured order cycle.
    #[arg(long)]
    smoke: bool,
    /// Write into a new directory at this path.
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum ProfileScheduler {
    Serial,
    RayonByRule,
    RayonWithinRule,
}

#[derive(Debug, Args)]
struct ProfileArgs {
    #[arg(long)]
    case: String,
    #[arg(long, value_enum)]
    scheduler: ProfileScheduler,
    #[arg(long)]
    chunk_size: Option<NonZeroUsize>,
    #[arg(long, default_value = "15")]
    seconds: NonZeroU64,
    /// Run the warmed workload without in-process sampling for an external tool.
    #[arg(long)]
    external: bool,
    #[arg(long)]
    output: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Settings {
    cases: Vec<String>,
    chunk_sizes: Vec<NonZeroUsize>,
    aa: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    rebuild_cleanup: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    direct_rebuild: bool,
    warmup_rounds: usize,
    measured_rounds: usize,
    processes: usize,
}

#[derive(Debug, Deserialize, Serialize)]
struct Manifest {
    status: String,
    egg_revision: String,
    egg_dirty: bool,
    rustc: String,
    cargo: String,
    cpu_affinity: String,
    rayon_workers: usize,
    settings: Settings,
    completed_cases: Vec<CompletedCase>,
}

#[derive(Debug, Deserialize, Serialize)]
struct CompletedCase {
    pass: usize,
    pid: u32,
    case: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Trial {
    pass: usize,
    case: String,
    round: usize,
    position: usize,
    scheduler: String,
    chunk_size: Option<NonZeroUsize>,
    iterations: usize,
    setup_ns: u64,
    search_ns: u64,
    apply_ns: u64,
    rebuild_ns: u64,
    other_run_ns: i64,
    run_ns: u64,
    drop_ns: u64,
    stop_reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    process_unions_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rebuild_classes_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    propagation_prepare_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    propagation_worklist_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    propagation_restore_ns: Option<u64>,
}

#[derive(Clone, Debug)]
struct Variant {
    label: String,
    scheduler: Scheduler,
    rebuild: Option<RebuildVariant>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RebuildVariant {
    Original,
    Cleanup(ClassCleanupMode),
    Direct(NonZeroUsize),
}

impl Variant {
    fn new(label: impl Into<String>, scheduler: Scheduler) -> Self {
        Self {
            label: label.into(),
            scheduler,
            rebuild: None,
        }
    }

    fn for_rebuild(label: &str, mode: RebuildVariant) -> Self {
        Self {
            rebuild: Some(mode),
            ..Self::new(label, Scheduler::Serial)
        }
    }

    fn runner(&self, workload: &Workload) -> EggRunner {
        let mut runner = make_runner(workload, self.scheduler);
        runner.egraph = match self.rebuild {
            Some(RebuildVariant::Cleanup(mode)) => runner.egraph.with_class_cleanup_mode(mode),
            Some(RebuildVariant::Direct(workers)) => {
                runner.egraph.with_direct_rebuild_worker_limit(workers)
            }
            _ => runner.egraph,
        };
        runner
    }

    fn chunked(chunk_size: NonZeroUsize) -> Self {
        Self::new(
            format!("rayon_within_rule_chunk_{chunk_size}"),
            Scheduler::RayonWithinRule(chunk_size),
        )
    }

    fn chunk_size(&self) -> Option<NonZeroUsize> {
        match self.scheduler {
            Scheduler::RayonWithinRule(size) => Some(size),
            _ => None,
        }
    }
}

impl Settings {
    fn compare_rebuild(&self) -> bool {
        self.rebuild_cleanup || self.direct_rebuild
    }

    fn variants(&self) -> Vec<Variant> {
        if self.direct_rebuild {
            return vec![
                Variant::for_rebuild("original", RebuildVariant::Original),
                Variant::for_rebuild(
                    "direct_one_worker",
                    RebuildVariant::Direct(NonZeroUsize::MIN),
                ),
                Variant::for_rebuild("direct_parallel", RebuildVariant::Direct(NonZeroUsize::MAX)),
            ];
        }
        if self.rebuild_cleanup {
            return vec![
                Variant::for_rebuild("original", RebuildVariant::Original),
                Variant::for_rebuild(
                    "chunked_serial",
                    RebuildVariant::Cleanup(ClassCleanupMode::ChunkedSerial),
                ),
                Variant::for_rebuild(
                    "chunked_parallel",
                    RebuildVariant::Cleanup(ClassCleanupMode::ChunkedParallel),
                ),
            ];
        }
        if self.aa {
            return vec![
                Variant::new("serial_a", Scheduler::Serial),
                Variant::new("serial_b", Scheduler::Serial),
            ];
        }
        let mut variants = vec![
            Variant::new("serial", Scheduler::Serial),
            Variant::new("rayon_by_rule", Scheduler::RayonByRule),
        ];
        variants.extend(self.chunk_sizes.iter().copied().map(Variant::chunked));
        variants
    }
}

fn project_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap()
}

fn chunk_size(override_size: Option<NonZeroUsize>) -> Result<NonZeroUsize> {
    if let Some(size) = override_size {
        return Ok(size);
    }
    match env::var("BENCH_CHUNK_SIZE") {
        Ok(value) => value
            .parse()
            .map_err(|_| "BENCH_CHUNK_SIZE must be a positive integer".into()),
        Err(env::VarError::NotPresent) => Ok(DEFAULT_CHUNK_SIZE),
        Err(error) => Err(error.into()),
    }
}

fn case_ids(all_sizes: bool) -> Vec<String> {
    let mut cases: Vec<_> = WORKLOADS
        .iter()
        .flat_map(|spec| {
            spec.comparison_sizes()
                .filter(move |size| all_sizes || COMPARISON_SIZES.contains(size))
                .map(move |size| (size, spec.name))
        })
        .collect();
    cases.sort_by_key(|&(size, _)| size);
    cases
        .into_iter()
        .map(|(size, name)| format!("{name}/{size}"))
        .collect()
}

fn load_case(id: &str) -> Result<Workload> {
    let (name, size) = id.split_once('/').ok_or("expected a workload/size ID")?;
    let size = size.parse()?;
    let spec = WORKLOADS
        .iter()
        .find(|spec| {
            spec.name == name && spec.comparison_sizes().any(|candidate| candidate == size)
        })
        .ok_or_else(|| format!("unknown case {id}, see compare --list --all-sizes"))?;
    Ok((spec.build)(size))
}

fn shell_output(program: &str, args: &[&str], cwd: &Path) -> Result<String> {
    let output = Command::new(program).args(args).current_dir(cwd).output()?;
    if !output.status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn cpu_affinity() -> String {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                line.strip_prefix("Cpus_allowed_list:")
                    .map(|cpus| cpus.trim().to_owned())
            })
        })
        .unwrap_or_else(|| "unavailable".to_owned())
}

fn output_dir(request: Option<PathBuf>, suffix: &str) -> Result<PathBuf> {
    let path = match request {
        Some(path) => path,
        None => {
            let time = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
            project_dir()
                .join("benchmark-results")
                .join(format!("{time}-{suffix}-{}", std::process::id()))
        }
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(&path)
        .map_err(|error| format!("could not create {}: {error}", path.display()))?;
    Ok(path.canonicalize()?)
}

fn write_manifest(output: &Path, manifest: &Manifest) -> Result<()> {
    let staging = output.join("manifest.json.tmp");
    serde_json::to_writer_pretty(File::create(&staging)?, manifest)?;
    fs::rename(staging, output.join("manifest.json"))?;
    Ok(())
}

fn read_manifest(output: &Path) -> Result<Manifest> {
    Ok(serde_json::from_reader(File::open(
        output.join("manifest.json"),
    )?)?)
}

fn compare(args: CompareArgs) -> Result<()> {
    let cases = if args.case.is_empty() {
        case_ids(args.all_sizes)
    } else {
        let all_cases = case_ids(true);
        let mut selected = Vec::new();
        for id in args.case {
            if !all_cases.contains(&id) {
                return Err(format!("unknown case {id}, see compare --list --all-sizes").into());
            }
            if !selected.contains(&id) {
                selected.push(id);
            }
        }
        selected
    };
    if args.list {
        for id in cases {
            println!("{id}");
        }
        return Ok(());
    }
    let rebuild_comparison = args.rebuild_cleanup || args.direct_rebuild;
    let chunk_sizes = if args.aa || rebuild_comparison {
        Vec::new()
    } else if args.sweep_chunks {
        SWEEP
            .iter()
            .map(|&size| NonZeroUsize::new(size).unwrap())
            .collect()
    } else {
        vec![chunk_size(args.chunk_size)?]
    };
    let cycle = if args.aa {
        2
    } else if rebuild_comparison {
        6
    } else {
        2 * (2 + chunk_sizes.len())
    };
    let settings = Settings {
        cases,
        chunk_sizes,
        aa: args.aa,
        rebuild_cleanup: args.rebuild_cleanup,
        direct_rebuild: args.direct_rebuild,
        warmup_rounds: if args.smoke { 0 } else { 12 },
        measured_rounds: if args.smoke { cycle } else { 60 },
        processes: args.processes.into(),
    };
    let egg = project_dir().join("egg");
    // Read the pool size without starting a pool in the supervising process.
    let rayon_workers = env::var("RAYON_NUM_THREADS")
        .ok()
        .map(|value| value.parse::<NonZeroUsize>())
        .transpose()?
        .map_or(4, NonZeroUsize::get);
    let manifest = Manifest {
        status: "incomplete".to_owned(),
        egg_revision: shell_output("git", &["rev-parse", "HEAD"], &egg)?,
        egg_dirty: !shell_output("git", &["status", "--porcelain"], &egg)?.is_empty(),
        rustc: shell_output(
            "rustc",
            &["--version", "--verbose"],
            &project_dir().join("egg-benchmarks"),
        )?,
        cargo: shell_output(
            "cargo",
            &["--version"],
            &project_dir().join("egg-benchmarks"),
        )?,
        cpu_affinity: cpu_affinity(),
        rayon_workers,
        settings,
        completed_cases: Vec::new(),
    };
    let output = output_dir(
        args.output,
        if args.direct_rebuild {
            "direct-rebuild-compare"
        } else if args.rebuild_cleanup {
            "rebuild-cleanup-compare"
        } else {
            "scheduler-compare"
        },
    )?;
    write_manifest(&output, &manifest)?;
    println!("Results: {}", output.display());
    for pass in 1..=manifest.settings.processes {
        let status = Command::new(env::current_exe()?)
            .arg("worker")
            .arg(&output)
            .arg(pass.to_string())
            .env("RAYON_NUM_THREADS", rayon_workers.to_string())
            .status()?;
        if !status.success() {
            return Err(format!(
                "process {pass} exited with {status}; partial results: {}",
                output.display()
            )
            .into());
        }
    }
    let mut manifest = read_manifest(&output)?;
    summary::write(&output, &manifest.settings)?;
    manifest.status = "complete".to_owned();
    write_manifest(&output, &manifest)?;
    println!("Summary: {}", output.join("summary.csv").display());
    Ok(())
}

fn workload_order(settings: &Settings, pass: usize) -> Vec<String> {
    let mut cases = settings.cases.clone();
    match pass {
        2 => cases.reverse(),
        3 => {
            let half = cases.len() / 2;
            cases.rotate_left(half);
        }
        _ => {}
    }
    cases
}

fn variant_order(count: usize, round: usize) -> impl Iterator<Item = usize> {
    let offset = round % count;
    let reverse = count > 2 && (round / count) % 2 != 0;
    (0..count).map(move |position| {
        let index = if reverse {
            count - 1 - position
        } else {
            position
        };
        (index + offset) % count
    })
}

fn worker(output: &Path, pass: usize) -> Result<()> {
    let mut manifest = read_manifest(output)?;
    if !(1..=manifest.settings.processes).contains(&pass) {
        return Err("invalid process number".into());
    }
    if rayon::current_num_threads() != manifest.rayon_workers
        || cpu_affinity() != manifest.cpu_affinity
    {
        return Err("worker count or CPU affinity differs from the manifest".into());
    }

    let variants = manifest.settings.variants();
    let mut raw = csv::Writer::from_writer(
        File::options()
            .write(true)
            .create_new(true)
            .open(output.join(format!("trials-{pass}.csv")))?,
    );
    for case in workload_order(&manifest.settings, pass) {
        let workload = load_case(&case)?;
        let mut reference = None;
        workload.check_input();
        for variant in &variants {
            let runner = variant.runner(&workload).run(&workload.rules);
            workload.check_result(&runner);
            let counts = (
                (!manifest.settings.direct_rebuild).then_some(runner.iterations.len()),
                runner.egraph.total_number_of_nodes(),
                runner.egraph.number_of_classes(),
            );
            assert_eq!(
                *reference.get_or_insert(counts),
                counts,
                "{case}/{}",
                variant.label
            );
        }
        for round in 0..manifest.settings.warmup_rounds {
            for index in variant_order(variants.len(), round + pass - 1) {
                run_checked(&workload, &variants[index])?;
            }
        }
        let mut rows = Vec::with_capacity(variants.len());
        for round in 0..manifest.settings.measured_rounds {
            // Delay CSV I/O until all variants in the round have been timed.
            for (position, index) in variant_order(variants.len(), round + pass - 1).enumerate() {
                let trial = time_trial(
                    &workload,
                    &variants[index],
                    &case,
                    pass,
                    round,
                    position,
                    manifest.settings.direct_rebuild,
                );
                let failed = trial.stop_reason != "Saturated";
                rows.push(trial);
                if failed {
                    for row in rows.drain(..) {
                        raw.serialize(row)?;
                    }
                    raw.flush()?;
                    return Err(format!(
                        "{case}/{} stopped before saturation (see trial CSV)",
                        variants[index].label
                    )
                    .into());
                }
            }
            for row in rows.drain(..) {
                raw.serialize(row)?;
            }
            raw.flush()?;
        }
        eprintln!(
            "Process {pass}/{}: {case} ({} measured rounds)",
            manifest.settings.processes, manifest.settings.measured_rounds
        );
        manifest.completed_cases.push(CompletedCase {
            pass,
            pid: std::process::id(),
            case,
        });
        write_manifest(output, &manifest)?;
    }
    Ok(())
}

fn run_checked(workload: &Workload, variant: &Variant) -> Result<()> {
    let runner = variant.runner(workload).run(&workload.rules);
    if !matches!(runner.stop_reason, Some(StopReason::Saturated)) {
        return Err(format!(
            "{} stopped before saturation: {:?}",
            variant.label, runner.stop_reason
        )
        .into());
    }
    drop(black_box(runner));
    Ok(())
}

fn nanos_since(start: Instant) -> u64 {
    start.elapsed().as_nanos().try_into().unwrap()
}

fn time_trial(
    workload: &Workload,
    variant: &Variant,
    case: &str,
    pass: usize,
    round: usize,
    position: usize,
    direct_comparison: bool,
) -> Trial {
    let start = Instant::now();
    let mut runner = variant.runner(workload);
    if variant.rebuild.is_some() {
        runner = runner.with_hook(|runner| {
            // Start measuring after Runner's initial rebuild.
            if runner.iterations.is_empty() {
                runner.egraph.enable_rebuild_phase_timing();
            }
            Ok(())
        });
    }
    let setup_ns = nanos_since(start);

    let start = Instant::now();
    let runner = runner.run(black_box(&workload.rules));
    let run_ns = nanos_since(start);

    let mut seconds = [0.0; 3];
    for iteration in &runner.iterations {
        seconds[0] += iteration.search_time;
        seconds[1] += iteration.apply_time;
        seconds[2] += iteration.rebuild_time;
    }
    let [search_ns, apply_ns, rebuild_ns] = seconds.map(|value| (value * 1e9).round() as u64);
    let iterations = runner.iterations.len();
    let phase_times = runner.egraph.rebuild_phase_times().unwrap_or_default();
    let process_unions_ns = variant
        .rebuild
        .map(|_| phase_times.process_unions.as_nanos().try_into().unwrap());
    let rebuild_classes_ns = variant
        .rebuild
        .map(|_| phase_times.rebuild_classes.as_nanos().try_into().unwrap());
    let [
        propagation_prepare_ns,
        propagation_worklist_ns,
        propagation_restore_ns,
    ] = if direct_comparison {
        let worklist = if variant.rebuild == Some(RebuildVariant::Original) {
            phase_times.process_unions
        } else {
            phase_times.direct_worklist
        };
        [
            phase_times.direct_prepare,
            worklist,
            phase_times.direct_restore,
        ]
        .map(|time| Some(time.as_nanos().try_into().unwrap()))
    } else {
        [None; 3]
    };
    let stop_reason = match &runner.stop_reason {
        Some(StopReason::Saturated) => "Saturated".to_owned(),
        reason => format!("{reason:?}"),
    };

    let start = Instant::now();
    drop(black_box(runner));
    let drop_ns = nanos_since(start);
    Trial {
        pass,
        case: case.to_owned(),
        round: round + 1,
        position: position + 1,
        scheduler: variant.label.clone(),
        chunk_size: variant.chunk_size(),
        iterations,
        setup_ns,
        search_ns,
        apply_ns,
        rebuild_ns,
        other_run_ns: run_ns as i64 - search_ns as i64 - apply_ns as i64 - rebuild_ns as i64,
        run_ns,
        drop_ns,
        stop_reason,
        process_unions_ns,
        rebuild_classes_ns,
        propagation_prepare_ns,
        propagation_worklist_ns,
        propagation_restore_ns,
    }
}

fn profile(args: ProfileArgs) -> Result<()> {
    if args.external && args.output.is_some() {
        return Err(
            "--external writes no in-process output; pass the output path to the external profiler"
                .into(),
        );
    }
    let variant = match args.scheduler {
        ProfileScheduler::Serial => Variant::new("serial", Scheduler::Serial),
        ProfileScheduler::RayonByRule => Variant::new("rayon_by_rule", Scheduler::RayonByRule),
        ProfileScheduler::RayonWithinRule => Variant::chunked(chunk_size(args.chunk_size)?),
    };
    if args.chunk_size.is_some() && variant.chunk_size().is_none() {
        return Err("--chunk-size requires --scheduler rayon-within-rule".into());
    }
    let workload = load_case(&args.case)?;
    rayon::current_num_threads();
    workload.check_input();
    workload.check_result(&make_runner(&workload, variant.scheduler).run(&workload.rules));
    for _ in 0..12 {
        run_checked(&workload, &variant)?;
    }
    let duration = Duration::from_secs(args.seconds.get());
    if args.external {
        return profile_loop(&workload, &variant, duration);
    }
    sample_profile(args.output, &args.case, &workload, &variant, duration)
}

fn profile_loop(workload: &Workload, variant: &Variant, duration: Duration) -> Result<()> {
    let start = Instant::now();
    while start.elapsed() < duration {
        run_checked(workload, variant)?;
    }
    Ok(())
}

#[cfg(feature = "cpu-profile")]
fn sample_profile(
    path: Option<PathBuf>,
    case: &str,
    workload: &Workload,
    variant: &Variant,
    duration: Duration,
) -> Result<()> {
    let output = output_dir(path, "scheduler-profile")?;
    let metadata = serde_json::json!({
        "case": case,
        "scheduler": variant.label,
        "chunk_size": variant.chunk_size(),
        "cpu_affinity": cpu_affinity(),
        "rayon_workers": rayon::current_num_threads(),
        "seconds": duration.as_secs(),
    });
    serde_json::to_writer_pretty(File::create(output.join("profile.json"))?, &metadata)?;
    eprintln!(
        "Profiling {case}/{} for {}s",
        variant.label,
        duration.as_secs()
    );
    let guard = pprof::ProfilerGuardBuilder::default()
        .frequency(199)
        .build()?;
    profile_loop(workload, variant, duration)?;
    let report = guard.report().build()?;
    drop(guard);
    let flamegraph = output.join("flamegraph.svg");
    report.flamegraph(File::create(&flamegraph)?)?;
    println!("Profile: {}", flamegraph.display());
    Ok(())
}

#[cfg(not(feature = "cpu-profile"))]
fn sample_profile(
    _: Option<PathBuf>,
    _: &str,
    _: &Workload,
    _: &Variant,
    _: Duration,
) -> Result<()> {
    Err("build with the cpu-profile feature or use --external".into())
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Mode::Compare(args) => compare(args),
        Mode::Profile(args) => profile(args),
        Mode::Worker { output, pass } => worker(&output, pass),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_cleanup_comparison_uses_three_serial_search_variants() {
        let cli = Cli::try_parse_from(["bench", "compare", "--rebuild-cleanup", "--list"]).unwrap();
        assert!(matches!(cli.command, Mode::Compare(args) if args.rebuild_cleanup && args.list));
        assert!(
            Cli::try_parse_from(["bench", "compare", "--rebuild-cleanup", "--sweep-chunks"])
                .is_err()
        );
        let settings = Settings {
            cases: case_ids(false),
            chunk_sizes: Vec::new(),
            aa: false,
            rebuild_cleanup: true,
            direct_rebuild: false,
            warmup_rounds: 12,
            measured_rounds: 60,
            processes: 1,
        };
        let variants = settings.variants();
        assert!(
            variants
                .iter()
                .all(|v| matches!(v.scheduler, Scheduler::Serial))
        );
        assert_eq!(
            variants
                .iter()
                .map(|v| v.rebuild.unwrap())
                .collect::<Vec<_>>(),
            [
                RebuildVariant::Original,
                RebuildVariant::Cleanup(ClassCleanupMode::ChunkedSerial),
                RebuildVariant::Cleanup(ClassCleanupMode::ChunkedParallel)
            ]
        );
    }

    #[test]
    fn direct_rebuild_uses_the_paired_workload_harness() {
        assert!(Cli::try_parse_from(["bench", "compare", "--direct-rebuild", "--list"]).is_ok());
        assert!(
            Cli::try_parse_from(["bench", "compare", "--direct-rebuild", "--rebuild-cleanup"])
                .is_err()
        );
        let case = "congruence/1024";
        let settings = Settings {
            cases: vec![case.to_owned()],
            chunk_sizes: Vec::new(),
            aa: false,
            rebuild_cleanup: false,
            direct_rebuild: true,
            warmup_rounds: 0,
            measured_rounds: 6,
            processes: 1,
        };
        let variants = settings.variants();
        assert_eq!(
            variants
                .iter()
                .map(|mode| mode.label.as_str())
                .collect::<Vec<_>>(),
            ["original", "direct_one_worker", "direct_parallel"]
        );
        assert_eq!(
            variants[1].rebuild,
            Some(RebuildVariant::Direct(NonZeroUsize::MIN))
        );
        assert_eq!(
            variants[2].rebuild,
            Some(RebuildVariant::Direct(NonZeroUsize::MAX))
        );
        let workload = load_case(case).unwrap();
        rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap()
            .install(|| {
                workload.check_input();
                for variant in variants {
                    assert!(matches!(variant.scheduler, Scheduler::Serial));
                    let mut runner = variant.runner(&workload);
                    runner.egraph.enable_rebuild_phase_timing();
                    let runner = runner.run(&workload.rules);
                    workload.check_result(&runner);
                    let phases = runner.egraph.rebuild_phase_times().unwrap();
                    let direct_total =
                        phases.direct_prepare + phases.direct_worklist + phases.direct_restore;
                    if matches!(variant.rebuild, Some(RebuildVariant::Direct(_))) {
                        assert!(phases.direct_prepare.is_zero());
                        assert!(!phases.direct_worklist.is_zero());
                        assert!(phases.direct_restore.is_zero());
                        assert!(direct_total <= phases.process_unions);
                    } else {
                        assert!(direct_total.is_zero());
                    }
                }
            });
    }

    #[test]
    fn fresh_process_repeats_are_opt_in() {
        let processes = |args: &[&str]| match Cli::try_parse_from(args).unwrap().command {
            Mode::Compare(args) => args.processes,
            _ => unreachable!(),
        };
        assert_eq!(processes(&["bench", "compare"]), 1);
        assert_eq!(processes(&["bench", "compare", "--processes", "3"]), 3);
        assert_eq!(processes(&["bench", "compare", "--smoke"]), 1);
        assert!(Cli::try_parse_from(["bench", "compare", "--processes", "0"]).is_err());
        assert!(Cli::try_parse_from(["bench", "compare", "--smoke", "--processes", "3"]).is_err());
    }

    #[test]
    fn default_families_use_the_same_sizes() {
        let default_cases = case_ids(false);
        assert_eq!(
            default_cases.len(),
            WORKLOADS.len() * COMPARISON_SIZES.len()
        );
        for spec in WORKLOADS {
            for size in COMPARISON_SIZES {
                assert!(default_cases.contains(&format!("{}/{size}", spec.name)));
            }
        }
        assert!(case_ids(true).contains(&"late_rejection/4096".to_owned()));
    }

    #[test]
    fn orders_cover_each_position_and_keep_every_variant() {
        for (count, cycle) in [(2, 2), (3, 6), (6, 12)] {
            let orders: Vec<Vec<_>> = (0..cycle)
                .map(|r| variant_order(count, r).collect())
                .collect();
            for order in &orders {
                let mut sorted = order.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, (0..count).collect::<Vec<_>>());
            }
            for position in 0..count {
                for variant in 0..count {
                    assert_eq!(
                        orders.iter().filter(|o| o[position] == variant).count(),
                        cycle / count
                    );
                }
            }
            if count == 3 {
                assert_eq!(
                    orders
                        .iter()
                        .collect::<std::collections::HashSet<_>>()
                        .len(),
                    6
                );
            }
        }
    }
}
