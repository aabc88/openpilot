//! Log-space retention policy from system/loggerd/deleter.py.
mod names;
pub mod platform;
pub use names::sort_key as directory_sort_key;

use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

pub const MIN_BYTES: u128 = 5 * 1024 * 1024 * 1024;
pub const MIN_PERCENT: f64 = 30.0;
// Leave margin above selfdrived's 7% no-entry threshold.
const EMERGENCY_PERCENT: f64 = 8.0;
const RECENT_SEGMENTS: usize = 60;
const RETRY_PROTECTED: Duration = Duration::from_secs(5);
const ARCHIVE_OWNER: &str = "/data/ssikssik-private-archive/owner.sha256";
const BOOT_CMDLINE: &str = "/proc/cmdline";

fn identity_bytes(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    use rustix::fs::{open, openat, Mode, OFlags};
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory = open(
        path.parent().ok_or(io::ErrorKind::InvalidInput)?,
        flags | OFlags::DIRECTORY,
        Mode::empty(),
    )?;
    let fd = openat(
        &directory,
        path.file_name().ok_or(io::ErrorKind::InvalidInput)?,
        flags | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    let file = fs::File::from(fd);
    let info = file.metadata()?;
    if !info.is_file() || info.nlink() != 1 {
        return Ok(Vec::new());
    }
    let mut data = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut data)?;
    if data.len() > limit {
        data.clear();
    }
    Ok(data)
}

/// An uncertain identity must defer cleanup, even under emergency pressure.
fn private_archive_owner(marker: &Path, cmdline: &Path) -> Option<bool> {
    use rustix::io::Errno;
    let owner = match identity_bytes(marker, 65) {
        Ok(owner) => owner,
        Err(error) => {
            return match Errno::from_io_error(&error) {
                Some(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => Some(false),
                _ => None,
            };
        }
    };
    let owner = owner.strip_suffix(b"\n").unwrap_or(&owner);
    if owner.len() != 64
        || !owner
            .iter()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(c))
    {
        return Some(false);
    }
    let boot = identity_bytes(cmdline, 65536).ok()?;
    let mut serials = boot
        .split(u8::is_ascii_whitespace)
        .filter_map(|word| word.strip_prefix(b"androidboot.serialno="));
    let serial = serials.next()?;
    if serials.next().is_some()
        || serial.is_empty()
        || serial.eq_ignore_ascii_case(b"unknown")
        || serial.eq_ignore_ascii_case(b"none")
        || serial.contains(&b'=')
    {
        return None;
    }
    Some(format!("{:x}", Sha256::digest(serial)).as_bytes() == owner)
}

/// Full-resolution camera files. A minute with RecordRoadCam 2 is about 150 MB
/// of these against about 15 MB of rlog, qlog and qcamera, so dropping them
/// first keeps ten times more drives that can still be analysed.
pub const VIDEO_FILES: [&str; 3] = ["fcamera.hevc", "ecamera.hevc", "dcamera.hevc"];
/// Segments kept without their videos stay below this many bytes and below half
/// of the log root, so recent full-resolution video still has its own share.
pub const STRIPPED_BUDGET_BYTES: u128 = 3 * 1024 * 1024 * 1024;

/// Free bytes under which the deleter starts removing logs on a filesystem of
/// `total_bytes` (the same test as `cycle`: below MIN_BYTES or MIN_PERCENT).
pub fn free_floor(total_bytes: u128) -> u128 {
    let percent = (total_bytes as f64 * MIN_PERCENT / 100.0).ceil() as u128;
    MIN_BYTES.max(percent)
}

#[derive(Default)]
struct Usage {
    bytes: u128,
    video: bool,
    locked: bool,
}

fn usage(path: &Path) -> io::Result<Usage> {
    let mut usage = Usage::default();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        if name.ends_with(b".lock") {
            usage.locked = true;
        }
        if VIDEO_FILES.iter().any(|video| name == video.as_bytes()) {
            usage.video = true;
        }
        let metadata = entry.metadata()?;
        if metadata.is_file() {
            usage.bytes += u128::from(metadata.len());
        }
    }
    Ok(usage)
}

