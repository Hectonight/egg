use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;

use crate::{Result, Settings, Trial};

#[derive(Clone, Copy)]
struct Savings {
    search: f64,
    run: f64,
    rebuild: Option<f64>,
    batch_merge: Option<f64>,
    rebuild_class_shares: Option<[Option<f64>; 2]>,
}

impl Savings {
    fn from_pair(baseline: &Trial, contender: &Trial) -> Result<Self> {
        if baseline.search_ns == 0 || baseline.run_ns == 0 {
            return Err("a baseline timing was zero".into());
        }
        let rebuild = match (baseline.batch_merge_ns, contender.batch_merge_ns) {
            (Some(_), Some(_)) if baseline.rebuild_ns > 0 => {
                Some(saved_pct(baseline.rebuild_ns, contender.rebuild_ns))
            }
            (None, None) => None,
            _ => return Err("invalid rebuild timings in a paired trial".into()),
        };
        let batch_merge = baseline
            .batch_merge_ns
            .zip(contender.batch_merge_ns)
            .filter(|&(baseline, contender)| baseline > 0 && contender > 0)
            .map(|(baseline, contender)| saved_pct(baseline, contender));
        Ok(Self {
            search: saved_pct(baseline.search_ns, contender.search_ns),
            run: saved_pct(baseline.run_ns, contender.run_ns),
            rebuild,
            batch_merge,
            rebuild_class_shares: baseline.process_unions_ns.map(|_| {
                [
                    rebuild_classes_share(baseline),
                    rebuild_classes_share(contender),
                ]
            }),
        })
    }
}

fn saved_pct(baseline: u64, contender: u64) -> f64 {
    100.0 * (1.0 - contender as f64 / baseline as f64)
}

fn rebuild_classes_share(trial: &Trial) -> Option<f64> {
    let unions = trial.process_unions_ns? as f64;
    let classes = trial.rebuild_classes_ns? as f64;
    let total = unions + classes;
    (total > 0.0).then(|| 100.0 * classes / total)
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
    rebuild_saved_q1_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_saved_median_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_saved_q3_pct: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_direction: Option<&'a str>,
    // Omit these columns for scheduler comparisons, and leave their cells
    // empty in rebuild comparisons when there was no batch work on both sides.
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_merge_saved_q1_pct: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_merge_saved_median_pct: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    batch_merge_saved_q3_pct: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    baseline_rebuild_classes_share_median_pct: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rebuild_classes_share_median_pct: Option<Option<f64>>,
}

fn make_summary<'a>(
    case: &'a str,
    scheduler: &'a str,
    baseline: &'a str,
    process: &'a str,
    pairs: &[Savings],
    [search_direction, run_direction, rebuild_direction]: [&'a str; 3],
) -> Summary<'a> {
    let search = distribution(pairs.iter().map(|p| p.search));
    let run = distribution(pairs.iter().map(|p| p.run));
    let rebuild = pairs[0]
        .rebuild
        .map(|_| distribution(pairs.iter().filter_map(|p| p.rebuild)));
    let mut batch_merges = pairs.iter().filter_map(|p| p.batch_merge).peekable();
    let batch_merge = batch_merges
        .peek()
        .is_some()
        .then(|| distribution(batch_merges));
    let class_shares = pairs[0].rebuild_class_shares.map(|_| {
        [0, 1].map(|index| {
            let mut shares = pairs
                .iter()
                .filter_map(|pair| pair.rebuild_class_shares?[index])
                .peekable();
            shares.peek().is_some().then(|| distribution(shares).median)
        })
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
        rebuild_saved_q1_pct: rebuild.map(|d| d.q1),
        rebuild_saved_median_pct: rebuild.map(|d| d.median),
        rebuild_saved_q3_pct: rebuild.map(|d| d.q3),
        rebuild_direction: rebuild.map(|_| rebuild_direction),
        batch_merge_saved_q1_pct: rebuild.map(|_| batch_merge.map(|d| d.q1)),
        batch_merge_saved_median_pct: rebuild.map(|_| batch_merge.map(|d| d.median)),
        batch_merge_saved_q3_pct: rebuild.map(|_| batch_merge.map(|d| d.q3)),
        baseline_rebuild_classes_share_median_pct: class_shares.map(|shares| shares[0]),
        rebuild_classes_share_median_pct: class_shares.map(|shares| shares[1]),
    }
}

