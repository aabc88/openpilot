//! Standalone C4 model policy library. No files, device handles or global mutable state.
//! Compiled separately from the all-Rust daemon so the Python manager can keep its IPC.
#![deny(unsafe_op_in_unsafe_fn)]
mod numpy_exp;
use std::ffi::{c_char, CStr};

#[no_mangle]
pub extern "C" fn ssikssik_model_abi() -> u32 {
    1
}

// SAFETY: all non-null pointers are live, NUL-terminated Python bytes for this call.
unsafe fn string<'a>(s: *const c_char) -> Option<&'a [u8]> {
    if s.is_null() {
        None
    } else {
        Some(unsafe { CStr::from_ptr(s) }.to_bytes())
    }
}

/// The caller supplies the current catalog, including local additions. A boot
/// record may only be used on the boot for which it was frozen.
/// # Safety
/// All non-null arguments must point to NUL-terminated, immutable bytes.
#[no_mangle]
pub unsafe extern "C" fn ssikssik_choice(
    key: *const c_char,
    catalog: *const c_char,
    saved: *const c_char,
    current: *const c_char,
) -> isize {
    let (Some(key), Some(catalog)) = (unsafe { string(key) }, unsafe { string(catalog) }) else {
        return -1;
    };
    if key.is_empty() || (!current.is_null() && unsafe { string(saved) != string(current) }) {
        return -1;
    }
    // Return an index into the same immutable catalog snapshot, or the default slot.
    catalog
        .split(|&c| c == b'\n')
        .position(|entry| entry == key)
        .map_or(-1, |i| i as isize)
}

/// Offroad or parked updates, a drive edge, and a manager restart are different events.
/// Return 0 to hold, 1 to check a request, 2 to check its boot before publishing.
#[no_mangle]
pub extern "C" fn ssikssik_drive(previous: i32, started: bool, parked: bool) -> u32 {
    if started && !parked && previous == 1 {
        0
    } else if started && !parked && previous < 0 {
        2
    } else {
        1
    }
}

/// # Safety
/// Both pointers follow the same string contract as ssikssik_choice.
#[no_mangle]
pub unsafe extern "C" fn ssikssik_new_boot(origin: *const c_char, boot: *const c_char) -> bool {
    let (Some(a), Some(b)) = (unsafe { string(origin) }, unsafe { string(boot) }) else {
        return false;
    };
    !a.is_empty() && a != b && a != b"desktop" && b != b"desktop"
}

#[no_mangle]
pub extern "C" fn ssikssik_schedule(known: bool, usb: bool, offroad: bool, onroad: bool) -> bool {
    known && usb && (offroad || onroad)
}

fn exp(x: f32) -> f32 {
    numpy_exp::exp(x.min(11.0))
}

fn softmax(row: &mut [f32]) {
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    for x in row.iter_mut() {
        *x = exp(*x - max);
    }
    // NumPy's float32 sum switches to pairwise accumulation at eight values.
    let sum = if let [a, b, c, d, e, f, g, h] = &*row {
        ((a + b) + (c + d)) + ((e + f) + (g + h))
    } else {
        row.iter().sum()
    };
    for x in row {
        *x /= sum;
    }
}

fn normal(row: &mut [f32]) {
    let n = row.len() / 2;
    for x in &mut row[n..] {
        *x = exp(*x);
    }
}

// The original parser normalizes logits in place and, for a five-way plan,
// reorders the input means, but leaves its log standard deviations untouched.
// Keep that distinction for SEND_RAW_PRED and held Jetlink frames.
fn mixture<const N: usize, const K: usize, const W: usize>(raw: &mut [f32], out: &mut [f32]) {
    let stride = 2 * W + K;
    let (weights, rest) = out.split_at_mut(N * K);
    let (means, rest) = rest.split_at_mut(N * W);
    let (stds, rest) = rest.split_at_mut(N * W);
    let (chosen, sigma) = rest.split_at_mut(K * W);
    let mut order: [usize; N] = std::array::from_fn(|i| i);
    for h in 0..K {
        let mut scores: [f32; N] = std::array::from_fn(|i| raw[i * stride + 2 * W + h]);
        softmax(&mut scores);
        for (row, s) in raw.chunks_exact_mut(stride).zip(scores) {
            row[2 * W + h] = s;
        }
    }
    if K == 1 {
        // argsort(...)[::-1] reverses equal indices as well.
        order.sort_unstable_by(|&i, &j| {
            raw[j * stride + 2 * W]
                .total_cmp(&raw[i * stride + 2 * W])
                .then(j.cmp(&i))
        });
    }
    for (dst, src) in order.into_iter().enumerate() {
        let row = &raw[src * stride..(src + 1) * stride];
        weights[dst * K..(dst + 1) * K].copy_from_slice(&row[2 * W..]);
        means[dst * W..(dst + 1) * W].copy_from_slice(&row[..W]);
        for i in 0..W {
            stds[dst * W + i] = exp(row[W + i]);
        }
    }
    if K == 1 {
        for (row, mu) in raw.chunks_exact_mut(stride).zip(means.chunks_exact(W)) {
            row[..W].copy_from_slice(mu);
        }
    }
    for h in 0..K {
        let mut best = 0;
        for i in 1..N {
            if weights[i * K + h] >= weights[best * K + h] {
                best = i;
            }
        }
        chosen[h * W..(h + 1) * W].copy_from_slice(&means[best * W..(best + 1) * W]);
        sigma[h * W..(h + 1) * W].copy_from_slice(&stds[best * W..(best + 1) * W]);
    }
}

