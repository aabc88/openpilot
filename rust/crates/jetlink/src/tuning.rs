//! AGNOS UDC and VM/socket sysctl tuning while Jetlink holds the USB-C port.
//! Mirrors `jetlink-root.sh` (`cmd_udc`, `cmd_vm`) and `owner.py` (`release_tuning`).
use std::{
    collections::BTreeSet,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub const PE_COMPLIANCE: &str = "/sys/module/policy_engine/parameters/usb_compliance_mode";
pub const UDC_GLUE_COMPLIANCE: &str = "/sys/devices/platform/soc/a600000.ssusb/usb_compliance_mode";
pub const FFS_LOG_OFF: &str = "/sys/kernel/debug/ipc_logging/f_fs/log_disable";
pub const PROC_SYS: &str = "/proc/sys";
pub const SYSCTL_PREV: &str = "/dev/shm/jetlink-sysctl-prev";

pub const VM_SYSCTLS: [(&str, &str); 5] = [
    ("vm.dirty_bytes", "16777216"),
    ("vm.dirty_background_bytes", "8388608"),
    ("vm.extra_free_kbytes", "32768"),
    ("net.core.wmem_max", "4194304"),
    ("net.core.rmem_max", "4194304"),
];

#[derive(Debug, Clone)]
pub struct Paths {
    pub pe_compliance: PathBuf,
    pub udc_glue_compliance: PathBuf,
    pub ffs_log_off: PathBuf,
    pub proc_sys: PathBuf,
    pub sysctl_prev: PathBuf,
}

impl Paths {
    pub fn device() -> Self {
        Self {
            pe_compliance: PathBuf::from(PE_COMPLIANCE),
            udc_glue_compliance: PathBuf::from(UDC_GLUE_COMPLIANCE),
            ffs_log_off: PathBuf::from(FFS_LOG_OFF),
            proc_sys: PathBuf::from(PROC_SYS),
            sysctl_prev: PathBuf::from(SYSCTL_PREV),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub applied: usize,
    pub errors: Vec<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

fn put(path: &Path, value: &str, report: &mut Report) {
    match fs::write(path, format!("{value}\n")) {
        Ok(()) => report.applied += 1,
        Err(error) => report
            .errors
            .push(format!("could not write {}={value}: {error}", path.display())),
    }
}

fn sysctl_path(proc_sys: &Path, key: &str) -> PathBuf {
    let mut path = proc_sys.to_path_buf();
    for segment in key.split('.') {
        path.push(segment);
    }
    path
}

fn valid_restore_key(key: &str) -> bool {
    let Some(rest) = key
        .strip_prefix("vm.")
        .or_else(|| key.strip_prefix("net.core."))
    else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn valid_restore_value(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn read_prev_record(path: &Path) -> io::Result<Option<String>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => fs::read_to_string(path).map(Some),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "sysctl record path is not a regular file",
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn append_prev_record(path: &Path, text: &str) -> io::Result<()> {
    let flags = i32::try_from(rustix::fs::OFlags::NOFOLLOW.bits())
        .map_err(|_| io::Error::other("unsupported NOFOLLOW flag"))?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o644)
        .custom_flags(flags)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
    Ok(())
}

pub fn udc_apply(paths: &Paths) -> Report {
    let mut report = Report::default();
    put(&paths.pe_compliance, "Y", &mut report);
    put(&paths.udc_glue_compliance, "Y", &mut report);
    put(&paths.ffs_log_off, "1", &mut report);
    report
}

pub fn udc_restore(paths: &Paths) -> Report {
    let mut report = Report::default();
    put(&paths.pe_compliance, "N", &mut report);
    put(&paths.udc_glue_compliance, "N", &mut report);
    put(&paths.ffs_log_off, "0", &mut report);
    report
}

pub fn vm_apply(paths: &Paths) -> Report {
    let mut report = Report::default();
    let existing = match read_prev_record(&paths.sysctl_prev) {
        Ok(Some(content)) => content,
        Ok(None) => String::new(),
        Err(error) => {
            report.errors.push(format!(
                "refusing invalid sysctl record {}: {error}",
                paths.sysctl_prev.display()
            ));
            return report;
        }
    };
    let recorded_keys: BTreeSet<&str> = existing
        .lines()
        .filter_map(|line| line.split_once('=').map(|(k, _)| k))
        .collect();

    let mut new_records = String::new();
    for (key, _) in VM_SYSCTLS {
        let ratio_key = key
            .strip_suffix("_bytes")
            .map(|stem| format!("{stem}_ratio"));
        if recorded_keys.contains(key)
            || ratio_key
                .as_deref()
                .is_some_and(|rk| recorded_keys.contains(rk))
        {
            continue;
        }
        let mut record_key = key.to_owned();
        let mut current = fs::read_to_string(sysctl_path(&paths.proc_sys, key))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        // Stock AGNOS runs dirty limits in ratio mode, so *_bytes reads 0 and
        // writing 0 back is silently ignored by the kernel; record *_ratio instead.
        if current.as_deref() == Some("0") {
            if let Some(rk) = ratio_key {
                record_key = rk;
                current = fs::read_to_string(sysctl_path(&paths.proc_sys, &record_key))
                    .ok()
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
            }
        }
        if let Some(value) = current {
            new_records.push_str(&format!("{record_key}={value}\n"));
        }
    }
    if !new_records.is_empty() {
        if let Err(error) = append_prev_record(&paths.sysctl_prev, &new_records) {
            report.errors.push(format!(
                "could not record previous sysctls in {}: {error}",
                paths.sysctl_prev.display()
            ));
        }
    }
    for (key, value) in VM_SYSCTLS {
        put(&sysctl_path(&paths.proc_sys, key), value, &mut report);
    }
    report
}

pub fn vm_restore(paths: &Paths) -> Report {
    let mut report = Report::default();
    let content = match read_prev_record(&paths.sysctl_prev) {
        Ok(Some(content)) => content,
        Ok(None) => return report,
        Err(error) => {
            report.errors.push(format!(
                "refusing invalid sysctl record {}: {error}",
                paths.sysctl_prev.display()
            ));
            return report;
        }
    };
    for line in content.lines() {
        if line.is_empty() {
            continue;
        }
        match line.split_once('=') {
            Some((key, value)) if valid_restore_key(key) && valid_restore_value(value) => {
                put(&sysctl_path(&paths.proc_sys, key), value, &mut report);
            }
            _ => {
                report.errors.push(format!(
                    "not restoring invalid sysctl entry '{line}' from {}",
                    paths.sysctl_prev.display()
                ));
            }
        }
    }
    if let Err(error) = fs::remove_file(&paths.sysctl_prev) {
        if error.kind() != io::ErrorKind::NotFound {
            report.errors.push(format!(
                "could not remove {}: {error}",
                paths.sysctl_prev.display()
            ));
        }
    }
    report
}

pub fn apply_all(paths: &Paths) -> Report {
    let mut vm = vm_apply(paths);
    let udc = udc_apply(paths);
    vm.applied += udc.applied;
    vm.errors.extend(udc.errors);
    vm
}

pub fn restore_all(paths: &Paths) -> Report {
    let mut vm = vm_restore(paths);
    let udc = udc_restore(paths);
    vm.applied += udc.applied;
    vm.errors.extend(udc.errors);
    vm
}

pub fn apply_device() -> io::Result<Report> {
    if !rustix::process::geteuid().is_root() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Jetlink kernel tuning requires root",
        ));
    }
    Ok(apply_all(&Paths::device()))
}

pub fn restore_device() -> io::Result<Report> {
    if !rustix::process::geteuid().is_root() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Jetlink kernel tuning restore requires root",
        ));
    }
    Ok(restore_all(&Paths::device()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn fixture(root: &Path) -> Paths {
        let paths = Paths {
            pe_compliance: root.join("sys/pe/usb_compliance_mode"),
            udc_glue_compliance: root.join("sys/udc/usb_compliance_mode"),
            ffs_log_off: root.join("debug/f_fs/log_disable"),
            proc_sys: root.join("proc/sys"),
            sysctl_prev: root.join("shm/jetlink-sysctl-prev"),
        };
        for p in [
            paths.pe_compliance.parent().unwrap(),
            paths.udc_glue_compliance.parent().unwrap(),
            paths.ffs_log_off.parent().unwrap(),
            &paths.proc_sys.join("vm"),
            &paths.proc_sys.join("net/core"),
            paths.sysctl_prev.parent().unwrap(),
        ] {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(&paths.pe_compliance, "N\n").unwrap();
        fs::write(&paths.udc_glue_compliance, "N\n").unwrap();
        fs::write(&paths.ffs_log_off, "0\n").unwrap();
        // Simulate stock AGNOS ratio mode for dirty limits (bytes=0, ratio=20/10).
        fs::write(paths.proc_sys.join("vm/dirty_bytes"), "0\n").unwrap();
        fs::write(paths.proc_sys.join("vm/dirty_ratio"), "20\n").unwrap();
        fs::write(paths.proc_sys.join("vm/dirty_background_bytes"), "0\n").unwrap();
        fs::write(paths.proc_sys.join("vm/dirty_background_ratio"), "10\n").unwrap();
        fs::write(paths.proc_sys.join("vm/extra_free_kbytes"), "0\n").unwrap();
        fs::write(paths.proc_sys.join("net/core/wmem_max"), "229376\n").unwrap();
        fs::write(paths.proc_sys.join("net/core/rmem_max"), "229376\n").unwrap();
        paths
    }

    #[test]
    fn udc_and_vm_apply_records_ratio_mode_once_and_restores_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let paths = fixture(temp.path());

        let r1 = apply_all(&paths);
        assert!(r1.ok(), "errors: {:?}", r1.errors);
        assert_eq!(r1.applied, 8);
        assert_eq!(fs::read_to_string(&paths.pe_compliance).unwrap(), "Y\n");
        assert_eq!(
            fs::read_to_string(&paths.udc_glue_compliance).unwrap(),
            "Y\n"
        );
        assert_eq!(fs::read_to_string(&paths.ffs_log_off).unwrap(), "1\n");
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/dirty_bytes")).unwrap(),
            "16777216\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/extra_free_kbytes")).unwrap(),
            "32768\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("net/core/wmem_max")).unwrap(),
            "4194304\n"
        );
        let prev = fs::read_to_string(&paths.sysctl_prev).unwrap();
        assert_eq!(
            prev,
            "vm.dirty_ratio=20\nvm.dirty_background_ratio=10\nvm.extra_free_kbytes=0\nnet.core.wmem_max=229376\nnet.core.rmem_max=229376\n"
        );

        // Repeat apply must not overwrite the recorded stock values with tuned ones.
        let r2 = apply_all(&paths);
        assert!(r2.ok(), "errors: {:?}", r2.errors);
        assert_eq!(fs::read_to_string(&paths.sysctl_prev).unwrap(), prev);

        // Mutate ratio files to verify restore writes recorded stock values back.
        fs::write(paths.proc_sys.join("vm/dirty_ratio"), "99\n").unwrap();
        fs::write(paths.proc_sys.join("vm/dirty_background_ratio"), "88\n").unwrap();
        let rr = restore_all(&paths);
        assert!(rr.ok(), "errors: {:?}", rr.errors);
        assert!(!paths.sysctl_prev.exists());
        assert_eq!(fs::read_to_string(&paths.pe_compliance).unwrap(), "N\n");
        assert_eq!(
            fs::read_to_string(&paths.udc_glue_compliance).unwrap(),
            "N\n"
        );
        assert_eq!(fs::read_to_string(&paths.ffs_log_off).unwrap(), "0\n");
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/dirty_ratio")).unwrap(),
            "20\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/dirty_background_ratio")).unwrap(),
            "10\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/extra_free_kbytes")).unwrap(),
            "0\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("net/core/wmem_max")).unwrap(),
            "229376\n"
        );
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("net/core/rmem_max")).unwrap(),
            "229376\n"
        );
    }

    #[test]
    fn missing_kernel_knob_does_not_block_remaining_udc_knobs() {
        let temp = tempfile::tempdir().unwrap();
        let mut paths = fixture(temp.path());
        paths.ffs_log_off = temp.path().join("nonexistent/dir/log_disable");
        let report = udc_apply(&paths);
        assert_eq!(report.applied, 2);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(fs::read_to_string(&paths.pe_compliance).unwrap(), "Y\n");
        assert_eq!(
            fs::read_to_string(&paths.udc_glue_compliance).unwrap(),
            "Y\n"
        );
    }

    #[test]
    fn vm_restore_rejects_traversal_non_numeric_and_symlink_record() {
        let temp = tempfile::tempdir().unwrap();
        let paths = fixture(temp.path());
        fs::write(
            &paths.sysctl_prev,
            "vm.extra_free_kbytes=123\nkernel.hostname=evil\nvm..escape=1\nvm.extra_free_kbytes=abc\n",
        )
        .unwrap();
        let rr = vm_restore(&paths);
        assert_eq!(rr.applied, 1);
        assert_eq!(rr.errors.len(), 3);
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/extra_free_kbytes")).unwrap(),
            "123\n"
        );

        let target = temp.path().join("victim");
        fs::write(&target, "vm.extra_free_kbytes=999\n").unwrap();
        symlink(&target, &paths.sysctl_prev).unwrap();
        let rr_sym = vm_restore(&paths);
        assert_eq!(rr_sym.applied, 0);
        assert!(!rr_sym.ok());
        assert_eq!(
            fs::read_to_string(paths.proc_sys.join("vm/extra_free_kbytes")).unwrap(),
            "123\n"
        );
    }
}
