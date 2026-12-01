//! Voltage / clock map data: the CSV recorder (port of `vmap-run.ps1`'s `Record`) and the analysis
//! (port of `vmap-analyze.ps1`), working on contract sensor ids instead of HWiNFO labels.
//!
//! Columns are sensor ids exactly as the bridge sends them: `cpu.tctl`, `cpu.vcore` (the VDDCR_VDD rail),
//! `cpu.vid`, `cpu.package_power`, `cpu.core.<n>.clock`, `cpu.core.<n>.eff_clock`. A per-core VID column
//! (`cpu.core.<n>.vid`) is used when the bridge provides one.

use cb_types::Snapshot;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

pub struct CsvRecorder {
    out: BufWriter<File>,
    path: PathBuf,
    cols: Option<Vec<String>>,
}

impl CsvRecorder {
    pub fn create(dir: &Path, profile: &str) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let name = format!("vmap-{}-{}.csv", crate::crumb::sanitize(profile), crate::util::file_stamp());
        let path = dir.join(name);
        Ok(CsvRecorder { out: BufWriter::new(File::options().write(true).create_new(true).open(&path)?), path, cols: None })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one row. The columns are fixed by the first snapshot; a sensor that is missing later leaves its cell empty.
    pub fn record(&mut self, phase: &str, snap: &Snapshot) -> io::Result<()> {
        if self.cols.is_none() {
            let cols: Vec<String> = snap.readings.iter().map(|r| r.id.clone()).collect();
            writeln!(self.out, "time,phase,{}", cols.join(","))?;
            self.cols = Some(cols);
        }
        let cols = self.cols.as_ref().unwrap();
        let by_id: BTreeMap<&str, f64> = snap.readings.iter().map(|r| (r.id.as_str(), r.value)).collect();
        let cells: Vec<String> = cols.iter().map(|c| by_id.get(c.as_str()).map(|v| v.to_string()).unwrap_or_default()).collect();
        writeln!(self.out, "{},{},{}", chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true), phase, cells.join(","))?;
        self.out.flush()
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Analysis

struct Row {
    phase: String,
    v: BTreeMap<String, f64>,
}

fn parse_csv(text: &str) -> Vec<Row> {
    let mut lines = text.lines();
    let header: Vec<&str> = match lines.next() {
        Some(h) => h.split(',').collect(),
        None => return vec![],
    };
    let mut rows = Vec::new();
    for l in lines {
        let cells: Vec<&str> = l.split(',').collect();
        if cells.len() < 2 {
            continue;
        }
        let mut v = BTreeMap::new();
        for (i, h) in header.iter().enumerate().skip(2) {
            if let Some(x) = cells.get(i).and_then(|c| c.parse::<f64>().ok()) {
                v.insert(h.to_string(), x);
            }
        }
        rows.push(Row { phase: cells[1].to_string(), v });
    }
    rows
}

fn mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(xs.iter().sum::<f64>() / xs.len() as f64)
    }
}
fn max(xs: &[f64]) -> Option<f64> {
    xs.iter().copied().fold(None, |a, x| Some(a.map_or(x, |m: f64| m.max(x))))
}

