use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::{Result, Settings, Trial};

#[derive(Clone, Copy)]
struct Savings {
    search: f64,
    run: f64,
    cleanup: Option<[f64; 2]>,
    propagation: Option<f64>,
}

impl Savings {
    fn from_pair(baseline: &Trial, contender: &Trial) -> Result<Self> {
        if baseline.search_ns == 0 || baseline.run_ns == 0 {
            return Err("a baseline timing was zero".into());
        }
        let cleanup = match (baseline.rebuild_classes_ns, contender.rebuild_classes_ns) {
            (Some(base), Some(value)) if base > 0 && baseline.rebuild_ns > 0 => Some([
                saved_pct(base, value),
                saved_pct(baseline.rebuild_ns, contender.rebuild_ns),
            ]),
            (None, None) => None,
            _ => return Err("invalid class cleanup timings in a paired trial".into()),
        };
        Ok(Self {
            search: saved_pct(baseline.search_ns, contender.search_ns),
            run: saved_pct(baseline.run_ns, contender.run_ns),
            cleanup,
            propagation: baseline
                .process_unions_ns
                .zip(contender.process_unions_ns)
                .filter(|&(baseline, _)| baseline > 0)
                .map(|(baseline, contender)| saved_pct(baseline, contender)),
        })
    }
}

fn saved_pct(baseline: u64, contender: u64) -> f64 {
    100.0 * (1.0 - contender as f64 / baseline as f64)
}

#[derive(Clone, Copy)]
struct Distribution {
    q1: f64,
    median: f64,
    q3: f64,
}

fn distribution(values: impl Iterator<Item = f64>) -> Distribution {
    let mut values: Vec<_> = values.collect();
    values.sort_unstable_by(f64::total_cmp);
    let percentile = |p: f64| {
        let index = p * (values.len() - 1) as f64;
        let lower = index.floor() as usize;
        let upper = index.ceil() as usize;
        values[lower] + (values[upper] - values[lower]) * index.fract()
    };
    Distribution {
        q1: percentile(0.25),
        median: percentile(0.5),
        q3: percentile(0.75),
    }
}

#[derive(Serialize)]
struct Summary<'a> {
    case: &'a str,
    scheduler: &'a str,
    baseline: &'a str,
    process: &'a str,
    pairs: usize,
    search_saved_q1_pct: f64,
    search_saved_median_pct: f64,
    search_saved_q3_pct: f64,
    search_direction: &'a str,
    run_saved_q1_pct: f64,
    run_saved_median_pct: f64,
    run_saved_q3_pct: f64,
    run_direction: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_classes_saved_q1_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_classes_saved_median_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_classes_saved_q3_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_classes_direction: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_saved_q1_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_saved_median_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_saved_q3_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_direction: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    process_unions_saved_median_pct: Option<Option<f64>>,
}

fn make_summary<'a>(
    case: &'a str,
    scheduler: &'a str,
    baseline: &'a str,
    process: &'a str,
    pairs: &[Savings],
    [
        search_direction,
        run_direction,
        cleanup_direction,
        rebuild_direction,
    ]: [&'a str; 4],
    direct_rebuild: bool,
) -> Summary<'a> {
    let search = distribution(pairs.iter().map(|p| p.search));
    let run = distribution(pairs.iter().map(|p| p.run));
    let [cleanup, rebuild] = [0, 1].map(|index| {
        pairs[0].cleanup.map(|_| {
            distribution(
                pairs
                    .iter()
                    .filter_map(|pair| pair.cleanup.map(|times| times[index])),
            )
        })
    });
    let process_unions_saved_median_pct = direct_rebuild.then(|| {
        let mut propagation = pairs.iter().filter_map(|pair| pair.propagation).peekable();
        propagation
            .peek()
            .is_some()
            .then(|| distribution(propagation).median)
    });
    Summary {
        case,
        scheduler,
        baseline,
        process,
        pairs: pairs.len(),
        search_saved_q1_pct: search.q1,
        search_saved_median_pct: search.median,
        search_saved_q3_pct: search.q3,
        search_direction,
        run_saved_q1_pct: run.q1,
        run_saved_median_pct: run.median,
        run_saved_q3_pct: run.q3,
        run_direction,
        rebuild_classes_saved_q1_pct: cleanup.map(|d| d.q1),
        rebuild_classes_saved_median_pct: cleanup.map(|d| d.median),
        rebuild_classes_saved_q3_pct: cleanup.map(|d| d.q3),
        rebuild_classes_direction: cleanup.map(|_| cleanup_direction),
        rebuild_saved_q1_pct: rebuild.map(|d| d.q1),
        rebuild_saved_median_pct: rebuild.map(|d| d.median),
        rebuild_saved_q3_pct: rebuild.map(|d| d.q3),
        rebuild_direction: rebuild.map(|_| rebuild_direction),
        process_unions_saved_median_pct,
    }
}

