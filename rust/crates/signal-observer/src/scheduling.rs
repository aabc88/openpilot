//! Apply source scheduling to all currently existing observer threads.
use rustix::{
    process::{setpriority_process, Pid},
    thread::{sched_getaffinity, sched_setaffinity, CpuSet},
};
use std::{fs, io};
#[allow(unsafe_code)]
fn set_other(tid: i32) -> io::Result<()> {
    // SAFETY: GNU/MUSL sched_param contains only C integers, integer timespecs,
    // and reserved storage; all-zero is valid for every field.
    let mut param: libc::sched_param = unsafe { std::mem::zeroed() };
    param.sched_priority = 0;
    // SAFETY: tid is a parsed positive Linux task ID; the initialized parameter
    // is borrowed for this synchronous syscall and contains no pointers.
    if unsafe { libc::sched_setscheduler(tid, libc::SCHED_OTHER, &param) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn select_little_cores(current: &CpuSet) -> io::Result<CpuSet> {
    // Keep the nice-19 signal observer off core 3 (pandad CAN/SPI) when cores 0..2 are permitted.
    let mut allowed = CpuSet::new();
    for core in 0..3 {
        if current.is_set(core) {
            allowed.set(core);
        }
    }
    if (0..3).any(|core| allowed.is_set(core)) {
        return Ok(allowed);
    }
    if current.is_set(3) {
        allowed.set(3);
        return Ok(allowed);
    }
    Err(io::Error::other(
        "no permitted little CPU for signal observer",
    ))
}

pub fn configure() -> io::Result<()> {
    let current = sched_getaffinity(None)?;
    let little = select_little_cores(&current)?;
    for task in fs::read_dir("/proc/self/task")? {
        let tid = task?
            .file_name()
            .to_string_lossy()
            .parse::<i32>()
            .map_err(io::Error::other)?;
        let pid = Pid::from_raw(tid).ok_or_else(|| io::Error::other("invalid task ID"))?;
        let apply = || -> io::Result<()> {
            sched_setaffinity(Some(pid), &little)?;
            set_other(tid)?;
            setpriority_process(Some(pid), 19)?;
            Ok(())
        };
        if let Err(error) = apply() {
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_of(cores: &[usize]) -> CpuSet {
        let mut set = CpuSet::new();
        for &core in cores {
            set.set(core);
        }
        set
    }

    #[test]
    fn select_little_cores_prefers_zero_to_two_and_falls_back_to_three() {
        let all = select_little_cores(&set_of(&[0, 1, 2, 3, 4, 5, 6, 7])).unwrap();
        assert!(all.is_set(0) && all.is_set(1) && all.is_set(2));
        assert!(!all.is_set(3) && !all.is_set(4));

        let partial = select_little_cores(&set_of(&[1, 3, 5])).unwrap();
        assert!(!partial.is_set(0) && partial.is_set(1) && !partial.is_set(2));
        assert!(!partial.is_set(3) && !partial.is_set(5));

        let fallback = select_little_cores(&set_of(&[3, 4, 5])).unwrap();
        assert!(!fallback.is_set(0) && !fallback.is_set(1) && !fallback.is_set(2));
        assert!(fallback.is_set(3) && !fallback.is_set(4));

        assert!(select_little_cores(&set_of(&[4, 5, 6, 7])).is_err());
        assert!(select_little_cores(&CpuSet::new()).is_err());
    }
}