/// Core numbers that have a column with this suffix: `cpu.core.<n>.<suffix>`.
fn core_ids(rows: &[Row], suffix: &str) -> Vec<u32> {
    let mut ids: Vec<u32> = rows
        .iter()
        .flat_map(|r| r.v.keys())
        .filter_map(|k| k.strip_prefix("cpu.core.").and_then(|r| r.strip_suffix(&format!(".{suffix}"))).and_then(|n| n.parse().ok()))
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn opt(v: Option<f64>) -> Value {
    v.map(|x| json!((x * 1000.0).round() / 1000.0)).unwrap_or(Value::Null)
}

/// Summarize a vmap CSV. `skip_rows` rows at the start of each phase block are dropped (load transitions), `gap`
/// blocks are ignored, as in `vmap-analyze.ps1`.
pub fn analyze(csv: &str, skip_rows: usize) -> Value {
    let rows = parse_csv(csv);
    // blocks: consecutive rows of one phase, minus the first skip_rows and the gaps
    let mut blocks: Vec<(String, Vec<&Row>)> = Vec::new();
    let mut prev: Option<&str> = None;
    let mut k = 0usize;
    for r in &rows {
        if prev != Some(r.phase.as_str()) {
            k = 0;
            prev = Some(r.phase.as_str());
        } else {
            k += 1;
        }
        if r.phase == "gap" || k < skip_rows {
            continue;
        }
        match blocks.iter_mut().find(|(p, _)| *p == r.phase) {
            Some((_, b)) => b.push(r),
            None => blocks.push((r.phase.clone(), vec![r])),
        }
    }
    let clk = core_ids(&rows, "clock");
    let eff = core_ids(&rows, "eff_clock");
    let vid = core_ids(&rows, "vid");
    let col = |b: &[&Row], id: &str| -> Vec<f64> { b.iter().filter_map(|r| r.v.get(id).copied()).collect() };
    let per_row_max = |b: &[&Row], ids: &[u32], suffix: &str| -> Vec<f64> {
        b.iter().filter_map(|r| max(&ids.iter().filter_map(|c| r.v.get(&format!("cpu.core.{c}.{suffix}")).copied()).collect::<Vec<_>>())).collect()
    };
    let per_row_mean = |b: &[&Row], ids: &[u32], suffix: &str| -> Vec<f64> {
        b.iter().filter_map(|r| mean(&ids.iter().filter_map(|c| r.v.get(&format!("cpu.core.{c}.{suffix}")).copied()).collect::<Vec<_>>())).collect()
    };

    let mut phases = Vec::new();
    for (p, b) in &blocks {
        if p.starts_with("core") && p[4..].chars().all(|c| c.is_ascii_digit()) && p.len() > 4 {
            continue;
        }
        let vcore = col(b, "cpu.vcore");
        let tctl = col(b, "cpu.tctl");
        phases.push(json!({
            "phase": p, "n": b.len(),
            "vcore_mean": opt(mean(&vcore)), "vcore_max": opt(max(&vcore)),
            "vid_mean": opt(mean(&col(b, "cpu.vid"))),
            "top_clock_mhz": opt(mean(&per_row_max(b, &clk, "clock"))),
            "max_eff_mhz": opt(mean(&per_row_max(b, &eff, "eff_clock"))),
            "avg_eff_mhz": opt(mean(&per_row_mean(b, &eff, "eff_clock"))),
            "tctl_mean": opt(mean(&tctl)), "tctl_max": opt(max(&tctl)),
            "power_w": opt(mean(&col(b, "cpu.package_power"))),
        }));
    }

    let mut per_core = Vec::new();
    for (p, b) in &blocks {
        let Some(c) = p.strip_prefix("core").and_then(|n| n.parse::<u32>().ok()) else { continue };
        let vid_col = if vid.contains(&c) { format!("cpu.core.{c}.vid") } else { "cpu.vid".to_string() };
        per_core.push(json!({
            "core": c,
            "eff_mhz": opt(mean(&col(b, &format!("cpu.core.{c}.eff_clock")))),
            "clock_mhz": opt(mean(&col(b, &format!("cpu.core.{c}.clock")))),
            "vid": opt(mean(&col(b, &vid_col))),
            "vcore": opt(mean(&col(b, "cpu.vcore"))),
            "tctl_max": opt(max(&col(b, "cpu.tctl"))),
            "power_w": opt(mean(&col(b, "cpu.package_power"))),
        }));
    }
    per_core.sort_by_key(|v| v["core"].as_u64());

    // Rail voltage states over idle + burst phases, in 0.05 V buckets.
    let lb: Vec<&Row> = blocks.iter().filter(|(p, _)| p.starts_with("idle") || p.starts_with("burst")).flat_map(|(_, b)| b.iter().copied()).collect();
    let mut buckets: BTreeMap<i64, Vec<&Row>> = BTreeMap::new();
    for r in &lb {
        if let Some(v) = r.v.get("cpu.vcore") {
            buckets.entry((v * 20.0).floor() as i64).or_default().push(r);
        }
    }
    let rail_states: Vec<Value> = buckets
        .iter()
        .map(|(k, g)| {
            json!({
                "from_v": *k as f64 / 20.0, "to_v": *k as f64 / 20.0 + 0.05,
                "share": opt(Some(g.len() as f64 / lb.len() as f64)),
                "tctl_mean": opt(mean(&col(g, "cpu.tctl"))),
                "max_eff_mhz": opt(mean(&per_row_max(g, &eff, "eff_clock"))),
                "power_w": opt(mean(&col(g, "cpu.package_power"))),
            })
        })
        .collect();

    // Which core asks for the highest VID while idle (needs per-core VID columns).
    let mut idle_vid: Vec<Value> = Vec::new();
    if !vid.is_empty() {
        let ib: Vec<&Row> = blocks.iter().filter(|(p, _)| p == "idle" || p == "idle-end").flat_map(|(_, b)| b.iter().copied()).collect();
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for r in &ib {
            let best = vid.iter().filter_map(|c| r.v.get(&format!("cpu.core.{c}.vid")).map(|v| (*c, *v))).fold(None::<(u32, f64)>, |a, x| match a {
                Some(m) if m.1 >= x.1 => Some(m),
                _ => Some(x),
            });
            if let Some((c, _)) = best {
                *counts.entry(c).or_default() += 1;
            }
        }
        let mut v: Vec<(u32, usize)> = counts.into_iter().collect();
        v.sort_by_key(|x| std::cmp::Reverse(x.1));
        idle_vid = v.into_iter().map(|(c, n)| json!({"core": c, "share": opt(Some(n as f64 / ib.len() as f64))})).collect();
    }

    json!({ "phases": phases, "per_core": per_core, "rail_states": rail_states, "idle_highest_vid": idle_vid, "rows": rows.len() })
}

fn f(v: &Value, k: &str, prec: usize) -> String {
    v[k].as_f64().map(|x| format!("{:.*}", prec, x)).unwrap_or_else(|| "-".into())
}

/// The analysis as the markdown tables `vmap-analyze.ps1` printed.
pub fn to_markdown(a: &Value) -> String {
    let mut s = String::from("## Per phase (mean; max in brackets)\n\n| phase | n | VDD V | VID V | top clk MHz | max eff MHz | avg eff MHz | Tctl C | PPT W |\n|---|---|---|---|---|---|---|---|---|\n");
    for p in a["phases"].as_array().into_iter().flatten() {
        s += &format!(
            "| {} | {} | {} [{}] | {} | {} | {} | {} | {} [{}] | {} |\n",
            p["phase"].as_str().unwrap_or("?"), p["n"], f(p, "vcore_mean", 3), f(p, "vcore_max", 3), f(p, "vid_mean", 3),
            f(p, "top_clock_mhz", 0), f(p, "max_eff_mhz", 0), f(p, "avg_eff_mhz", 0), f(p, "tctl_mean", 1), f(p, "tctl_max", 1), f(p, "power_w", 0)
        );
    }
    if !a["per_core"].as_array().map(|v| v.is_empty()).unwrap_or(true) {
        s += "\n## Each core loaded alone (1 thread pinned)\n\n| core | eff MHz | clk MHz | VID V | VDD V | Tctl max C | PPT W |\n|---|---|---|---|---|---|---|\n";
        for p in a["per_core"].as_array().unwrap() {
            s += &format!("| {} | {} | {} | {} | {} | {} | {} |\n", p["core"], f(p, "eff_mhz", 0), f(p, "clock_mhz", 0), f(p, "vid", 3), f(p, "vcore", 3), f(p, "tctl_max", 1), f(p, "power_w", 1));
        }
    }
    if !a["rail_states"].as_array().map(|v| v.is_empty()).unwrap_or(true) {
        s += "\n## Rail voltage states over idle + burst phases (share of samples)\n\n";
        for p in a["rail_states"].as_array().unwrap() {
            s += &format!(
                "{:.2}-{:.2} V : {:>4.0}%  Tctl {} C  max eff {} MHz  PPT {} W\n",
                p["from_v"].as_f64().unwrap_or(0.0), p["to_v"].as_f64().unwrap_or(0.0), p["share"].as_f64().unwrap_or(0.0) * 100.0,
                f(p, "tctl_mean", 1), f(p, "max_eff_mhz", 0), f(p, "power_w", 0)
            );
        }
    }
    if !a["idle_highest_vid"].as_array().map(|v| v.is_empty()).unwrap_or(true) {
        s += "\n## Idle: which core asks for the highest VID (share of idle samples)\n\n";
        for p in a["idle_highest_vid"].as_array().unwrap() {
            s += &format!("core {}: {:.0}%\n", p["core"], p["share"].as_f64().unwrap_or(0.0) * 100.0);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use cb_types::Reading;

    fn snap(vcore: f64, tctl: f64, eff: [f64; 2], vid: [f64; 2]) -> Snapshot {
        let mut readings = vec![
            Reading { id: "cpu.vcore".into(), label: "".into(), group: "".into(), unit: "V".into(), value: vcore, core: None, device: None, integrated: None, source: None },
            Reading { id: "cpu.tctl".into(), label: "".into(), group: "".into(), unit: "C".into(), value: tctl, core: None, device: None, integrated: None, source: None },
            Reading { id: "cpu.package_power".into(), label: "".into(), group: "".into(), unit: "W".into(), value: 55.0, core: None, device: None, integrated: None, source: None },
        ];
        for c in 0..2u32 {
            readings.push(Reading { id: format!("cpu.core.{c}.eff_clock"), label: "".into(), group: "".into(), unit: "MHz".into(), value: eff[c as usize], core: Some(c), device: None, integrated: None, source: None });
            readings.push(Reading { id: format!("cpu.core.{c}.clock"), label: "".into(), group: "".into(), unit: "MHz".into(), value: eff[c as usize] + 10.0, core: Some(c), device: None, integrated: None, source: None });
            readings.push(Reading { id: format!("cpu.core.{c}.vid"), label: "".into(), group: "".into(), unit: "V".into(), value: vid[c as usize], core: Some(c), device: None, integrated: None, source: None });
        }
        Snapshot { ts: "2026-11-30T22:19:00+07:00".into(), readings }
    }

    #[test]
    fn recorder_and_analysis_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let mut rec = CsvRecorder::create(dir.path(), "C9").unwrap();
        // idle: 5 rows (first 2 skipped), vcore 0.99; gap: ignored; load: vcore 1.3; core1 alone
        for _ in 0..5 {
            rec.record("idle", &snap(0.99, 45.0, [300.0, 200.0], [1.1, 0.9])).unwrap();
        }
        for _ in 0..3 {
            rec.record("gap", &snap(1.0, 99.0, [0.0, 0.0], [0.0, 0.0])).unwrap();
        }
        for _ in 0..6 {
            rec.record("load-2T", &snap(1.3, 70.0, [5000.0, 5100.0], [1.3, 1.25])).unwrap();
        }
        for _ in 0..5 {
            rec.record("core1", &snap(1.25, 60.0, [100.0, 5200.0], [0.9, 1.3])).unwrap();
        }
        let csv = std::fs::read_to_string(rec.path()).unwrap();
        assert!(csv.starts_with("time,phase,cpu.vcore,cpu.tctl,"), "{}", csv.lines().next().unwrap());
        assert_eq!(csv.lines().count(), 1 + 5 + 3 + 6 + 5);

        let a = analyze(&csv, 2);
        let phases = a["phases"].as_array().unwrap();
        let names: Vec<_> = phases.iter().map(|p| p["phase"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["idle", "load-2T"], "gap and core blocks are not phase rows");
        assert_eq!(phases[0]["n"], 3);
        assert_eq!(phases[0]["vcore_mean"], 0.99);
        assert_eq!(phases[0]["max_eff_mhz"], 300.0);
        assert_eq!(phases[0]["avg_eff_mhz"], 250.0);
        assert_eq!(phases[1]["n"], 4);
        assert_eq!(phases[1]["top_clock_mhz"], 5110.0);
        assert_eq!(phases[1]["tctl_max"], 70.0);
        let pc = a["per_core"].as_array().unwrap();
        assert_eq!(pc.len(), 1);
        assert_eq!(pc[0]["core"], 1);
        assert_eq!(pc[0]["eff_mhz"], 5200.0);
        assert_eq!(pc[0]["vid"], 1.3, "per-core VID column used");
        // idle rail state: all idle rows sit in the 0.95-1.00 V bucket
        let rs = a["rail_states"].as_array().unwrap();
        assert_eq!(rs.len(), 1);
        assert_eq!(rs[0]["share"], 1.0);
        // core 0 asks for the highest VID while idle
        assert_eq!(a["idle_highest_vid"][0]["core"], 0);
        let md = to_markdown(&a);
        assert!(md.contains("| idle | 3 | 0.990 [0.990]"), "{md}");
        assert!(md.contains("## Each core loaded alone"));
    }

    #[test]
    fn missing_sensors_leave_empty_cells_and_nulls() {
        let dir = tempfile::tempdir().unwrap();
        let mut rec = CsvRecorder::create(dir.path(), "X").unwrap();
        rec.record("idle", &snap(1.0, 40.0, [1.0, 2.0], [1.0, 1.0])).unwrap();
        let mut s2 = snap(1.0, 41.0, [1.0, 2.0], [1.0, 1.0]);
        s2.readings.retain(|r| r.id != "cpu.tctl");
        rec.record("idle", &s2).unwrap();
        rec.record("idle", &s2).unwrap();
        let csv = std::fs::read_to_string(rec.path()).unwrap();
        let a = analyze(&csv, 0);
        assert_eq!(a["phases"][0]["n"], 3);
        assert_eq!(a["phases"][0]["tctl_mean"], 40.0, "rows without the sensor do not count as zero");
    }
}
