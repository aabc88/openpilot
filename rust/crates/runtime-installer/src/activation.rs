use crate::{
    archive::real_directory,
    copy_bounded,
    identity::{self, Descriptor, Manifest},
    invalid, Result,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
};

const JOURNAL: &str = "rust/.runtime-install-journal.json";
const STORE: &str = "rust/.runtime-packages";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    generation: String,
}

fn valid_name(name: &str) -> bool {
    let mut parts = name.split('-');
    matches!((parts.next(),parts.next(),parts.next(),parts.next(),parts.next()),(Some("gen"),Some(sha),Some(hash),Some(nonce),None) if identity::hex(sha,40) && identity::hex(hash,64) && !nonce.is_empty() && nonce.len() <= 32 && nonce.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub(crate) fn active_generation(root: &Path) -> Result<PathBuf> {
    let link = fs::read_link(root.join("rust/.runtime-active"))?;
    let name = link
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| invalid("invalid active generation link"))?;
    if !valid_name(name) || link != Path::new(".runtime-packages").join(name) {
        return Err(invalid("active generation is outside installer store"));
    }
    let store = real_directory(root, Path::new(STORE))?;
    let generation = store.join(name);
    if !fs::symlink_metadata(&generation)?.is_dir() {
        return Err(invalid("generation is not a real directory"));
    }
    Ok(generation)
}

pub(crate) fn activate(
    root: &Path,
    staging: tempfile::TempDir,
    descriptor: &Descriptor,
    manifest: Manifest,
) -> Result<()> {
    let suffix = staging
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(".pending-"))
        .ok_or_else(|| invalid("invalid staging directory"))?;
    let name = format!(
        "gen-{}-{}-{suffix}",
        descriptor.source_commit(),
        descriptor.generation_hash()
    );
    if !valid_name(&name) {
        return Err(invalid("invalid generation name"));
    }
    let destination = root.join(STORE).join(&name);
    fs::rename(staging.path(), &destination)?;
    sync_tree(&destination)?;
    sync_directory(&root.join(STORE))?;
    let journal = Journal { generation: name };
    write_json_atomic(root, &journal)?;
    finish(root, &journal, Some(manifest))?;
    clean_generations(root, &journal.generation)
}

pub(crate) fn recover(root: &Path) -> Result<()> {
    let path = root.join(JOURNAL);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => {
            let journal: Journal = identity::read_json(&path)?;
            finish(root, &journal, None)?;
            clean_generations(root, &journal.generation)
        }
        Ok(_) => Err(invalid("activation journal is not a regular file")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            cleanup_completed(root)?;
            // Also reap generations retained across the previous activation.
            if root.join(STORE).try_exists()? {
                clean_orphans(root)
            } else {
                Ok(())
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn cleanup_completed(root: &Path) -> Result<()> {
    let rollback = root.join("rust/.runtime-install-rollback");
    match fs::symlink_metadata(&rollback) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Ok(metadata) if metadata.is_dir() => (),
        Ok(_) => return Err(invalid("activation backup is not a real directory")),
        Err(e) => return Err(e.into()),
    }
    let generation = active_generation(root)?;
    let descriptor: Descriptor = identity::read_json(&generation.join(".runtime-release.json"))?;
    descriptor.validate(descriptor.source_commit())?;
    let manifest = identity::verify_generation(&generation, &descriptor)?;
    identity::verify_files(root, &manifest)?;
    for entry in fs::read_dir(&rollback)? {
        let entry = entry?;
        if !entry
            .file_name()
            .to_str()
            .is_some_and(|s| s == "bin" || s == "manifest.json" || s.starts_with(".source-"))
        {
            return Err(invalid(
                "unknown file in activation backup; refusing removal",
            ));
        }
    }
    fs::remove_dir_all(rollback)?;
    sync_directory(&root.join("rust"))
}

pub(crate) fn sync_tree(root: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let dir = File::open(root)?;
        if rustix::fs::syncfs(&dir).is_ok() {
            return Ok(());
        }
    }
    let mut pending = vec![root.to_path_buf()];
    let mut directories = Vec::new();
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                pending.push(entry.path());
            }
        }
        directories.push(directory);
    }
    for directory in directories.iter().rev() {
        sync_directory(directory)?;
    }
    Ok(())
}

