//! CSV and Markdown output: one row per case x SNR x modem x pacing; one
//! Markdown table per scenario group, every modem side by side, each V5
//! modem flagged when it does worse than the oracle.

use std::fmt::Write as _;

use crate::pacing::Outcome;

/// Id of the reference modem the others are compared with.
pub const ORACLE: &str = "oracle";
/// Pacing ids in report order.
pub const PACINGS: [&str; 2] = ["fast", "realtime"];

/// One measured run.
#[derive(Clone, Debug)]
pub struct Record {
    pub case_id: String,
    pub group: String,
    pub snr_db: f64,
    pub snr_measured_db: Option<f64>,
    pub modem: String,
    pub pacing: String,
    pub true_ppm: f64,
    /// Codewords the modem emitted in the burst.
    pub cw_sent: u32,
    pub audio_s: f64,
    pub outcome: Outcome,
}

fn opt(v: Option<f64>, prec: usize) -> String {
    v.map(|x| format!("{x:.prec$}")).unwrap_or_default()
}

/// CSV with a header line.
pub fn csv(records: &[Record]) -> String {
    let mut s = String::from(
        "case,group,snr_db,snr_measured_db,modem,pacing,entry_ok,file_ok,\
         entry_latency_s,cw_ok,cw_sent,k,lost_sessions,cpu_duty,max_lag_s,\
         applied_ppm,true_ppm,audio_s,decodes,unique_esi\n",
    );
    for r in records {
        let o = &r.outcome;
        let _ = writeln!(
            s,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{:.4},{},{},{},{:.2},{},{}",
            r.case_id,
            r.group,
            r.snr_db,
            opt(r.snr_measured_db, 2),
            r.modem,
            r.pacing,
            u8::from(o.entry_ok),
            u8::from(o.file_ok),
            opt(o.latency_s, 3),
            o.cw_ok,
            r.cw_sent,
            o.k.map(|k| k.to_string()).unwrap_or_default(),
            o.lost,
            o.duty,
            opt(o.max_lag_s, 3),
            opt(o.ppm, 2),
            r.true_ppm,
            r.audio_s,
            o.decodes,
            o.unique_esi.map(|u| u.to_string()).unwrap_or_default()
        );
    }
    s
}

/// Records of a CSV written by [`csv`] (older files without the
/// `unique_esi` column included).
pub fn read_csv(text: &str) -> Result<Vec<Record>, String> {
    let mut lines = text.lines();
    let head: Vec<&str> = lines.next().ok_or("empty CSV")?.split(',').collect();
    let col = |name: &str| head.iter().position(|h| *h == name);
    let need = |name: &str| col(name).ok_or(format!("CSV column {name} missing"));
    let idx = [
        "case",
        "group",
        "snr_db",
        "snr_measured_db",
        "modem",
        "pacing",
        "entry_ok",
        "file_ok",
        "entry_latency_s",
        "cw_ok",
        "cw_sent",
        "k",
        "lost_sessions",
        "cpu_duty",
        "max_lag_s",
        "applied_ppm",
        "true_ppm",
        "audio_s",
        "decodes",
    ]
    .map(need);
    let mut idx_ok = [0usize; 19];
    for (o, i) in idx_ok.iter_mut().zip(idx) {
        *o = i?;
    }
    let ue = col("unique_esi");
    let mut out = Vec::new();
    for (n, line) in lines.enumerate().filter(|(_, l)| !l.is_empty()) {
        let f: Vec<&str> = line.split(',').collect();
        let get = |i: usize| f.get(idx_ok[i]).copied().unwrap_or("");
        let num = |i: usize| -> Result<f64, String> {
            get(i)
                .parse()
                .map_err(|_| format!("CSV line {}: bad field {}", n + 2, get(i)))
        };
        let opt_num = |s: &str| s.parse::<f64>().ok();
        out.push(Record {
            case_id: get(0).to_string(),
            group: get(1).to_string(),
            snr_db: num(2)?,
            snr_measured_db: opt_num(get(3)),
            modem: get(4).to_string(),
            pacing: get(5).to_string(),
            true_ppm: num(16)?,
            cw_sent: num(10)? as u32,
            audio_s: num(17)?,
            outcome: Outcome {
                entry_ok: get(6) == "1",
                file_ok: get(7) == "1",
                latency_s: opt_num(get(8)),
                cw_ok: num(9)? as u32,
                k: opt_num(get(11)).map(|k| k as u32),
                unique_esi: ue.and_then(|i| f.get(i)).and_then(|s| s.parse().ok()),
                lost: num(12)? as u32,
                duty: num(13)?,
                max_lag_s: opt_num(get(14)),
                ppm: opt_num(get(15)),
                decodes: num(18)? as u32,
            },
        });
    }
    Ok(out)
}

/// Direction of a metric: is a larger value better?
#[derive(Clone, Copy)]
enum Better {
    Higher,
    Lower,
}