fn direction(process_medians: &[f64]) -> &'static str {
    if process_medians.len() == 1 {
        "single_process"
    } else if process_medians.iter().all(|value| *value > 0.0) {
        "faster"
    } else if process_medians.iter().all(|value| *value < 0.0) {
        "slower"
    } else {
        "inconclusive"
    }
}

fn baseline_indices(settings: &Settings, variant: &str) -> &'static [usize] {
    match (settings.aa, settings.grouped_commit, variant) {
        (true, _, _) => &[0],
        (_, true, "grouped_serial") => &[0, 2],
        (_, true, "grouped_parallel") => &[0, 2, 3],
        _ => &[0, 1],
    }
}

pub fn write(output: &Path, settings: &Settings) -> Result<()> {
    let variants = settings.variants();
    let labels: BTreeSet<_> = variants.iter().map(|v| v.label.as_str()).collect();
    let mut all_rounds = BTreeMap::new();
    for pass in 1..=settings.processes {
        let mut input = csv::Reader::from_path(output.join(format!("trials-{pass}.csv")))?;
        for trial in input.deserialize::<Trial>() {
            let trial = trial?;
            if trial.pass != pass
                || trial.stop_reason != "Saturated"
                || !settings.cases.contains(&trial.case)
                || !(1..=settings.measured_rounds).contains(&trial.round)
                || !labels.contains(trial.scheduler.as_str())
                || trial.batch_merge_ns.is_some() != settings.rebuild
                || trial.batch_commit_ns.is_some() != settings.grouped_commit
                || trial.class_merge_ns.is_some() != settings.grouped_commit
                || trial.process_unions_ns.is_some() != settings.rebuild_phases
                || trial.rebuild_classes_ns.is_some() != settings.rebuild_phases
            {
                return Err("unexpected trial in raw data".into());
            }
            let trials = all_rounds
                .entry((trial.case.clone(), pass, trial.round))
                .or_insert_with(BTreeMap::new);
            if trials.insert(trial.scheduler.clone(), trial).is_some() {
                return Err("duplicate variant in a measured round".into());
            }
        }
    }

    let staging = output.join("summary.csv.tmp");
    let destination = output.join("summary.csv");
    let mut output = csv::Writer::from_path(&staging)?;
    println!("\nTime saved (%), median of paired trials");
    println!(
        "{:24} {:32} {:16} {:>9} {:>9}",
        "Workload",
        if settings.rebuild {
            "Rebuild mode"
        } else {
            "Scheduler"
        },
        "Baseline",
        if settings.rebuild {
            "Rebuild"
        } else {
            "Search"
        },
        "Full run"
    );

    for case in &settings.cases {
        for variant in &variants[1..] {
            for &index in baseline_indices(settings, &variant.label) {
                let baseline = &variants[index];
                if baseline.label == variant.label {
                    continue;
                }
                let mut paired = Vec::with_capacity(settings.measured_rounds * settings.processes);
                let mut search_medians = Vec::with_capacity(settings.processes);
                let mut run_medians = Vec::with_capacity(settings.processes);
                let mut rebuild_medians = Vec::with_capacity(settings.processes);
                for pass in 1..=settings.processes {
                    let start = paired.len();
                    for round in 1..=settings.measured_rounds {
                        let trials = all_rounds
                            .get(&(case.clone(), pass, round))
                            .ok_or("missing a measured round")?;
                        if trials.len() != variants.len() {
                            return Err("missing a variant in a measured round".into());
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
                        [""; 3],
                    );
                    search_medians.push(summary.search_saved_median_pct);
                    run_medians.push(summary.run_saved_median_pct);
                    rebuild_medians.extend(summary.rebuild_saved_median_pct);
                    output.serialize(summary)?;
                }
                let search_direction = direction(&search_medians);
                let run_direction = direction(&run_medians);
                let rebuild_direction = if settings.rebuild {
                    direction(&rebuild_medians)
                } else {
                    ""
                };
                let summary = make_summary(
                    case,
                    &variant.label,
                    &baseline.label,
                    "all",
                    &paired,
                    [search_direction, run_direction, rebuild_direction],
                );
                let (phase_saved, phase_direction) = if settings.rebuild {
                    (summary.rebuild_saved_median_pct.unwrap(), rebuild_direction)
                } else {
                    (summary.search_saved_median_pct, search_direction)
                };
                println!(
                    "{:24} {:32} {:16} {:>+8.2}% {:>+8.2}%{}",
                    case,
                    variant.label,
                    baseline.label,
                    phase_saved,
                    summary.run_saved_median_pct,
                    if phase_direction == "inconclusive" || run_direction == "inconclusive" {
                        "  (direction varied)"
                    } else {
                        ""
                    },
                );
                output.serialize(summary)?;
            }
        }
    }
    output.flush()?;
    drop(output);
    fs::rename(staging, destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuild_csv_extends_the_existing_paired_format() {
        let legacy_trial = "pass,case,round,position,scheduler,chunk_size,iterations,setup_ns,search_ns,apply_ns,rebuild_ns,other_run_ns,run_ns,drop_ns,stop_reason\n1,congruence/8192,1,1,serial,,2,1,100,50,40,10,200,1,Saturated\n";
        let mut baseline: Trial = csv::Reader::from_reader(legacy_trial.as_bytes())
            .deserialize()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(baseline.batch_merge_ns, None);
        let mut raw = csv::Writer::from_writer(Vec::new());
        raw.serialize(&baseline).unwrap();
        assert_eq!(raw.into_inner().unwrap(), legacy_trial.as_bytes());

        let summarize = |pairs: &[Savings]| {
            make_summary(
                "congruence/8192",
                "batched_parallel",
                "batched_serial",
                "all",
                pairs,
                ["single_process"; 3],
            )
        };
        let legacy_pair = Savings::from_pair(&baseline, &baseline).unwrap();
        let mut old_summary = csv::Writer::from_writer(Vec::new());
        old_summary.serialize(summarize(&[legacy_pair])).unwrap();
        let old_csv = String::from_utf8(old_summary.into_inner().unwrap()).unwrap();
        let old_header = "case,scheduler,baseline,process,pairs,search_saved_q1_pct,search_saved_median_pct,search_saved_q3_pct,search_direction,run_saved_q1_pct,run_saved_median_pct,run_saved_q3_pct,run_direction";
        assert_eq!(old_csv.lines().next(), Some(old_header));

        let mut contender: Trial = csv::Reader::from_reader(legacy_trial.as_bytes())
            .deserialize()
            .next()
            .unwrap()
            .unwrap();
        baseline.batch_merge_ns = Some(0);
        contender.batch_merge_ns = Some(5);
        contender.rebuild_ns = 30;
        let without_batch_baseline = Savings::from_pair(&baseline, &contender).unwrap();
        baseline.batch_merge_ns = Some(10);
        let with_batch_baseline = Savings::from_pair(&baseline, &contender).unwrap();
        let mut rebuild_summary = csv::Writer::from_writer(Vec::new());
        rebuild_summary
            .serialize(summarize(&[without_batch_baseline]))
            .unwrap();
        rebuild_summary
            .serialize(summarize(&[with_batch_baseline]))
            .unwrap();
        let rebuild_bytes = rebuild_summary.into_inner().unwrap();
        let mut csv = csv::Reader::from_reader(rebuild_bytes.as_slice());
        let headers = csv.headers().unwrap().clone();
        assert!(
            headers
                .iter()
                .zip(old_header.split(','))
                .all(|(new, old)| new == old)
        );
        let rebuild_column = headers
            .iter()
            .position(|name| name == "rebuild_saved_median_pct")
            .unwrap();
        let batch_column = headers
            .iter()
            .position(|name| name == "batch_merge_saved_median_pct")
            .unwrap();
        let rows: Vec<_> = csv.records().collect::<csv::Result<_>>().unwrap();
        assert_eq!(&rows[0][rebuild_column], "25.0");
        assert_eq!(&rows[0][batch_column], "");
        assert_eq!(&rows[1][batch_column], "50.0");

        baseline.process_unions_ns = Some(15);
        baseline.rebuild_classes_ns = Some(25);
        contender.process_unions_ns = Some(15);
        contender.rebuild_classes_ns = Some(15);
        let timed_pair = Savings::from_pair(&baseline, &contender).unwrap();
        let mut phase_summary = csv::Writer::from_writer(Vec::new());
        phase_summary.serialize(summarize(&[timed_pair])).unwrap();
        let phase_bytes = phase_summary.into_inner().unwrap();
        let mut csv = csv::Reader::from_reader(phase_bytes.as_slice());
        let headers = csv.headers().unwrap().clone();
        let row = csv.records().next().unwrap().unwrap();
        let mut shares = headers
            .iter()
            .zip(row.iter())
            .filter(|(field, _)| field.ends_with("rebuild_classes_share_median_pct"));
        assert_eq!(
            shares.next(),
            Some(("baseline_rebuild_classes_share_median_pct", "62.5"))
        );
        assert_eq!(
            shares.next(),
            Some(("rebuild_classes_share_median_pct", "50.0"))
        );
    }

    #[test]
    fn trials_append_optional_grouped_and_rebuild_phase_timings() {
        let legacy_trial = "pass,case,round,position,scheduler,chunk_size,iterations,setup_ns,search_ns,apply_ns,rebuild_ns,other_run_ns,run_ns,drop_ns,stop_reason,batch_merge_ns\n1,congruence/8192,1,1,batched_parallel,,2,1,100,50,40,10,200,1,Saturated,7\n";
        let mut trial: Trial = csv::Reader::from_reader(legacy_trial.as_bytes())
            .deserialize()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!((trial.batch_commit_ns, trial.class_merge_ns), (None, None));
        trial.batch_commit_ns = Some(13);
        trial.class_merge_ns = Some(0);
        let mut raw = csv::Writer::from_writer(Vec::new());
        raw.serialize(&trial).unwrap();
        trial.scheduler = "grouped_parallel".to_owned();
        trial.batch_commit_ns = Some(8);
        trial.class_merge_ns = Some(5);
        raw.serialize(&trial).unwrap();
        let bytes = raw.into_inner().unwrap();
        let mut csv = csv::Reader::from_reader(bytes.as_slice());
        assert_eq!(
            csv.headers().unwrap().iter().skip(16).collect::<Vec<_>>(),
            ["batch_commit_ns", "class_merge_ns"]
        );
        let rows: Vec<Trial> = csv.deserialize().collect::<csv::Result<_>>().unwrap();
        assert_eq!(
            (rows[0].batch_commit_ns, rows[0].class_merge_ns),
            (Some(13), Some(0))
        );
        assert_eq!(
            (rows[1].batch_commit_ns, rows[1].class_merge_ns),
            (Some(8), Some(5))
        );
        assert_eq!(
            (rows[1].process_unions_ns, rows[1].rebuild_classes_ns),
            (None, None)
        );

        trial.process_unions_ns = Some(18);
        trial.rebuild_classes_ns = Some(22);
        let mut raw = csv::Writer::from_writer(Vec::new());
        raw.serialize(&trial).unwrap();
        let bytes = raw.into_inner().unwrap();
        let mut csv = csv::Reader::from_reader(bytes.as_slice());
        assert_eq!(
            csv.headers().unwrap().iter().skip(18).collect::<Vec<_>>(),
            ["process_unions_ns", "rebuild_classes_ns"]
        );
        let read: Trial = csv.deserialize().next().unwrap().unwrap();
        assert_eq!(
            (read.process_unions_ns, read.rebuild_classes_ns),
            (Some(18), Some(22))
        );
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
