use std::fmt::Write as _;

use crate::bench::Row;
use crate::R;

/// The console line printed for one finished case.
pub(crate) fn console_line(r: &Row) {
    println!(
                "{:<11} read {:>3.0}%  dirty {:>5.1}%  sync {:>7.2} ms  copy(gpu) {:>6.2} ms  seq {:>7.2} ms ({:>6.1} GB/s)  chase {:>7.2} ms ({:>7.1} M loads/s)  frame {:>7.2} ms (p90 {:>7.2})  {}  lat {:>7.1} ns",
                r.strat.name(),
                r.read_fraction * 100.0,
                r.dirty * 100.0,
                r.cpu_sync_ms,
                r.gpu_copy_ms,
                r.seq_ms,
                r.seq_gbs,
                r.chase_ms,
                r.chase_mloads,
                r.frame_ms,
                r.frame_p90_ms,
                if r.verified { "ok" } else { "VERIFY FAILED" },
                r.lat_ns
    );
}

/// Writes `<out_dir>/<adapter tag>_<unix time>.csv` and `.md`; returns the common path prefix.
pub(crate) fn write_results(out_dir: &str, name: &str, info: &str, rows: &[Row]) -> R<String> {
    std::fs::create_dir_all(out_dir)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let tag: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = format!("{}/{}_{}", out_dir, tag, stamp);

    let mut csv = String::from("strategy,dirty,cpu_write_ms,cpu_sync_ms,gpu_copy_ms,seq_ms,seq_gbs,chase_ms,chase_mloads_per_s,frame_ms,frame_p90_ms,synced_mib,extra_mib,verified,lat_ns,read_fraction\n");
    let mut md = String::new();
    let _ = writeln!(md, "# d3d12-hostmem-bench results\n\n```\n{info}```\n");
    let _ = writeln!(md, "| strategy | read | dirty | CPU sync ms | GPU copy ms | seq read ms | seq GB/s | chase ms | chase M loads/s | frame ms (median) | frame ms (p90) | synced MiB | extra MiB | check | lat ns |");
    let _ = writeln!(
        md,
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|---:|"
    );
    for r in rows {
        let _ = writeln!(
            csv,
            "{},{},{:.4},{:.4},{:.4},{:.4},{:.3},{:.4},{:.2},{:.4},{:.4},{:.2},{:.0},{},{:.2},{}",
            r.strat.name(),
            r.dirty,
            r.cpu_write_ms,
            r.cpu_sync_ms,
            r.gpu_copy_ms,
            r.seq_ms,
            r.seq_gbs,
            r.chase_ms,
            r.chase_mloads,
            r.frame_ms,
            r.frame_p90_ms,
            r.synced_mib,
            r.extra_mib,
            r.verified,
            r.lat_ns,
            r.read_fraction
        );
        let _ = writeln!(
            md,
            "| {} | {:.0}% | {:.0}% | {:.2} | {:.2} | {:.2} | {:.1} | {:.2} | {:.1} | {:.2} | {:.2} | {:.1} | {:.0} | {} | {:.1} |",
            r.strat.name(), r.read_fraction * 100.0, r.dirty * 100.0, r.cpu_sync_ms, r.gpu_copy_ms, r.seq_ms, r.seq_gbs,
            r.chase_ms, r.chase_mloads, r.frame_ms, r.frame_p90_ms, r.synced_mib, r.extra_mib,
            if r.verified { "ok" } else { "FAILED" },
            r.lat_ns
        );
    }
    std::fs::write(format!("{base}.csv"), csv)?;
    std::fs::write(format!("{base}.md"), md)?;
    Ok(base)
}