fn finish(root: &Path, journal: &Journal, preverified: Option<Manifest>) -> Result<()> {
    if !valid_name(&journal.generation) {
        return Err(invalid("invalid journal generation"));
    }
    let store = real_directory(root, Path::new(STORE))?;
    let generation = store.join(&journal.generation);
    if !fs::symlink_metadata(&generation)?.is_dir() {
        return Err(invalid("journal generation is not a real directory"));
    }
    let manifest = match preverified {
        Some(manifest) => manifest,
        None => {
            let descriptor: Descriptor =
                identity::read_json(&generation.join(".runtime-release.json"))?;
            descriptor.validate(descriptor.source_commit())?;
            identity::verify_generation(&generation, &descriptor)?
        }
    };
    let rollback = real_directory(root, Path::new("rust/.runtime-install-rollback"))?;
    clean_source_temps(&rollback)?;
    for artifact in manifest
        .files
        .iter()
        .filter(|f| identity::source_asset(&f.path))
    {
        let parent = artifact
            .path
            .parent()
            .ok_or_else(|| invalid("source asset has no parent"))?;
        real_directory(root, parent)?;
        let target = root.join(&artifact.path);
        match fs::symlink_metadata(&target) {
            Ok(metadata) if metadata.is_file() => {
                if identity::digest(&target)? == artifact.sha256 {
                    continue;
                }
            }
            Ok(_) => return Err(invalid("source asset target is not a regular file")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        let source = generation.join(&artifact.path);
        let temporary = tempfile::Builder::new()
            .prefix(".source-")
            .tempfile_in(&rollback)?;
        copy_bounded(&source, temporary.path(), fs::metadata(&source)?.len())?;
        temporary
            .as_file()
            .set_permissions(fs::Permissions::from_mode(
                fs::metadata(&source)?.permissions().mode() & 0o777,
            ))?;
        temporary.as_file().sync_all()?;
        temporary.persist(&target).map_err(|e| e.error)?;
        sync_directory(&root.join(parent))?;
    }
    for (path, target, backup) in [
        ("rust/bin", ".runtime-active/rust/bin", "bin"),
        (
            "rust/runtime-manifest.json",
            ".runtime-active/rust/runtime-manifest.json",
            "manifest.json",
        ),
    ] {
        let path = root.join(path);
        if fs::read_link(&path).is_ok_and(|existing| existing == Path::new(target)) {
            continue;
        }
        if fs::symlink_metadata(&path).is_ok() {
            if fs::symlink_metadata(rollback.join(backup)).is_ok() {
                return Err(invalid("conflicting legacy runtime and activation backup"));
            }
            fs::rename(&path, rollback.join(backup))?;
            sync_directory(&rollback)?;
            sync_directory(&root.join("rust"))?;
        }
        symlink(target, &path)?;
        sync_directory(&root.join("rust"))?;
    }
    replace_link(
        &root.join("rust/.runtime-active"),
        &Path::new(".runtime-packages").join(&journal.generation),
    )?;
    // Verify materialized source assets and active symlink bindings before releasing the journal.
    identity::verify_source_assets(root, &manifest)?;
    for (path, expected) in [
        ("rust/bin", generation.join("rust/bin")),
        (
            "rust/runtime-manifest.json",
            generation.join("rust/runtime-manifest.json"),
        ),
    ] {
        if root.join(path).canonicalize()? != expected.canonicalize()? {
            return Err(invalid("activated runtime paths do not refer to generation"));
        }
    }
    fs::remove_file(root.join(JOURNAL))?;
    sync_directory(&root.join("rust"))?;
    fs::remove_dir_all(&rollback)?;
    sync_directory(&root.join("rust"))
}

fn replace_link(path: &Path, target: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("activation path has no parent"))?;
    let temporary = tempfile::Builder::new()
        .prefix(".runtime-link-")
        .tempdir_in(parent)?;
    let link = temporary.path().join("link");
    symlink(target, &link)?;
    fs::rename(&link, path)?;
    sync_directory(parent)
}

fn write_json_atomic(root: &Path, journal: &Journal) -> Result<()> {
    use std::io::Write;
    let mut file = tempfile::NamedTempFile::new_in(root.join("rust"))?;
    file.write_all(&serde_json::to_vec(journal)?)?;
    file.as_file().sync_all()?;
    file.persist(root.join(JOURNAL)).map_err(|e| e.error)?;
    sync_directory(&root.join("rust"))
}

fn clean_source_temps(rollback: &Path) -> Result<()> {
    for entry in fs::read_dir(rollback)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|s| s.starts_with(".source-"))
            && entry.file_type()?.is_file()
        {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

pub(crate) fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

pub(crate) fn clean_pending(store: &Path) -> Result<()> {
    for entry in fs::read_dir(store)? {
        let entry = entry?;
        let name = entry.file_name();
        let owned = name.to_str().is_some_and(|s| {
            s.strip_prefix(".pending-").is_some_and(|suffix| {
                !suffix.is_empty()
                    && suffix.len() <= 32
                    && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
            })
        });
        if owned && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}

fn generation_from_path(store: &Path, path: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    let trimmed = Path::new(std::ffi::OsStr::from_bytes(
        bytes.strip_suffix(b" (deleted)").unwrap_or(bytes),
    ));
    let relative = trimmed.strip_prefix(store).ok()?;
    match relative.components().next()? {
        std::path::Component::Normal(name) => Some(store.join(name)),
        _ => None,
    }
}

fn record_cmdline_generations(
    store: &Path,
    cmdline: &[u8],
    live: &mut std::collections::HashSet<PathBuf>,
) {
    use std::os::unix::ffi::OsStrExt;
    for arg in cmdline.split(|&b| b == 0).filter(|arg| !arg.is_empty()) {
        let rhs = arg.iter().position(|&b| b == b'=').map(|i| &arg[i + 1..]);
        for candidate in [Some(arg), rhs].into_iter().flatten() {
            if candidate.is_empty() {
                continue;
            }
            let path = Path::new(std::ffi::OsStr::from_bytes(candidate));
            if let Some(generation) = generation_from_path(store, path) {
                live.insert(generation);
            }
        }
    }
}

// Keep the entire generation: Athena and other owners resolve sibling helpers
// from current_exe later, even when no helper process is running at activation.
fn live_generations_with(
    store: &Path,
    proc_root: &Path,
    current_uid: u32,
    read_exe: impl Fn(&Path) -> std::io::Result<PathBuf>,
    entry_uid: impl Fn(&Path) -> std::io::Result<u32>,
) -> std::io::Result<Option<std::collections::HashSet<PathBuf>>> {
    let mut live = std::collections::HashSet::new();
    for entry in fs::read_dir(proc_root)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_none_or(|name| name.parse::<u32>().is_err())
        {
            continue;
        }
        let pid_dir = entry.path();
        match read_exe(&pid_dir) {
            Ok(executable) => {
                if let Some(generation) = generation_from_path(store, &executable) {
                    live.insert(generation);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                match entry_uid(&pid_dir) {
                    Ok(uid) if uid != current_uid => {
                        // On Linux /proc/<pid>/exe is restricted for foreign-UID OS daemons
                        // (e.g. root processes while running as user `comma`), whereas
                        // /proc/<pid>/cmdline remains world-readable. Inspect cmdline as a
                        // secondary safety check so root helpers launched from `store` still
                        // retain their generation without aborting cleanup for unrelated daemons.
                        if let Ok(cmdline) = fs::read(pid_dir.join("cmdline")) {
                            record_cmdline_generations(store, &cmdline, &mut live);
                        }
                    }
                    Err(meta_err) if meta_err.kind() == std::io::ErrorKind::NotFound => (),
                    Ok(_) => {
                        eprintln!(
                            "runtime generation cleanup deferred: cannot inspect live executable: {error}"
                        );
                        return Ok(None);
                    }
                    Err(meta_err) => {
                        eprintln!(
                            "runtime generation cleanup deferred: cannot inspect process ownership: {meta_err}"
                        );
                        return Ok(None);
                    }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(Some(live))
}

fn clean_generations(root: &Path, active: &str) -> Result<()> {
    clean_generations_at(root, active, Path::new("/proc"))
}

fn clean_generations_at(root: &Path, active: &str, proc_root: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    clean_generations_with(
        root,
        active,
        proc_root,
        rustix::process::geteuid().as_raw(),
        |pid_dir| fs::read_link(pid_dir.join("exe")),
        |pid_dir| fs::metadata(pid_dir).map(|metadata| metadata.uid()),
    )
}

fn clean_generations_with(
    root: &Path,
    active: &str,
    proc_root: &Path,
    current_uid: u32,
    read_exe: impl Fn(&Path) -> std::io::Result<PathBuf>,
    entry_uid: impl Fn(&Path) -> std::io::Result<u32>,
) -> Result<()> {
    let store = real_directory(root, Path::new(STORE))?;
    let store = fs::canonicalize(store)?;
    let live = match live_generations_with(&store, proc_root, current_uid, read_exe, entry_uid) {
        Ok(Some(live)) => live,
        Ok(None) => return Ok(()),
        Err(error) => {
            eprintln!("runtime generation cleanup deferred: executable inventory failed: {error}");
            return Ok(());
        }
    };
    for entry in fs::read_dir(&store)? {
        let entry = entry?;
        let name = entry.file_name();
        if !live.contains(&entry.path())
            && name
                .to_str()
                .is_some_and(|name| valid_name(name) && name != active)
            && entry.file_type()?.is_dir()
        {
            fs::remove_dir_all(entry.path())?;
        }
    }
    sync_directory(&store)
}

pub(crate) fn clean_orphans(root: &Path) -> Result<()> {
    let active = match fs::read_link(root.join("rust/.runtime-active")) {
        Ok(link) => {
            let name = link
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| invalid("invalid active generation link"))?;
            if !valid_name(name) || link != Path::new(".runtime-packages").join(name) {
                return Err(invalid("invalid active generation link"));
            }
            name.to_owned()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    clean_generations(root, &active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn failed_process_inventory_defers_cleanup_without_failing_activation() {
        let root = tempfile::tempdir().unwrap();
        let name = format!("gen-{}-{}-old", "a".repeat(40), "b".repeat(64));
        let generation = root.path().join(STORE).join(name);
        fs::create_dir_all(&generation).unwrap();
        clean_generations_at(root.path(), "new", &root.path().join("missing-proc")).unwrap();
        assert!(generation.is_dir());
    }

    #[test]
    fn running_owner_retains_sibling_helpers_until_exit() {
        let root = tempfile::tempdir().unwrap();
        let name = format!("gen-{}-{}-old", "a".repeat(40), "b".repeat(64));
        let generation = root.path().join(STORE).join(&name);
        let bin = generation.join("rust/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::copy("/bin/sleep", bin.join("owner")).unwrap();
        fs::write(bin.join("future-helper"), b"required after activation").unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut child = loop {
            match Command::new(bin.join("owner")).arg("30").spawn() {
                Ok(child) => break child,
                // Parallel subprocess fixtures can briefly inherit fs::copy's
                // writer before their exec closes it. Retry that fixture race
                // only; production executable ownership remains unchanged.
                Err(error)
                    if error.raw_os_error() == Some(rustix::io::Errno::TXTBSY.raw_os_error())
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!("native owner fixture failed to start: {error}"),
            }
        };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while fs::read_link(format!("/proc/{}/exe", child.id())).unwrap() != bin.join("owner") {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let proc_view = tempfile::tempdir().unwrap();
        symlink(
            format!("/proc/{}", child.id()),
            proc_view.path().join(child.id().to_string()),
        )
        .unwrap();
        let result = clean_generations_at(root.path(), "new", proc_view.path());
        let retained = bin.join("future-helper").is_file();
        child.kill().unwrap();
        child.wait().unwrap();
        result.unwrap();
        assert!(
            retained,
            "running owner lost its generation and future sibling helper"
        );
        clean_generations_at(root.path(), "new", proc_view.path()).unwrap();
        assert!(!generation.exists());
    }

    #[test]
    fn foreign_uid_permission_denied_is_skipped_while_unused_generations_are_reaped() {
        let root = tempfile::tempdir().unwrap();
        let active_name = format!("gen-{}-{}-active", "1".repeat(40), "2".repeat(64));
        let stale_name = format!("gen-{}-{}-stale", "a".repeat(40), "b".repeat(64));
        let live_name = format!("gen-{}-{}-live", "c".repeat(40), "d".repeat(64));
        let store = root.path().join(STORE);
        fs::create_dir_all(store.join(&active_name)).unwrap();
        fs::create_dir_all(store.join(&stale_name)).unwrap();
        fs::create_dir_all(store.join(&live_name).join("rust/bin")).unwrap();
        let canonical_store = fs::canonicalize(&store).unwrap();

        let proc_root = tempfile::tempdir().unwrap();
        // PID 1: root-owned init daemon with unreadable /proc/1/exe and unrelated cmdline.
        let pid1 = proc_root.path().join("1");
        fs::create_dir_all(&pid1).unwrap();
        fs::write(pid1.join("cmdline"), b"/sbin/init\0").unwrap();
        // PID 2: root-owned kernel thread with unreadable /proc/2/exe and empty cmdline.
        let pid2 = proc_root.path().join("2");
        fs::create_dir_all(&pid2).unwrap();
        fs::write(pid2.join("cmdline"), b"").unwrap();
        // PID 42: same-UID live process executing out of `live_name`.
        let pid42 = proc_root.path().join("42");
        fs::create_dir_all(&pid42).unwrap();
        symlink(
            canonical_store.join(&live_name).join("rust/bin/openpilot-athena"),
            pid42.join("exe"),
        )
        .unwrap();

        const COMMA_UID: u32 = 1000;
        clean_generations_with(
            root.path(),
            &active_name,
            proc_root.path(),
            COMMA_UID,
            |pid_dir| match pid_dir.file_name().and_then(|n| n.to_str()) {
                Some("1" | "2") => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
                _ => fs::read_link(pid_dir.join("exe")),
            },
            |pid_dir| match pid_dir.file_name().and_then(|n| n.to_str()) {
                Some("1" | "2") => Ok(0),
                _ => Ok(COMMA_UID),
            },
        )
        .unwrap();

        assert!(store.join(&active_name).is_dir(), "active generation must remain");
        assert!(store.join(&live_name).is_dir(), "same-UID live generation must remain");
        assert!(
            !store.join(&stale_name).exists(),
            "unused stale generation must be reaped despite root PermissionDenied entries"
        );
    }

    #[test]
    fn foreign_uid_cmdline_pointing_into_store_protects_that_generation() {
        let root = tempfile::tempdir().unwrap();
        let active_name = format!("gen-{}-{}-active", "1".repeat(40), "2".repeat(64));
        let root_argv0_name = format!("gen-{}-{}-root0", "3".repeat(40), "4".repeat(64));
        let root_flag_name = format!("gen-{}-{}-root1", "5".repeat(40), "6".repeat(64));
        let stale_name = format!("gen-{}-{}-stale", "7".repeat(40), "8".repeat(64));
        let store = root.path().join(STORE);
        for name in [&active_name, &root_argv0_name, &root_flag_name, &stale_name] {
            fs::create_dir_all(store.join(name)).unwrap();
        }
        let canonical_store = fs::canonicalize(&store).unwrap();

        let proc_root = tempfile::tempdir().unwrap();
        // Root helper launched directly from `root_argv0_name`.
        let pid10 = proc_root.path().join("10");
        fs::create_dir_all(&pid10).unwrap();
        let argv0 = format!(
            "{}/rust/bin/helper\0--daemon\0",
            canonical_store.join(&root_argv0_name).display()
        );
        fs::write(pid10.join("cmdline"), argv0.as_bytes()).unwrap();

        // Root helper referencing `root_flag_name` in a `--bin=...` argument.
        let pid11 = proc_root.path().join("11");
        fs::create_dir_all(&pid11).unwrap();
        let arg_flag = format!(
            "/usr/bin/sudo\0--helper={}/rust/bin/jetlink-root\0",
            canonical_store.join(&root_flag_name).display()
        );
        fs::write(pid11.join("cmdline"), arg_flag.as_bytes()).unwrap();

        const COMMA_UID: u32 = 1000;
        clean_generations_with(
            root.path(),
            &active_name,
            proc_root.path(),
            COMMA_UID,
            |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            |_| Ok(0),
        )
        .unwrap();

        assert!(store.join(&active_name).is_dir());
        assert!(
            store.join(&root_argv0_name).is_dir(),
            "foreign-UID cmdline argv0 inside store must protect generation"
        );
        assert!(
            store.join(&root_flag_name).is_dir(),
            "foreign-UID cmdline flag path inside store must protect generation"
        );
        assert!(
            !store.join(&stale_name).exists(),
            "unreferenced generation should still be reaped"
        );
    }

    #[test]
    fn same_uid_permission_denied_still_defers_cleanup_safely() {
        let root = tempfile::tempdir().unwrap();
        let active_name = format!("gen-{}-{}-active", "1".repeat(40), "2".repeat(64));
        let stale_name = format!("gen-{}-{}-stale", "a".repeat(40), "b".repeat(64));
        let store = root.path().join(STORE);
        fs::create_dir_all(store.join(&active_name)).unwrap();
        fs::create_dir_all(store.join(&stale_name)).unwrap();

        let proc_root = tempfile::tempdir().unwrap();
        fs::create_dir_all(proc_root.path().join("77")).unwrap();

        const COMMA_UID: u32 = 1000;
        clean_generations_with(
            root.path(),
            &active_name,
            proc_root.path(),
            COMMA_UID,
            |_| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
            |_| Ok(COMMA_UID),
        )
        .unwrap();

        assert!(
            store.join(&stale_name).is_dir(),
            "unexpected same-UID PermissionDenied must defer cleanup instead of deleting"
        );
    }
}
