//! Compare radar scan timing only, independent of track association and lead selection.
use openpilot_radard::trajectory_cutin::history::Track;
use std::io::{self, BufRead, Read};
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut input = io::stdin().lock();
    let mut frame = [0u8; 21];
    let mut track = Track::new(0);
    let (mut rows, mut corner, mut stale, mut repeat, mut resets, mut mismatches) =
        (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut frame)?;
        let stamp = u64::from_le_bytes(frame[0..8].try_into()?);
        let ns = u64::from_le_bytes(frame[8..16].try_into()?);
        if frame[16..].iter().any(|&b| b > 1) || (rows == 0 && frame[16] != 1) {
            return Err("invalid scan sample".into());
        }
        if frame[16] != 0 {
            track.reset(0);
        }
        let time = stamp as f64 * 1e-9;
        let fresh = Track::timely_scan(time, ns);
        let continuous = track.continuous_scan(Some(ns));
        if fresh && !continuous {
            track.reset(0);
            resets += 1;
        }
        let before = track.last_corner_ns;
        if fresh {
            track.observe_scan(time, Some(ns));
        }
        let advanced = track.last_corner_ns != before;
        rows += 1;
        corner += u64::from(frame[17] != 0);
        stale += u64::from(!fresh);
        repeat += u64::from(fresh && !advanced);
        mismatches += u64::from(
            [fresh, continuous, advanced] != [frame[18] != 0, frame[19] != 0, frame[20] != 0],
        );
    }
    println!(
        "{}",
        serde_json::json!({"scan_rows":rows,"with_corner235":corner,"stale":stale,"repeat":repeat,"resets":resets,"mismatches":mismatches})
    );
    if rows == 0 || mismatches != 0 {
        return Err("empty or mismatched scan reference".into());
    }
    Ok(())
}
