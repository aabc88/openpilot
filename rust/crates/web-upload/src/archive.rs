//! Local enrollment is never taken from a web request or a settings backup.
//! The Python archive worker uses the same directory lock and file format.
use rustix::fs::{flock, open, openat, renameat, unlinkat, AtFlags, FlockOperation, Mode, OFlags};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

const CONFIG: &str = "/data/ssikssik-private-archive";
const BOOT: &str = "/proc/cmdline";
const SWITCH: &str = "automatic";

fn missing() -> io::Error {
    io::ErrorKind::NotFound.into()
}

fn read_file(file: File, limit: usize) -> io::Result<Vec<u8>> {
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut value = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut value)?;
    if value.len() > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(value)
}

fn flags() -> OFlags {
    OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK
}

fn owner(directory: &File, boot: &Path) -> io::Result<String> {
    let marker = read_file(
        openat(directory, "owner.sha256", flags(), Mode::empty())?.into(),
        65,
    )?;
    let cmdline = read_file(open(boot, flags(), Mode::empty())?.into(), 65536)?;
    let mut serials = cmdline
        .split(u8::is_ascii_whitespace)
        .filter_map(|s| s.strip_prefix(b"androidboot.serialno="));
    let serial = serials.next().ok_or_else(missing)?;
    if serial.is_empty()
        || serial.eq_ignore_ascii_case(b"unknown")
        || serial.eq_ignore_ascii_case(b"none")
        || serial.contains(&b'=')
        || serials.next().is_some()
    {
        return Err(missing());
    }
    let digest = format!("{:x}", Sha256::digest(serial));
    if marker.strip_suffix(b"\n").unwrap_or(&marker) != digest.as_bytes() {
        return Err(missing());
    }
    Ok(digest)
}

fn directory(path: &Path) -> io::Result<File> {
    Ok(open(path, flags() | OFlags::DIRECTORY, Mode::empty())?.into())
}

fn read_switch(folder: &File) -> io::Result<bool> {
    match openat(folder, SWITCH, flags(), Mode::empty()) {
        // Pre-switch enrollments were enabled at registration.
        Err(rustix::io::Errno::NOENT) => Ok(true),
        result => match read_file(result?.into(), 2)?.as_slice() {
            b"0\n" => Ok(false),
            b"1\n" => Ok(true),
            _ => Err(io::ErrorKind::InvalidData.into()),
        },
    }
}

fn control(config: &Path, boot: &Path, new: Option<bool>) -> io::Result<bool> {
    let folder = directory(config).map_err(|_| missing())?;
    flock(
        &folder,
        if new.is_some() {
            FlockOperation::LockExclusive
        } else {
            FlockOperation::LockShared
        },
    )?;
    owner(&folder, boot).map_err(|_| missing())?;
    let current = read_switch(&folder)?;
    let Some(enabled) = new.filter(|v| *v != current) else {
        return Ok(current);
    };
    let name = format!(".automatic-{:032x}", rand::random::<u128>());
    let mut tmp = File::from(openat(
        &folder,
        name.as_str(),
        OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::RUSR | Mode::WUSR,
    )?);
    let result = (|| -> io::Result<()> {
        tmp.write_all(if enabled { b"1\n" } else { b"0\n" })?;
        tmp.sync_all()?;
        owner(&folder, boot).map_err(|_| missing())?;
        renameat(&folder, name.as_str(), &folder, SWITCH)?;
        folder.sync_all()
    })();
    if result.is_err() {
        let _ = unlinkat(&folder, name.as_str(), AtFlags::empty());
    }
    result?;
    read_switch(&folder)
}

pub fn automatic() -> Option<bool> {
    control(Path::new(CONFIG), Path::new(BOOT), None).ok()
}

pub fn set_automatic(enabled: bool) -> io::Result<bool> {
    control(Path::new(CONFIG), Path::new(BOOT), Some(enabled))
}

pub(crate) fn session_tag(base: &str, config: &Path, boot: &Path) -> Option<String> {
    if base != crate::DEFAULT_WEB_UPLOAD_URL {
        return None;
    }
    let digest = owner(&directory(config).ok()?, boot).ok()?;
    let tag = Sha256::digest(format!("ssikssik-archive-v1:{digest}"));
    Some(format!("private-{}", &format!("{tag:x}")[..24]))
}

/// Include the hardware tag only on a direct session request to the fixed NAS.
/// The NAS checks the combination of this tag and the session's dongle ID.
pub fn tag_for(base: &str) -> Option<String> {
    session_tag(base, Path::new(CONFIG), Path::new(BOOT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn serial_bound_toggle_and_quota_are_independent() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path();
        let boot = config.join("cmdline");
        let marker = config.join("owner.sha256");
        let switch = config.join(SWITCH);
        fs::write(&boot, "test androidboot.serialno=test-only debug")?;
        assert!(control(config, &boot, Some(false)).is_err());
        assert!(!switch.exists());
        fs::write(&marker, format!("{:x}\n", Sha256::digest(b"test-only")))?;
        assert!(control(config, &boot, None)?);
        for enabled in [false, true, false] {
            assert_eq!(control(config, &boot, Some(enabled))?, enabled);
            assert_eq!(control(config, &boot, None)?, enabled);
            assert_eq!(
                fs::read_to_string(&switch)?,
                if enabled { "1\n" } else { "0\n" }
            );
            assert_eq!(
                session_tag(crate::DEFAULT_WEB_UPLOAD_URL, config, &boot).as_deref(),
                Some("private-79ea8a91af2613d20cf393dd")
            );
            assert_eq!(session_tag("https://other.invalid", config, &boot), None);
            assert_eq!(
                session_tag("https://lunabox.myqnapcloud.com:18443", config, &boot),
                None
            );
            assert_eq!(
                session_tag("https://logs.ssikssik.synology.me/", config, &boot),
                None
            );
        }
        for line in [
            "",
            "androidboot.serialno=other",
            "androidboot.serialno=test-only androidboot.serialno=other",
        ] {
            fs::write(&boot, line)?;
            assert!(control(config, &boot, None).is_err());
            assert!(control(config, &boot, Some(true)).is_err());
            assert_eq!(session_tag(crate::DEFAULT_WEB_UPLOAD_URL, config, &boot), None);
            assert_eq!(fs::read(&switch)?, b"0\n");
        }
        Ok(())
    }

    #[test]
    fn malformed_or_linked_state_is_not_an_opt_in() -> io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let config = tmp.path();
        let boot = config.join("cmdline");
        let switch = config.join(SWITCH);
        let marker = config.join("owner.sha256");
        fs::write(&boot, "androidboot.serialno=test-only")?;
        fs::write(&marker, format!("{:x}", Sha256::digest(b"test-only")))?;
        fs::write(&switch, "1\ninvalid")?;
        assert!(control(config, &boot, Some(true)).is_err());
        fs::remove_file(&switch)?;
        symlink(&marker, &switch)?;
        assert!(control(config, &boot, Some(false)).is_err());
        assert!(switch.is_symlink());
        fs::remove_file(&switch)?;
        fs::hard_link(&marker, config.join("alias"))?;
        assert!(control(config, &boot, Some(false)).is_err());
        assert!(session_tag(crate::DEFAULT_WEB_UPLOAD_URL, config, &boot).is_none());
        Ok(())
    }
}