/// Unique ESIs over K. The oracle does not report unique ESIs: its
/// converged LDPC blocks (each at most one new ESI) give an upper bound.
fn esi_over_k(r: &Record) -> Option<(u32, u32)> {
    let o = &r.outcome;
    let u = if r.modem == ORACLE {
        Some(o.cw_ok)
    } else {
        o.unique_esi
    };
    Some((u?, o.k?))
}

/// Numeric value of each compared metric, in table column order.
fn metrics(r: &Record) -> [Option<f64>; 8] {
    let o = &r.outcome;
    [
        Some(f64::from(u8::from(o.entry_ok))),
        o.latency_s,
        Some(f64::from(o.cw_ok) / f64::from(r.cw_sent.max(1))),
        esi_over_k(r).map(|(u, k)| f64::from(u) / f64::from(k.max(1))),
        Some(f64::from(o.lost)),
        Some(o.duty),
        o.max_lag_s,
        o.ppm.map(|p| (p - r.true_ppm).abs()),
    ]
}

const METRIC_HEADERS: [&str; 8] = [
    "entry",
    "latency s",
    "CW ok / sent",
    "unique ESI / K",
    "lost",
    "CPU duty",
    "max lag s",
    "ppm applied (true)",
];
const METRIC_DIR: [Better; 8] = [
    Better::Higher,
    Better::Lower,
    Better::Higher,
    Better::Higher,
    Better::Lower,
    Better::Lower,
    Better::Lower,
    Better::Lower,
];

fn cell(r: &Record, i: usize) -> String {
    let o = &r.outcome;
    match i {
        0 => if o.entry_ok { "ok" } else { "no" }.into(),
        1 => opt(o.latency_s, 2),
        2 => format!("{}/{}", o.cw_ok, r.cw_sent),
        3 => match esi_over_k(r) {
            Some((u, k)) if r.modem == ORACLE => format!("≤{u}/{k}"),
            Some((u, k)) => format!("{u}/{k}"),
            None => String::new(),
        },
        4 => o.lost.to_string(),
        5 => format!("{:.3}", o.duty),
        6 => opt(o.max_lag_s, 2),
        _ => match o.ppm {
            Some(p) => format!("{p:+.1} ({:+.0})", r.true_ppm),
            None => format!("— ({:+.0})", r.true_ppm),
        },
    }
}

/// True when `v5` does worse than `reference` on metric `i`. A missing
/// value counts as worse when the reference has one (no entry, no
/// latency).
fn worse(i: usize, v5: Option<f64>, reference: Option<f64>) -> bool {
    match (v5, reference) {
        (None, Some(_)) => true,
        (Some(a), Some(b)) => match METRIC_DIR[i] {
            Better::Higher => a < b - 1e-9,
            Better::Lower => a > b + 1e-9,
        },
        _ => false,
    }
}

/// Header block written above the tables.
pub struct ReportHeader<'a> {
    pub title: &'a str,
    pub lines: Vec<String>,
}