fn direction(process_medians: &[f64]) -> &'static str {
    if process_medians.is_empty() {
        ""
    } else if process_medians.len() == 1 {
        "single_process"
    } else if process_medians.iter().all(|value| *value > 0.0) {
        "faster"
    } else if process_medians.iter().all(|value| *value < 0.0) {
        "slower"
    } else {
        "inconclusive"
    }
}

pub fn write(output: &Path, settings: &Settings) -> Result<()> {
    let variants = settings.variants();
    let labels: BTreeSet<_> = variants.iter().map(|v| v.label.as_str()).collect();
    let mut all_rounds = BTreeMap::new();
    let mut propagation_phases: BTreeMap<_, [Vec<f64>; 3]> = BTreeMap::new();
    for pass in 1..=settings.processes {
        let mut input = csv::Reader::from_path(output.join(format!("trials-{pass}.csv")))?;
        for trial in input.deserialize::<Trial>() {
            let trial = trial?;
            if trial.pass != pass
                || trial.stop_reason != "Saturated"
                || !settings.cases.contains(&trial.case)
                || !(1..=settings.measured_rounds).contains(&trial.round)
                || !labels.contains(trial.scheduler.as_str())
                || trial.process_unions_ns.is_some() != settings.compare_rebuild()
                || trial.rebuild_classes_ns.is_some() != settings.compare_rebuild()
            {
                return Err("unexpected trial in raw data".into());
            }
            match [
                trial.propagation_prepare_ns,
                trial.propagation_worklist_ns,
                trial.propagation_restore_ns,
            ] {
                [Some(prepare), Some(worklist), Some(restore)] if settings.direct_rebuild => {
                    let samples = propagation_phases
                        .entry((trial.case.clone(), trial.scheduler.clone()))
                        .or_default();
                    for (phase, value) in samples.iter_mut().zip([prepare, worklist, restore]) {
                        phase.push(value as f64 / 1_000_000.0);
                    }
                }
                [None, None, None] => (),
                _ => return Err("incomplete or unexpected propagation timing breakdown".into()),
            }
            let trials = all_rounds
                .entry((trial.case.clone(), pass, trial.round))
                .or_insert_with(BTreeMap::new);
            if trials.insert(trial.scheduler.clone(), trial).is_some() {
                return Err("duplicate scheduler in a measured round".into());
            }
        }
    }

    let staging = output.join("summary.csv.tmp");
    let destination = output.join("summary.csv");
    let mut output = csv::Writer::from_path(&staging)?;
    let baselines = &variants[..if settings.aa { 1 } else { 2 }];
    println!("\nTime saved (%), median of paired trials");
    if settings.direct_rebuild {
        println!(
            "{:24} {:32} {:16} {:>11} {:>9} {:>9}",
            "Workload", "Rebuild mode", "Baseline", "Propagation", "Rebuild", "Full run"
        );
    } else if settings.rebuild_cleanup {
        println!(
            "{:24} {:32} {:16} {:>9} {:>9} {:>9}",
            "Workload", "Cleanup mode", "Baseline", "Cleanup", "Rebuild", "Full run"
        );
    } else {
        println!(
            "{:24} {:32} {:16} {:>9} {:>9}",
            "Workload", "Scheduler", "Baseline", "Search", "Full run"
        );
    }

    for case in &settings.cases {
        for variant in &variants[1..] {
            for baseline in baselines {
                if baseline.label == variant.label {
                    continue;
                }
                let mut paired = Vec::with_capacity(settings.measured_rounds * settings.processes);
                let mut search_medians = Vec::with_capacity(settings.processes);
                let mut run_medians = Vec::with_capacity(settings.processes);
                let mut cleanup_medians = Vec::new();
                let mut rebuild_medians = Vec::new();
                for pass in 1..=settings.processes {
                    let start = paired.len();
                    for round in 1..=settings.measured_rounds {
                        let trials = all_rounds
                            .get(&(case.clone(), pass, round))
                            .ok_or("missing a measured round")?;
                        if trials.len() != variants.len() {
                            return Err("missing a scheduler in a measured round".into());
                        }
                        paired.push(Savings::from_pair(
                            &trials[&baseline.label],
                            &trials[&variant.label],
                        )?);
                    }
                    let process = pass.to_string();
                    let summary = make_summary(
                        case,
                        &variant.label,
                        &baseline.label,
                        &process,
                        &paired[start..],
                        [""; 4],
                        settings.direct_rebuild,
                    );
                    search_medians.push(summary.search_saved_median_pct);
                    run_medians.push(summary.run_saved_median_pct);
                    cleanup_medians.extend(summary.rebuild_classes_saved_median_pct);
                    rebuild_medians.extend(summary.rebuild_saved_median_pct);
                    output.serialize(summary)?;
                }
                let search_direction = direction(&search_medians);
                let run_direction = direction(&run_medians);
                let cleanup_direction = direction(&cleanup_medians);
                let rebuild_direction = direction(&rebuild_medians);
                let summary = make_summary(
                    case,
                    &variant.label,
                    &baseline.label,
                    "all",
                    &paired,
                    [
                        search_direction,
                        run_direction,
                        cleanup_direction,
                        rebuild_direction,
                    ],
                    settings.direct_rebuild,
                );
                let (phases, varied) = if settings.compare_rebuild() {
                    let phase = if settings.direct_rebuild {
                        summary.process_unions_saved_median_pct.flatten()
                    } else {
                        summary.rebuild_classes_saved_median_pct
                    };
                    let phase =
                        phase.map_or_else(|| "n/a".to_owned(), |value| format!("{value:+.2}%"));
                    (
                        format!(
                            "{phase:>width$} {:>+8.2}%",
                            summary.rebuild_saved_median_pct.unwrap(),
                            width = if settings.direct_rebuild { 11 } else { 9 }
                        ),
                        rebuild_direction == "inconclusive"
                            || run_direction == "inconclusive"
                            || (settings.rebuild_cleanup && cleanup_direction == "inconclusive"),
                    )
                } else {
                    (
                        format!("{:>+8.2}%", summary.search_saved_median_pct),
                        search_direction == "inconclusive" || run_direction == "inconclusive",
                    )
                };
                let note = if varied { "  (direction varied)" } else { "" };
                println!(
                    "{:24} {:32} {:16} {phases} {:>+8.2}%{note}",
                    case, variant.label, baseline.label, summary.run_saved_median_pct,
                );
                output.serialize(summary)?;
            }
        }
    }
    output.flush()?;
    drop(output);
    fs::rename(staging, destination)?;
    if !propagation_phases.is_empty() {
        println!("\nPropagation phases (median ms per trial)");
        println!(
            "{:24} {:32} {:>12} {:>12} {:>12}",
            "Workload", "Rebuild mode", "Convert in", "Worklist", "Convert out"
        );
        for case in &settings.cases {
            for variant in &variants {
                if let Some(samples) =
                    propagation_phases.remove(&(case.clone(), variant.label.clone()))
                {
                    let [prepare, worklist, restore] =
                        samples.map(|values| distribution(values.into_iter()).median);
                    println!(
                        "{case:24} {:32} {prepare:12.3} {worklist:12.3} {restore:12.3}",
                        variant.label
                    );
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_comparison_extends_the_trial_and_summary_formats() {
        let existing = "pass,case,round,position,scheduler,chunk_size,iterations,setup_ns,search_ns,apply_ns,rebuild_ns,other_run_ns,run_ns,drop_ns,stop_reason\n1,balanced/32768,1,1,original,,2,1,100,30,60,10,200,1,Saturated\n";
        let mut original: Trial = csv::Reader::from_reader(existing.as_bytes())
            .deserialize()
            .next()
            .unwrap()
            .unwrap();
        let mut legacy = csv::Writer::from_writer(Vec::new());
        legacy.serialize(&original).unwrap();
        assert_eq!(legacy.into_inner().unwrap(), existing.as_bytes());
        original.process_unions_ns = Some(10);
        original.rebuild_classes_ns = Some(40);
        let mut raw = csv::Writer::from_writer(Vec::new());
        raw.serialize(&original).unwrap();
        let bytes = raw.into_inner().unwrap();
        let mut reader = csv::Reader::from_reader(bytes.as_slice());
        assert_eq!(
            reader
                .headers()
                .unwrap()
                .iter()
                .skip(15)
                .collect::<Vec<_>>(),
            ["process_unions_ns", "rebuild_classes_ns"]
        );
        let mut contender: Trial = reader.deserialize().next().unwrap().unwrap();
        assert_eq!(contender.process_unions_ns, Some(10));
        contender.rebuild_classes_ns = Some(20);
        contender.rebuild_ns = 45;
        contender.run_ns = 175;
        let pair = Savings::from_pair(&original, &contender).unwrap();
        let summary = make_summary(
            "balanced/32768",
            "chunked_parallel",
            "original",
            "all",
            &[pair],
            ["single_process"; 4],
            false,
        );
        assert_eq!(summary.rebuild_classes_saved_median_pct, Some(50.0));
        assert_eq!(summary.rebuild_saved_median_pct, Some(25.0));
        assert_eq!(summary.run_saved_median_pct, 12.5);
        assert_eq!(summary.process_unions_saved_median_pct, None);

        contender.process_unions_ns = Some(5);
        let pair = Savings::from_pair(&original, &contender).unwrap();
        let summary = make_summary(
            "balanced/32768",
            "direct_parallel",
            "original",
            "all",
            &[pair],
            ["single_process"; 4],
            true,
        );
        assert_eq!(summary.process_unions_saved_median_pct, Some(Some(50.0)));
        assert_eq!(summary.rebuild_saved_median_pct, Some(25.0));

        contender.propagation_prepare_ns = Some(1);
        contender.propagation_worklist_ns = Some(3);
        contender.propagation_restore_ns = Some(1);
        let mut raw = csv::Writer::from_writer(Vec::new());
        raw.serialize(&contender).unwrap();
        let bytes = raw.into_inner().unwrap();
        let mut reader = csv::Reader::from_reader(bytes.as_slice());
        assert_eq!(
            reader
                .headers()
                .unwrap()
                .iter()
                .skip(17)
                .collect::<Vec<_>>(),
            [
                "propagation_prepare_ns",
                "propagation_worklist_ns",
                "propagation_restore_ns"
            ]
        );
        let saved: Trial = reader.deserialize().next().unwrap().unwrap();
        assert_eq!(saved.propagation_worklist_ns, Some(3));
    }

    #[test]
    fn quantiles_and_reversals_are_reported() {
        let s = distribution([0.0, 10.0, 20.0, 30.0].into_iter());
        assert_eq!((s.q1, s.median, s.q3), (7.5, 15.0, 22.5));
        assert_eq!(direction(&[2.0, -1.0, 1.0]), "inconclusive");
        assert_eq!(direction(&[-1.0, -2.0]), "slower");
        assert_eq!(direction(&[1.0, 2.0]), "faster");
        assert_eq!(direction(&[1.0]), "single_process");
    }
}
