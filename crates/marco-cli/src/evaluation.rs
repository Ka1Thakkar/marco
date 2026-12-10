//! Offline evaluation. Locations explain differences but do not determine matches.
use anyhow::{Context, Result, bail, ensure};
use clap::Parser;
use marco_graph::{Graph, Location};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    process::Command,
};

#[derive(Parser)]
pub struct Args {
    /// Hand-written golden YAML.
    pub golden: PathBuf,
    /// Read-only repository to index.
    pub root: PathBuf,
    #[arg(long)]
    pub json: bool,
    /// Permit a different HEAD or tracked edits; report the actual revision.
    #[arg(long)]
    pub allow_revision_mismatch: bool,
    #[arg(long, default_value_t = 1.0, value_parser = fraction)]
    pub min_state_precision: f64,
    #[arg(long, default_value_t = 1.0, value_parser = fraction)]
    pub min_state_recall: f64,
    #[arg(long, default_value_t = 0.8, value_parser = fraction)]
    pub min_transition_precision: f64,
    #[arg(long, default_value_t = 0.7, value_parser = fraction)]
    pub min_transition_recall: f64,
    #[arg(long, default_value_t = 0.0, value_parser = fraction)]
    pub min_trigger_precision: f64,
    #[arg(long, default_value_t = 0.0, value_parser = fraction)]
    pub min_trigger_recall: f64,
}
fn fraction(s: &str) -> Result<f64, String> {
    let value: f64 = s.parse().map_err(|_| "expected a number in [0, 1]".to_string())?;
    if value.is_finite() && (0.0..=1.0).contains(&value) { Ok(value) } else { Err("expected a number in [0, 1]".into()) }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Golden {
    repo: String,
    commit: String,
    notes: Option<String>,
    machines: Vec<Machine>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Machine {
    name: String,
    states: Vec<String>,
    initial: Vec<String>,
    notes: Option<String>,
    transitions: Vec<ExpectedTransition>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ExpectedTransition {
    from: Vec<String>,
    to: Vec<String>,
    trigger: String,
    write: Write,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Write {
    file: String,
    line: usize,
}
#[derive(Clone, Default, Serialize)]
struct Metric {
    matched: usize,
    expected: usize,
    predicted: usize,
    precision: f64,
    recall: f64,
}
impl Metric {
    fn counts(matched: usize, expected: usize, predicted: usize) -> Self {
        Self {
            matched,
            expected,
            predicted,
            precision: if predicted == 0 { if expected == 0 { 1.0 } else { 0.0 } } else { matched as f64 / predicted as f64 },
            recall: if expected == 0 { 1.0 } else { matched as f64 / expected as f64 },
        }
    }
    fn add(&mut self, other: &Self) {
        *self = Self::counts(self.matched + other.matched, self.expected + other.expected, self.predicted + other.predicted);
    }
}
#[derive(Default, Serialize)]
struct Scores {
    states: Metric,
    initial: Metric,
    transitions: Metric,
    triggers: Metric,
}
impl Scores {
    fn add(&mut self, other: &Self) {
        self.states.add(&other.states);
        self.initial.add(&other.initial);
        self.transitions.add(&other.transitions);
        self.triggers.add(&other.triggers);
    }
}
#[derive(Serialize)]
struct MachineReport {
    name: String,
    found: bool,
    notes: Option<String>,
    scores: Scores,
    missed: Vec<ExpectedTransition>,
    extra: Vec<ExpectedTransition>,
    missed_triggers: Vec<ExpectedTransition>,
    extra_triggers: Vec<ExpectedTransition>,
}
#[derive(Serialize)]
struct Report {
    repo: String,
    golden_commit: String,
    actual_commit: String,
    tracked_dirty: bool,
    notes: Option<String>,
    machines: Vec<MachineReport>,
    total: Scores,
    passed: bool,
}
type Values = BTreeSet<String>;
type Pair = (Values, Values);
fn values(v: &[String]) -> Values {
    v.iter().cloned().collect()
}
fn pair(t: &ExpectedTransition) -> Pair {
    (values(&t.from), values(&t.to))
}
fn metric<T: Ord>(expected: &BTreeSet<T>, predicted: &BTreeSet<T>) -> Metric {
    Metric::counts(expected.intersection(predicted).count(), expected.len(), predicted.len())
}
fn compare(golden: &Golden, graph: &Graph) -> Result<Vec<MachineReport>> {
    let mut reports = Vec::new();
    for m in &golden.machines {
        // A name, or an id (`zig:src.vsr.replica.Status`) for sets that share a name.
        let candidates: Vec<_> =
            graph.state_machines.iter().filter(|p| p.name == m.name || p.id.strip_prefix("machine:") == Some(m.name.as_str())).collect();
        ensure!(candidates.len() <= 1, "ambiguous machine name: {} ({} candidates)", m.name, candidates.len());
        let predicted = candidates.first();
        let actual: Vec<_> = predicted
            .iter()
            .flat_map(|p| &p.transitions)
            .map(|t| {
                let Location { file, line, .. } = &t.write;
                ExpectedTransition {
                    from: t.from.clone(),
                    to: t.to.clone(),
                    trigger: t.trigger.clone(),
                    write: Write { file: file.clone(), line: *line },
                }
            })
            .collect();
        let expected_pairs: BTreeSet<_> = m.transitions.iter().map(pair).collect();
        let actual_pairs: BTreeSet<_> = actual.iter().map(pair).collect();
        let trigger_key = |t: &ExpectedTransition| (pair(t), t.trigger.clone());
        let expected_triggers: BTreeSet<_> = m.transitions.iter().map(trigger_key).collect();
        let actual_triggers: BTreeSet<_> = actual.iter().map(trigger_key).collect();
        let states = predicted.iter().flat_map(|p| &p.states).map(|s| s.value.clone()).collect();
        let initial = predicted.iter().flat_map(|p| &p.states).filter(|s| s.initial).map(|s| s.value.clone()).collect();
        reports.push(MachineReport {
            name: m.name.clone(),
            found: predicted.is_some(),
            notes: m.notes.clone(),
            scores: Scores {
                states: metric(&values(&m.states), &states),
                initial: metric(&values(&m.initial), &initial),
                transitions: metric(&expected_pairs, &actual_pairs),
                triggers: metric(&expected_triggers, &actual_triggers),
            },
            missed: m.transitions.iter().filter(|t| !actual_pairs.contains(&pair(t))).cloned().collect(),
            extra: actual.iter().filter(|t| !expected_pairs.contains(&pair(t))).cloned().collect(),
            missed_triggers: m.transitions.iter().filter(|t| !actual_triggers.contains(&trigger_key(t))).cloned().collect(),
            extra_triggers: actual.iter().filter(|t| !expected_triggers.contains(&trigger_key(t))).cloned().collect(),
        });
    }
    Ok(reports)
}
fn validate(g: &Golden) -> Result<()> {
    ensure!(g.commit.len() == 40 && g.commit.bytes().all(|b| b.is_ascii_hexdigit()), "commit must be a full 40-character SHA");
    ensure!(!g.machines.is_empty(), "golden must contain machines");
    let mut names = BTreeSet::new();
    for m in &g.machines {
        ensure!(!m.name.is_empty() && names.insert(&m.name), "empty or duplicate machine name: {}", m.name);
        let states = values(&m.states);
        ensure!(!states.is_empty() && states.len() == m.states.len() && !states.contains("*"), "invalid states in {}", m.name);
        ensure!(values(&m.initial).is_subset(&states), "unknown initial state in {}", m.name);
        for t in &m.transitions {
            ensure!(!t.to.is_empty() && !t.trigger.is_empty() && !t.write.file.is_empty() && t.write.line > 0, "incomplete transition in {}", m.name);
            for side in [&t.from, &t.to] {
                ensure!(
                    side.iter().all(|s| s == "*" || states.contains(s)) && (!side.iter().any(|s| s == "*") || side.len() == 1),
                    "unknown state or mixed wildcard in {}",
                    m.name
                );
            }
        }
    }
    Ok(())
}
fn git(root: &std::path::Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git").arg("--no-optional-locks").arg("-C").arg(root).args(args).output().context("running git")?;
    ensure!(out.status.success(), "git failed: {}", String::from_utf8_lossy(&out.stderr));
    Ok(String::from_utf8(out.stdout)?.trim().to_string())
}
pub fn run(args: Args) -> Result<()> {
    let golden: Golden = serde_saphyr::from_str(&std::fs::read_to_string(&args.golden).context("reading golden")?).context("parsing golden YAML")?;
    validate(&golden)?;
    let actual_commit = git(&args.root, &["rev-parse", "HEAD"])?;
    let tracked_dirty = !git(&args.root, &["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    ensure!(
        args.allow_revision_mismatch || (actual_commit == golden.commit && !tracked_dirty),
        "repository differs from golden commit {} or has tracked edits; use --allow-revision-mismatch for exploratory runs",
        golden.commit
    );
    let graph = marco_engine::index(&args.root)?;
    let machines = compare(&golden, &graph)?;
    let mut total = Scores::default();
    for m in &machines {
        total.add(&m.scores);
    }
    let passed = total.states.precision >= args.min_state_precision
        && total.states.recall >= args.min_state_recall
        && total.transitions.precision >= args.min_transition_precision
        && total.transitions.recall >= args.min_transition_recall
        && total.triggers.precision >= args.min_trigger_precision
        && total.triggers.recall >= args.min_trigger_recall;
    let report =
        Report { repo: golden.repo, golden_commit: golden.commit, actual_commit, tracked_dirty, notes: golden.notes, machines, total, passed };
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}: {} (golden {})", report.repo, report.actual_commit, report.golden_commit);
        for m in &report.machines {
            println!("\n{}{}", m.name, if m.found { "" } else { " [missing machine]" });
            print_scores(&m.scores);
            for (label, ts) in
                [("missed", &m.missed), ("extra", &m.extra), ("missed trigger", &m.missed_triggers), ("extra trigger", &m.extra_triggers)]
            {
                for t in ts {
                    println!("  {label}: {:?} -> {:?} [{}] {}:{}", t.from, t.to, t.trigger, t.write.file, t.write.line);
                }
            }
        }
        println!("\nTotal (micro average)");
        print_scores(&report.total);
        println!("Thresholds: {}", if passed { "PASS" } else { "FAIL" });
    }
    if !passed {
        bail!("evaluation below thresholds");
    }
    Ok(())
}
fn print_scores(s: &Scores) {
    for (name, m) in BTreeMap::from([("states", &s.states), ("initial", &s.initial), ("transitions", &s.transitions), ("triggers", &s.triggers)]) {
        println!(
            "  {name}: precision {:.2}% recall {:.2}% ({}/{} predicted, {} expected)",
            m.precision * 100.0,
            m.recall * 100.0,
            m.matched,
            m.predicted,
            m.expected
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn golden() -> Golden {
        serde_saphyr::from_str(
            r#"
repo: example
commit: '0123456789012345678901234567890123456789'
machines:
  - name: Status
    states: [a, b]
    initial: [a]
    transitions:
      - from: ['*']
        to: [a, b]
        trigger: save
        write: {file: expected.ts, line: 7}
"#,
        )
        .unwrap()
    }
    fn graph() -> Graph {
        serde_json::from_value(serde_json::json!({
            "schemaVersion":"0.1", "workspace":{"root":".","files":1,"recognizers":[]},
            "nodes":[],"edges":[],"stateMachines":[{
                "id":"m", "name":"Status", "domain":"d", "holders":[],"kind":"inferred","lifecycle":true,
                "states":[{"value":"a","initial":true,"terminalCandidate":false,"neverWritten":false},
                          {"value":"b","initial":false,"terminalCandidate":false,"neverWritten":false}],
                "transitions":[{
                    "id":"t", "from":["*"], "to":["b","a"], "initial":false,"kind":"update","fromSource":"unknown",
                    "trigger":"save", "write":{"file":"actual.ts","line":90,"column":1},"code":"", "provenance":{"source":"inference","confidence":"high"}
                }],"provenance":{"source":"inference","confidence":"high"}
            }]
        })).unwrap()
    }
    #[test]
    fn order_and_locations_do_not_affect_set_matching_or_duplicate_counts() {
        let mut graph = graph();
        let duplicate = graph.state_machines[0].transitions[0].clone();
        graph.state_machines[0].transitions.push(duplicate);
        let report = compare(&golden(), &graph).unwrap().remove(0);
        assert_eq!(report.scores.transitions.precision, 1.0);
        assert_eq!(report.scores.transitions.predicted, 1);
        assert_eq!(report.scores.triggers.recall, 1.0);
        assert!(report.missed.is_empty() && report.extra.is_empty());
    }
    #[test]
    fn wildcard_is_not_expanded_and_partial_overlap_is_not_a_match() {
        let mut graph = graph();
        graph.state_machines[0].transitions[0].from = vec!["a".into(), "b".into()];
        let report = compare(&golden(), &graph).unwrap().remove(0);
        assert_eq!(report.scores.transitions.matched, 0);
        assert_eq!(report.missed[0].write.file, "expected.ts");
        assert_eq!(report.extra[0].write.file, "actual.ts");
        graph.state_machines[0].transitions[0].from = vec!["*".into()];
        graph.state_machines[0].transitions[0].to = vec!["a".into()];
        assert_eq!(compare(&golden(), &graph).unwrap()[0].scores.transitions.matched, 0);
    }
    #[test]
    fn trigger_error_does_not_change_transition_score() {
        let mut graph = graph();
        graph.state_machines[0].transitions[0].trigger = "wrong".into();
        let report = compare(&golden(), &graph).unwrap().remove(0);
        assert_eq!(report.scores.transitions.recall, 1.0);
        assert_eq!(report.scores.triggers.recall, 0.0);
        assert_eq!(report.missed_triggers.len(), 1);
        assert_eq!(report.extra_triggers.len(), 1);
    }
    #[test]
    fn missing_machine_lowers_recall_and_duplicate_names_are_rejected() {
        let mut graph = graph();
        graph.state_machines.push(graph.state_machines[0].clone());
        assert!(compare(&golden(), &graph).is_err());
        graph.state_machines.clear();
        let report = compare(&golden(), &graph).unwrap().remove(0);
        assert!(!report.found);
        assert_eq!(report.scores.states.recall, 0.0);
        assert_eq!(report.scores.transitions.recall, 0.0);
    }
    #[test]
    fn micro_average_uses_counts_and_empty_sets_are_defined() {
        let mut total = Metric::counts(1, 1, 1);
        total.add(&Metric::counts(0, 9, 9));
        assert_eq!(total.recall, 0.1);
        assert_eq!(Metric::counts(0, 0, 0).precision, 1.0);
        assert_eq!(Metric::counts(0, 1, 0).precision, 0.0);
    }
    #[test]
    fn goldens_are_valid_and_flags_reject_nan() {
        validate(&golden()).unwrap();
        for text in [include_str!("../../../eval/golden/leaflogue.yml"), include_str!("../../../eval/golden/libredex.yml")] {
            validate(&serde_saphyr::from_str::<Golden>(text).unwrap()).unwrap();
        }
        let mut invalid = golden();
        invalid.machines[0].initial.push("unknown".into());
        assert!(validate(&invalid).is_err());
        assert!(fraction("NaN").is_err());
        assert!(fraction("1.1").is_err());
    }
}