fn decode(data: &mut [f32], lead: usize, plan: usize, curvature: bool) -> bool {
    if !matches!(lead, 102 | 144) || !matches!(plan, 990 | 4955) || (curvature && plan != 4955) {
        return false;
    }
    let raw = 928 + lead + plan + if curvature { 2 } else { 0 };
    let lead_extra = if lead == 102 { 102 + 144 } else { 0 };
    let plan_extra = if plan == 4955 { 4955 + 990 } else { 0 };
    if data.len() != raw + lead_extra + plan_extra || !data[..raw].iter().all(|v| v.is_finite()) {
        return false;
    }
    let (fields, extra) = data.split_at_mut(raw);
    let (leads, plans) = extra.split_at_mut(lead_extra);
    let mut rest = fields;
    // pose, wide calibration, road transform, lanes and road edges
    for n in [12, 6, 12, 528, 264] {
        let (block, next) = rest.split_at_mut(n);
        normal(block);
        rest = next;
    }
    // lane probabilities, metadata and lead probabilities
    let (prob, rest) = rest.split_at_mut(8 + 55 + 3);
    for x in prob {
        *x = 1.0 / (1.0 + exp(-*x));
    }
    // four future desire distributions, then the current one
    let (desires, rest) = rest.split_at_mut(32 + 8);
    for row in desires.chunks_exact_mut(8) {
        softmax(row);
    }
    let (lead_data, rest) = rest.split_at_mut(lead);
    let (plan_data, curvature_data) = rest.split_at_mut(plan);
    if lead == 102 {
        mixture::<2, 3, 24>(lead_data, leads);
    } else {
        normal(lead_data);
    }
    if plan == 4955 {
        mixture::<5, 1, 495>(plan_data, plans);
    } else {
        normal(plan_data);
    }
    if curvature {
        normal(curvature_data);
    }
    true
}

/// # Safety
/// The caller must pass one exclusive, initialized, aligned float32 array of
/// exactly len elements. No references survive the call.
#[no_mangle]
pub unsafe extern "C" fn ssikssik_decode(
    data: *mut f32,
    len: usize,
    lead: usize,
    plan: usize,
    curvature: bool,
) -> bool {
    if data.is_null() || !data.is_aligned() || len > 16384 {
        return false;
    }
    decode(
        unsafe { std::slice::from_raw_parts_mut(data, len) },
        lead,
        plan,
        curvature,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_exact_entry_on_this_boot() {
        let pick = |key: &CStr, saved: &CStr| unsafe {
            ssikssik_choice(
                key.as_ptr(),
                c"cd210\nspringbock\ndtr6".as_ptr(),
                saved.as_ptr(),
                c"now".as_ptr(),
            )
        };
        assert_eq!(pick(c"springbock", c"now"), 1);
        assert_eq!(pick(c"spring", c"now"), -1);
        assert_eq!(pick(c"dtr6", c"previous"), -1);
        assert_eq!(pick(c"cd210", c"now"), 0);
    }

    #[test]
    fn restart_does_not_publish_during_a_drive() {
        assert_eq!(ssikssik_drive(-1, true, false), 2);
        assert_eq!(ssikssik_drive(1, true, false), 0);
        assert_eq!(ssikssik_drive(0, true, false), 1);
        assert_eq!(ssikssik_drive(1, true, true), 1);
        assert_eq!(ssikssik_drive(1, false, false), 1);
        assert!(!unsafe { ssikssik_new_boot(c"same".as_ptr(), c"same".as_ptr()) });
        assert!(unsafe { ssikssik_new_boot(c"old".as_ptr(), c"new".as_ptr()) });
    }

    #[test]
    fn reject_bad_layout_before_writing() {
        let mut raw = vec![0.; 2062];
        assert!(decode(&mut raw, 144, 990, false));
        assert!(!decode(&mut raw, 144, 990, true));
        assert!(!decode(&mut raw, usize::MAX, 990, false));
        raw[0] = f32::NAN;
        assert!(!decode(&mut raw, 144, 990, false));
    }

    #[test]
    fn tied_plan_sorts_then_selects_last() {
        let mut raw = vec![0.; 4955];
        for i in 0..5 {
            raw[i * 991] = i as f32;
        }
        let mut out = vec![0.; 5945];
        mixture::<5, 1, 495>(&mut raw, &mut out);
        assert_eq!(raw[0], 4.);
        assert_eq!(out[4955], 0.);
        assert_eq!(out[4955 + 495], 1.);
    }
}