fn locked(path: &Path) -> io::Result<bool> {
    for entry in fs::read_dir(path)? {
        if entry?.file_name().as_encoded_bytes().ends_with(b".lock") {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("filesystem block count is zero")]
    ZeroBlocks,
    #[error("{0}")]
    Arguments(&'static str),
}

pub struct Cycle {
    pub deleted: Option<OsString>,
    pub wait: Duration,
}

pub struct Deleter {
    root: PathBuf,
    whole_segments: bool,
}

impl Deleter {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            whole_segments: false,
        }
    }

    /// Match the Python manager's retention policy, including camera files.
    pub fn whole_segments(mut self) -> Self {
        self.whole_segments = true;
        self
    }

    fn directories(&self) -> Vec<OsString> {
        if !self.root.is_dir() {
            return Vec::new();
        }
        let result = (|| -> io::Result<Vec<OsString>> {
            let mut names = Vec::new();
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    names.push(entry.file_name());
                }
            }
            names.sort_by_cached_key(|name| names::sort_key(name));
            Ok(names)
        })();
        result.unwrap_or_else(|error| {
            eprintln!("deleter: listdir_by_creation failed: {error}");
            Vec::new()
        })
    }

    fn has_preserve(&self, name: &OsString) -> Result<bool, Error> {
        // Logger can add a bookmark after an earlier pressure scan. Read the
        // current attribute; only the exact one-byte marker is preserved.
        let mut buffer = [0_u8; 1];
        match rustix::fs::getxattr(self.root.join(name), "user.preserve", &mut buffer[..]) {
            Ok(length) => Ok(&buffer[..length] == b"1"),
            Err(
                rustix::io::Errno::NODATA | rustix::io::Errno::RANGE | rustix::io::Errno::NOENT,
            ) => Ok(false),
            Err(error) => Err(io::Error::from(error).into()),
        }
    }

    fn preserved_from(&mut self, directories: &[OsString]) -> Result<HashSet<OsString>, Error> {
        let mut preserved = HashSet::new();
        let mut seen = 0;
        for directory in directories.iter().rev() {
            if self.has_preserve(directory)? {
                if seen == 5 {
                    break;
                }
                seen += 1;
                preserved.extend(names::segment_and_prior(directory));
            }
        }
        Ok(preserved)
    }

    pub fn preserved(&mut self) -> Result<HashSet<OsString>, Error> {
        self.preserved_from(&self.directories())
    }

    // Protect a suffix of the creation-ordered list, counting only completed
    // segments. A lock that disappears during this cycle stays in the suffix.
    fn recent_start(&self, directories: &[OsString]) -> usize {
        let mut complete = 0;
        for (index, name) in directories.iter().enumerate().rev() {
            let Some((route, number)) = name.to_str().and_then(|s| s.rsplit_once("--")) else {
                continue;
            };
            if route.is_empty() || number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit())
            {
                continue;
            }
            if matches!(locked(&self.root.join(name)), Ok(false)) {
                complete += 1;
                if complete == RECENT_SEGMENTS {
                    return index;
                }
            }
        }
        0
    }

    pub fn cycle(&mut self, available_bytes: u128, available_percent: f64) -> Result<Cycle, Error> {
        self.cycle_with_identity(
            available_bytes,
            available_percent,
            Path::new(ARCHIVE_OWNER),
            Path::new(BOOT_CMDLINE),
        )
    }

    fn cycle_with_identity(
        &mut self,
        available_bytes: u128,
        available_percent: f64,
        marker: &Path,
        cmdline: &Path,
    ) -> Result<Cycle, Error> {
        if !(available_bytes < MIN_BYTES || available_percent < MIN_PERCENT) {
            return Ok(Cycle {
                deleted: None,
                wait: Duration::from_secs(30),
            });
        }
        let Some(private) = private_archive_owner(marker, cmdline) else {
            return Ok(Cycle {
                deleted: None,
                wait: RETRY_PROTECTED,
            });
        };
        let mut directories = self.directories();
        if private {
            // Only the verified archive job may remove drives, including their videos.
            directories.retain(|name| name == "boot" || name == "crash");
        }
        let emergency = available_bytes < MIN_BYTES || available_percent < EMERGENCY_PERCENT;
        let limit = if emergency {
            directories.len()
        } else {
            self.recent_start(&directories)
        };
        if !emergency && limit == 0 {
            return Ok(Cycle {
                deleted: None,
                wait: RETRY_PROTECTED,
            });
        }
        let preserved = self.preserved_from(&directories)?;
        if emergency {
            directories
                .sort_by_key(|name| (name == "boot" || name == "crash", preserved.contains(name)));
        }
        if !self.whole_segments {
            if let Some(directory) = self.drop_oldest_video(&directories, &preserved, limit) {
                return Ok(Cycle {
                    deleted: Some(directory),
                    wait: Duration::from_millis(100),
                });
            }
        }
        let mut deleted = None;
        for directory in directories.into_iter().take(limit) {
            if !emergency
                && (directory == "boot" || directory == "crash" || preserved.contains(&directory))
            {
                continue;
            }
            let path = self.root.join(&directory);
            let result = (|| -> io::Result<bool> {
                if locked(&path)? {
                    return Ok(false);
                }
                eprintln!("deleter: deleting {}", path.display());
                if fs::symlink_metadata(&path)?.file_type().is_symlink() {
                    return Err(io::Error::other(
                        "cannot remove a symbolic link as a directory",
                    ));
                }
                fs::remove_dir_all(&path)?;
                Ok(true)
            })();
            match result {
                Ok(true) => {
                    deleted = Some(directory);
                    break;
                }
                Ok(false) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => eprintln!("deleter: issue deleting {}: {error}", path.display()),
            }
        }
        let wait = if (!emergency || private) && deleted.is_none() {
            RETRY_PROTECTED
        } else {
            Duration::from_millis(100)
        };
        Ok(Cycle { deleted, wait })
    }

    /// Removes the videos of the oldest unlocked, unpreserved segment that has
    /// any, while the segments already without video fit their budget. Returns
    /// that segment, or None to fall back to deleting whole directories.
    fn drop_oldest_video(
        &self,
        directories: &[OsString],
        preserved: &HashSet<OsString>,
        limit: usize,
    ) -> Option<OsString> {
        let mut total = 0;
        let mut stripped = 0;
        let mut candidate = None;
        // The budget covers the entire log root, including recent segments.
        for (index, directory) in directories.iter().enumerate() {
            if directory == "boot" || directory == "crash" {
                continue;
            }
            let path = self.root.join(directory);
            let Ok(usage) = usage(&path) else {
                continue;
            };
            total += usage.bytes;
            if !usage.video {
                stripped += usage.bytes;
            } else if index < limit
                && candidate.is_none()
                && !usage.locked
                && !preserved.contains(directory)
            {
                candidate = Some(directory);
            }
        }
        if stripped >= STRIPPED_BUDGET_BYTES.min(total / 2) {
            return None;
        }
        let directory = candidate?;
        let path = self.root.join(directory);
        eprintln!("deleter: deleting videos of {}", path.display());
        let mut removed = false;
        for video in VIDEO_FILES {
            match fs::remove_file(path.join(video)) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => eprintln!(
                    "deleter: issue deleting {}: {error}",
                    path.join(video).display()
                ),
            }
        }
        removed.then(|| directory.clone())
    }

    pub fn tick(&mut self) -> Result<Cycle, Error> {
        let bytes = platform::available_bytes(&self.root);
        let percent = platform::available_percent(&self.root)?;
        self.cycle(bytes, percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(root: &Path, name: &str, files: &[(&str, usize)]) {
        let path = root.join(name);
        fs::create_dir_all(&path).unwrap();
        for (file, size) in files {
            fs::write(path.join(file), vec![0_u8; *size]).unwrap();
        }
    }

    fn names(root: &Path, name: &str) -> Vec<String> {
        let mut files: Vec<_> = fs::read_dir(root.join(name))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        files
    }

    const PRESSURE: (u128, f64) = (MIN_BYTES - 1, 50.0);

    #[test]
    fn private_archive_marker_requires_unique_boot_serial_and_regular_files() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("archive");
        fs::create_dir(&directory).unwrap();
        let marker = directory.join("owner.sha256");
        let cmdline = root.path().join("cmdline");
        let line = "foo=1 androidboot.serialno=test-only debug\n";
        let digest = format!("{:x}", Sha256::digest(b"test-only"));
        fs::write(&cmdline, line).unwrap();
        assert_eq!(private_archive_owner(&marker, &cmdline), Some(false));
        for invalid in [
            String::new(),
            digest.to_uppercase(),
            format!("{digest}\n\n"),
            format!("{digest} "),
            "0".repeat(64),
        ] {
            fs::write(&marker, invalid).unwrap();
            assert_eq!(private_archive_owner(&marker, &cmdline), Some(false));
        }
        for suffix in ["", "\n"] {
            fs::write(&marker, format!("{digest}{suffix}")).unwrap();
            assert_eq!(private_archive_owner(&marker, &cmdline), Some(true));
        }
        fs::write(&cmdline, "androidboot.serialno=other").unwrap();
        assert_eq!(private_archive_owner(&marker, &cmdline), Some(false));
        for invalid in ["foo=1", &line.repeat(2)] {
            fs::write(&cmdline, invalid).unwrap();
            assert_eq!(private_archive_owner(&marker, &cmdline), None);
        }
        for serial in ["", "unknown", "NONE", "ambiguous=value"] {
            fs::write(&cmdline, format!("androidboot.serialno={serial}")).unwrap();
            fs::write(&marker, format!("{:x}", Sha256::digest(serial))).unwrap();
            assert_eq!(private_archive_owner(&marker, &cmdline), None);
        }
        fs::write(&cmdline, line).unwrap();
        fs::write(&marker, digest).unwrap();
        for path in [&marker, &cmdline, &directory] {
            let backup = path.with_extension("backup");
            fs::rename(path, &backup).unwrap();
            symlink(&backup, path).unwrap();
            let expected = if path == &cmdline { None } else { Some(false) };
            assert_eq!(private_archive_owner(&marker, &cmdline), expected);
            fs::remove_file(path).unwrap();
            fs::rename(backup, path).unwrap();
        }
    }

    #[test]
    fn uncertain_archive_identity_defers_the_entire_cycle() {
        let config = tempfile::tempdir().unwrap();
        let marker = config.path().join("owner.sha256");
        let cmdline = config.path().join("cmdline");
        // An overlong path reliably makes openat fail, including when running as root.
        let unreadable = config.path().join("x".repeat(512));
        fs::write(&marker, format!("{:x}", Sha256::digest(b"test-only"))).unwrap();
        for whole in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let name = "00000001--a--0";
            segment(root.path(), name, &[("fcamera.hevc", 10), ("rlog.zst", 1)]);
            segment(root.path(), "boot", &[("log", 1)]);
            let mut deleter = Deleter::new(root.path());
            deleter.whole_segments = whole;
            let mut cycle = |owner: &Path, boot: &Path| {
                deleter.cycle_with_identity(0, 0., owner, boot).unwrap()
            };
            assert_eq!(cycle(&marker, &cmdline).wait, RETRY_PROTECTED);
            for line in [
                "",
                "foo=1",
                "androidboot.serialno=",
                "androidboot.serialno=NoNe",
                "androidboot.serialno=unknown",
                "androidboot.serialno=x=y",
                "androidboot.serialno=test-only androidboot.serialno=other",
            ] {
                fs::write(&cmdline, line).unwrap();
                assert_eq!(cycle(&marker, &cmdline).wait, RETRY_PROTECTED);
                assert_eq!(names(root.path(), name).len(), 2);
                assert!(root.path().join("boot").is_dir());
            }
            fs::write(&cmdline, "androidboot.serialno=test-only").unwrap();
            assert_eq!(cycle(&unreadable, &cmdline).wait, RETRY_PROTECTED);
            assert_eq!(cycle(&marker, &unreadable).wait, RETRY_PROTECTED);
            assert_eq!(names(root.path(), name).len(), 2);
            assert!(root.path().join("boot").is_dir());
            assert_eq!(
                cycle(&marker, &cmdline).deleted.as_deref(),
                Some("boot".as_ref())
            );
            assert_eq!(names(root.path(), name).len(), 2);
            fs::remove_file(&cmdline).unwrap();
            assert!(cycle(&config.path().join("absent"), &cmdline)
                .deleted
                .is_some());
        }
    }

    #[test]
    fn only_private_owner_retains_drives_and_video_even_in_emergency() {
        let config = tempfile::tempdir().unwrap();
        let marker = config.path().join("owner.sha256");
        let cmdline = config.path().join("cmdline");
        fs::write(&marker, format!("{:x}\n", Sha256::digest(b"test-only"))).unwrap();
        for whole in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let files = [("fcamera.hevc", 10), ("rlog.zst", 1)];
            for index in 0..61 {
                segment(root.path(), &format!("00000001--a--{index}"), &files);
            }
            for name in ["boot", "crash"] {
                segment(root.path(), name, &[("log", 1)]);
            }
            let mut deleter = Deleter::new(root.path());
            deleter.whole_segments = whole;
            let mut cycle = |bytes, percent| {
                deleter
                    .cycle_with_identity(bytes, percent, &marker, &cmdline)
                    .unwrap()
            };
            fs::write(&cmdline, "androidboot.serialno=test-only").unwrap();
            assert_eq!(cycle(MIN_BYTES, 24.5).wait, RETRY_PROTECTED);
            assert!(root.path().join("boot").is_dir() && root.path().join("crash").is_dir());
            assert!(cycle(MIN_BYTES, 7.8).deleted.is_some());
            assert!(cycle(MIN_BYTES - 1, 50.).deleted.is_some());
            assert!(!root.path().join("boot").exists() && !root.path().join("crash").exists());
            assert_eq!(cycle(0, 0.).wait, RETRY_PROTECTED);
            for index in 0..61 {
                assert_eq!(
                    names(root.path(), &format!("00000001--a--{index}")).len(),
                    2
                );
            }
            fs::write(&cmdline, "androidboot.serialno=other").unwrap();
            assert!(cycle(MIN_BYTES, 24.5).deleted.is_some());
            assert_eq!(
                names(root.path(), "00000001--a--0").len(),
                usize::from(!whole)
            );
            assert!(cycle(0, 0.).deleted.is_some());
        }
    }

    #[test]
    fn python_policy_keeps_locked_segments_and_removes_one_complete_segment() {
        let root = tempfile::tempdir().unwrap();
        segment(root.path(), "00000001--a--0", &[("rlog.lock", 1)]);
        for name in ["00000001--a--1", "00000001--a--2", "boot", "crash"] {
            segment(root.path(), name, &[("fcamera.hevc", 10), ("rlog.zst", 1)]);
        }
        let mut deleter = Deleter::new(root.path()).whole_segments();
        assert!(deleter
            .cycle(MIN_BYTES, MIN_PERCENT)
            .unwrap()
            .deleted
            .is_none());
        assert!(deleter
            .cycle(MIN_BYTES, MIN_PERCENT - 0.1)
            .unwrap()
            .deleted
            .is_none());
        let cycle = deleter.cycle(MIN_BYTES - 1, MIN_PERCENT - 0.1).unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000001--a--1".as_ref()));
        assert!(!root.path().join("00000001--a--1").exists());
        assert_eq!(names(root.path(), "00000001--a--0"), ["rlog.lock"]);
        for name in ["00000001--a--2", "boot", "crash"] {
            assert_eq!(names(root.path(), name).len(), 2);
        }
    }

    #[test]
    fn locked_history_does_not_displace_completed_segments() {
        let root = tempfile::tempdir().unwrap();
        for index in 0..240 {
            let name = format!("00000001--a--{index}");
            segment(root.path(), &name, &[("rlog.lock", 0)]);
        }
        for index in 0..7 {
            let name = format!("00000002--a--{index}");
            segment(root.path(), &name, &[("fcamera.hevc", 10), ("rlog.zst", 1)]);
        }
        for mut deleter in [
            Deleter::new(root.path()),
            Deleter::new(root.path()).whole_segments(),
        ] {
            let cycle = deleter.cycle(22 * 1024 * 1024 * 1024, 24.5).unwrap();
            assert!(cycle.deleted.is_none());
            assert_eq!(cycle.wait, RETRY_PROTECTED);
            assert_eq!(names(root.path(), "00000002--a--0").len(), 2);
        }
    }

    #[test]
    fn low_percent_overrides_recent_window_above_five_gib() {
        let root = tempfile::tempdir().unwrap();
        segment(root.path(), "00000001--a--0", &[("rlog.zst", 1)]);
        let mut deleter = Deleter::new(root.path());
        let bytes = 7 * 1024 * 1024 * 1024;
        assert!(deleter.cycle(bytes, 8.0).unwrap().deleted.is_none());
        assert!(deleter.cycle(bytes, 7.8).unwrap().deleted.is_some());
    }

    #[test]
    fn lost_directory_during_bookmark_scan_is_not_fatal() {
        let root = tempfile::tempdir().unwrap();
        let mut deleter = Deleter::new(root.path());
        let name = "00000001--a--0";
        fs::create_dir(root.path().join(name)).unwrap();
        let initial = deleter.directories();
        assert_eq!(initial.len(), 1);
        fs::remove_dir(root.path().join(name)).unwrap();
        assert!(deleter.preserved_from(&initial).unwrap().is_empty());
    }

    #[test]
    fn recent_window_skips_active_segments_and_respects_bookmarks() {
        let root = tempfile::tempdir().unwrap();
        let files = [("fcamera.hevc", 100), ("rlog.zst", 1)];
        for name in [
            "boot",
            "crash",
            "00000001--a--0",
            "00000001--a--1",
            "00000001--a--2",
        ] {
            segment(root.path(), name, &files);
        }
        rustix::fs::setxattr(
            root.path().join("00000001--a--2"),
            "user.preserve",
            b"1",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        for index in 0..61 {
            segment(root.path(), &format!("00000002--a--{index}"), &files);
        }
        let lock = root.path().join("00000002--a--60/rlog.lock");
        fs::write(&lock, b"").unwrap();
        let mut deleter = Deleter::new(root.path());
        let mut whole = Deleter::new(root.path()).whole_segments();
        for mode in [&mut deleter, &mut whole] {
            assert!(mode.cycle(MIN_BYTES, 24.5).unwrap().deleted.is_none());
        }
        fs::remove_file(lock).unwrap();
        let cycle = deleter.cycle(MIN_BYTES, 24.5).unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000002--a--0".as_ref()));
        assert_eq!(names(root.path(), "00000002--a--0"), ["rlog.zst"]);
        let cycle = deleter.cycle(MIN_BYTES, 24.5).unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000002--a--0".as_ref()));
        assert!(!root.path().join("00000002--a--0").exists());
        assert!(whole.cycle(MIN_BYTES, 24.5).unwrap().deleted.is_none());
        assert_eq!(names(root.path(), "00000002--a--1").len(), 2);
        assert_eq!(names(root.path(), "00000001--a--0").len(), 2);
        assert_eq!(names(root.path(), "boot").len(), 2);
        assert_eq!(names(root.path(), "crash").len(), 2);
    }

    #[test]
    fn plenty_of_space_deletes_nothing() {
        let root = tempfile::tempdir().unwrap();
        segment(
            root.path(),
            "00000001--a--0",
            &[("fcamera.hevc", 10), ("rlog.zst", 1)],
        );
        let cycle = Deleter::new(root.path()).cycle(MIN_BYTES, 50.0).unwrap();
        assert!(cycle.deleted.is_none());
        assert_eq!(cycle.wait, Duration::from_secs(30));
        assert_eq!(names(root.path(), "00000001--a--0").len(), 2);
    }

    #[test]
    fn videos_of_the_oldest_segment_go_before_any_log() {
        let root = tempfile::tempdir().unwrap();
        let video = [
            ("fcamera.hevc", 1000),
            ("ecamera.hevc", 1000),
            ("qcamera.ts", 20),
            ("rlog.zst", 50),
            ("qlog.zst", 5),
        ];
        segment(root.path(), "00000001--a--0", &video);
        segment(root.path(), "00000001--a--1", &video);
        let mut deleter = Deleter::new(root.path());
        let cycle = deleter.cycle(PRESSURE.0, PRESSURE.1).unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000001--a--0".as_ref()));
        assert_eq!(
            names(root.path(), "00000001--a--0"),
            ["qcamera.ts", "qlog.zst", "rlog.zst"]
        );
        assert_eq!(names(root.path(), "00000001--a--1").len(), 5);
        deleter.cycle(PRESSURE.0, PRESSURE.1).unwrap();
        assert_eq!(
            names(root.path(), "00000001--a--1"),
            ["qcamera.ts", "qlog.zst", "rlog.zst"]
        );
        // No video left anywhere: back to deleting the oldest segment.
        let cycle = deleter.cycle(PRESSURE.0, PRESSURE.1).unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000001--a--0".as_ref()));
        assert!(!root.path().join("00000001--a--0").exists());
    }

    #[test]
    fn locked_and_preserved_segments_keep_their_videos() {
        let root = tempfile::tempdir().unwrap();
        let segment_files = [("fcamera.hevc", 1000), ("rlog.zst", 10)];
        segment(root.path(), "00000001--a--0", &segment_files);
        fs::write(root.path().join("00000001--a--0/rlog.lock"), b"").unwrap();
        segment(root.path(), "00000001--a--5", &segment_files);
        segment(root.path(), "00000001--a--9", &segment_files);
        rustix::fs::setxattr(
            root.path().join("00000001--a--5"),
            "user.preserve",
            b"1",
            rustix::fs::XattrFlags::empty(),
        )
        .unwrap();
        let cycle = Deleter::new(root.path())
            .cycle(PRESSURE.0, PRESSURE.1)
            .unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000001--a--9".as_ref()));
        assert_eq!(names(root.path(), "00000001--a--0").len(), 3);
        assert_eq!(names(root.path(), "00000001--a--5").len(), 2);
        assert_eq!(names(root.path(), "00000001--a--9"), ["rlog.zst"]);
    }

    #[test]
    fn video_less_segments_beyond_half_the_logs_are_deleted_whole() {
        let root = tempfile::tempdir().unwrap();
        segment(root.path(), "00000001--a--0", &[("rlog.zst", 600)]);
        segment(
            root.path(),
            "00000001--a--1",
            &[("fcamera.hevc", 500), ("rlog.zst", 100)],
        );
        let cycle = Deleter::new(root.path())
            .cycle(PRESSURE.0, PRESSURE.1)
            .unwrap();
        assert_eq!(cycle.deleted.as_deref(), Some("00000001--a--0".as_ref()));
        assert!(!root.path().join("00000001--a--0").exists());
        assert_eq!(names(root.path(), "00000001--a--1").len(), 2);
    }

    #[test]
    fn floor_matches_the_pressure_test() {
        let gib = 1024 * 1024 * 1024;
        assert_eq!(free_floor(10 * gib), MIN_BYTES);
        assert_eq!(free_floor(100 * gib), 30 * gib);
    }
}