/// Markdown report: header, metric definitions, one table per group.
pub fn markdown(
    header: &ReportHeader,
    modems: &[String],
    groups: &[(String, String)],
    case_titles: &[(String, String)],
    records: &[Record],
) -> String {
    let mut s = format!("# {}\n\n", header.title);
    for l in &header.lines {
        let _ = writeln!(s, "- {l}");
    }
    let _ = write!(
        s,
        "\nCells read `{}`; 🔴 marks a value worse than the oracle's. \
         An empty side means that modem did not run.\n\n",
        modems.join(" / ")
    );
    s.push_str(
        "- entry: at least one codeword decoded by the end of the capture.\n\
         - latency: signal start -> first codeword decoded. fast: shortest \
         capture prefix that decodes (audio time; V5: stream time of the \
         window that decoded it); realtime: wall time of the first result \
         holding a codeword.\n\
         - CW ok / sent: codewords decoded at the end of the capture / \
         codewords the modem emitted in the burst (not the K needed to \
         rebuild the file; K is in the CSV). The oracle counts every LDPC \
         block, DATA and header alike, on both sides; its emitted count is \
         measured by decoding the clean TX audio, which decodes them all.\n\
         - unique ESI / K: distinct RaptorQ ESIs collected / K (a file \
         needs about K). The oracle does not report ESIs: its converged \
         LDPC blocks are shown as an upper bound (≤).\n\
         - lost: sessions not recovered bit-exact at the end (0/1 per run).\n\
         - CPU duty: decode wall time / audio duration (V5: wall time of \
         every analysis window of the streaming worker).\n\
         - max lag: realtime only, worst delay between the end of a decoded \
         audio prefix (V5: window) and the moment its result is out.\n\
         - ppm: clock offset applied by the RX (median of its estimates), \
         true simulator value in brackets.\n",
    );
    let title_of = |id: &str| -> &str {
        case_titles
            .iter()
            .find(|(c, _)| c == id)
            .map(|(_, t)| t.as_str())
            .unwrap_or("")
    };
    for (gid, gtitle) in groups {
        let rows: Vec<&Record> = records.iter().filter(|r| &r.group == gid).collect();
        if rows.is_empty() {
            continue;
        }
        let _ = write!(s, "\n## {gid} — {gtitle}\n\n| case | SNR dB | pacing |");
        for h in METRIC_HEADERS {
            let _ = write!(s, " {h} |");
        }
        s.push_str("\n|---|---|---|");
        s.push_str(&"---|".repeat(METRIC_HEADERS.len()));
        s.push('\n');
        // Distinct (case, snr, pacing) keys in record order.
        let mut keys: Vec<(&str, f64, &str)> = Vec::new();
        for r in &rows {
            let k = (r.case_id.as_str(), r.snr_db, r.pacing.as_str());
            if !keys.contains(&k) {
                keys.push(k);
            }
        }
        for (case, snr, pacing) in keys {
            let find = |m: &str| {
                rows.iter().copied().find(|r| {
                    r.case_id == case && r.snr_db == snr && r.pacing == pacing && r.modem == m
                })
            };
            let reference = find(ORACLE);
            let mr = reference.map(metrics);
            let label = match title_of(case) {
                "" => case.to_string(),
                t => format!("{case} {t}"),
            };
            let _ = write!(s, "| {label} | {snr} | {pacing} |");
            for i in 0..METRIC_HEADERS.len() {
                let parts: Vec<String> = modems
                    .iter()
                    .map(|m| {
                        let r = find(m);
                        let v = r.map(|r| cell(r, i)).unwrap_or_default();
                        let flag = match (r.map(metrics), &mr) {
                            (Some(x), Some(y)) if m != ORACLE && worse(i, x[i], y[i]) => "🔴 ",
                            _ => "",
                        };
                        format!("{flag}{v}")
                    })
                    .collect();
                let _ = write!(s, " {} |", parts.join(" / ").trim_start());
            }
            s.push('\n');
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(modem: &str, entry: bool, latency: Option<f64>) -> Record {
        Record {
            case_id: "S1".into(),
            group: "S1".into(),
            snr_db: 20.0,
            snr_measured_db: Some(20.01),
            modem: modem.into(),
            pacing: "fast".into(),
            true_ppm: 0.0,
            cw_sent: 55,
            audio_s: 40.0,
            outcome: Outcome {
                entry_ok: entry,
                file_ok: entry,
                latency_s: latency,
                cw_ok: 50,
                k: Some(42),
                unique_esi: (modem != ORACLE).then_some(50),
                lost: u32::from(!entry),
                duty: 0.0125,
                max_lag_s: None,
                ppm: Some(0.4),
                decodes: 9,
            },
        }
    }

    #[test]
    fn csv_has_one_line_per_record() {
        let c = csv(&[rec("oracle", true, Some(1.234))]);
        let lines: Vec<&str> = c.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[1],
            "S1,S1,20,20.01,oracle,fast,1,1,1.234,50,55,42,0,0.0125,,0.40,0,40.00,9,"
        );
    }

    #[test]
    fn csv_reads_back() {
        let mut a = rec("v5", true, Some(1.5));
        a.outcome.max_lag_s = Some(0.25);
        let b = rec("oracle", false, None);
        let back = read_csv(&csv(&[a.clone(), b])).unwrap();
        assert_eq!(back.len(), 2);
        assert_eq!(back[0].outcome, a.outcome);
        assert_eq!(back[0].case_id, "S1");
        assert_eq!(back[1].outcome.latency_s, None);
        // Older files have no unique_esi column.
        let old = "case,group,snr_db,snr_measured_db,modem,pacing,entry_ok,file_ok,\
            entry_latency_s,cw_ok,cw_sent,k,lost_sessions,cpu_duty,max_lag_s,\
            applied_ppm,true_ppm,audio_s,decodes\n\
            S1,S1,10,10.00,oracle,fast,0,0,,0,169,,1,0.1479,,1.44,0,70.44,1\n";
        let r = read_csv(old).unwrap();
        assert_eq!(r[0].outcome.unique_esi, None);
        assert_eq!(r[0].cw_sent, 169);
    }

    #[test]
    fn markdown_flags_v5_only_when_worse() {
        let header = ReportHeader {
            title: "t",
            lines: vec![],
        };
        let groups = [("S1".to_string(), "clean".to_string())];
        let titles = [("S1".to_string(), String::new())];
        let modems = ["v5".to_string(), "oracle".to_string()];
        let only_ref = markdown(
            &header,
            &modems,
            &groups,
            &titles,
            &[rec("oracle", true, Some(1.0))],
        );
        assert!(only_ref.contains("| S1 | 20 | fast | / ok | / 1.00 | / 50/55 |"));
        assert_eq!(only_ref.matches("🔴").count(), 1, "legend only");
        let worse_v5 = markdown(
            &header,
            &modems,
            &groups,
            &titles,
            &[rec("v5", false, None), rec("oracle", true, Some(1.0))],
        );
        assert!(worse_v5.contains("🔴 no / ok"));
        assert!(worse_v5.contains("🔴  / 1.00"));
        let better_v5 = markdown(
            &header,
            &modems,
            &groups,
            &titles,
            &[rec("v5", true, Some(0.5)), rec("oracle", true, Some(1.0))],
        );
        assert_eq!(better_v5.matches("🔴").count(), 1, "legend only");
    }
}
