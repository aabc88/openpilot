use crate::Error;
use std::{fs, path::Path, time::SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Unchanged,
    Activated,
}

fn newer(path: &Path, threshold: SystemTime) -> Result<bool, Error> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.modified()? > threshold {
        return Ok(true);
    }
    if metadata.is_dir() {
        for entry in fs::read_dir(path)? {
            if newer(&entry?.path(), threshold)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub fn has_pending_update(repository: &Path, staging: &Path) -> bool {
    if staging
        .join("finalized/.runtime-update-ready.json")
        .is_file()
        || staging.join(".runtime-update-journal.json").is_file()
    {
        return true;
    }
    repository.join(".overlay_init").is_file()
        && staging.join("finalized/.overlay_consistent").is_file()
        && !staging.join("old_openpilot").exists()
}

pub fn activate(repository: &Path, staging: &Path) -> Result<Outcome, Error> {
    activate_with_spinner(repository, staging, None)
}

pub fn activate_with_spinner(
    repository: &Path,
    staging: &Path,
    spinner_pid: Option<u32>,
) -> Result<Outcome, Error> {
    let params = std::env::var_os("PARAMS_ROOT").map_or_else(
        || {
            repository
                .parent()
                .unwrap_or(Path::new("/data"))
                .join("params")
        },
        std::path::PathBuf::from,
    );
    if openpilot_runtime_installer::transaction::activate_with_spinner(
        repository,
        staging,
        &params,
        spinner_pid,
    )
    .map_err(|error| Error::Configuration(error.to_string()))?
    {
        return Ok(Outcome::Activated);
    }
    // A changed active source can postpone activation. Never let
    // the legacy two-rename path bypass its source/package transaction gate.
    if staging
        .join("finalized/.runtime-update-ready.json")
        .try_exists()?
        || staging.join(".runtime-update-journal.json").try_exists()?
        || (repository.join("rust/runtime-manifest.json").is_file()
            && staging.join("finalized").try_exists()?)
    {
        return Ok(Outcome::Unchanged);
    }
    let marker = repository.join(".overlay_init");
    if !marker.is_file() {
        return Ok(Outcome::Unchanged);
    }
    if newer(&repository.join(".git"), fs::metadata(marker)?.modified()?)? {
        println!(
            "{} has been modified, skipping overlay update installation",
            repository.display()
        );
        return Ok(Outcome::Unchanged);
    }
    let finalized = staging.join("finalized");
    if !finalized.join(".overlay_consistent").is_file() {
        return Ok(Outcome::Unchanged);
    }
    let backup = staging.join("old_openpilot");
    if backup.exists() {
        println!("openpilot backup found, not updating");
        return Ok(Outcome::Unchanged);
    }
    fs::rename(repository, &backup)?;
    if let Err(error) = fs::rename(&finalized, repository) {
        if let Err(rollback) = fs::rename(&backup, repository) {
            return Err(Error::Configuration(format!("update activation failed: {error}; original checkout remains at {} because rollback failed: {rollback}", backup.display())));
        }
        return Err(error.into());
    }
    println!("Valid overlay update installed; restarting native launcher");
    Ok(Outcome::Activated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_pending_update_detects_staged_ready_journal_and_legacy_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("openpilot");
        let staging = dir.path().join("safe_staging");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(staging.join("finalized")).unwrap();

        assert!(!has_pending_update(&repo, &staging));

        // 1. Transactional ready marker
        let ready = staging.join("finalized/.runtime-update-ready.json");
        fs::write(&ready, "{}\n").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::remove_file(&ready).unwrap();

        // 2. Transactional journal marker (interrupted activation recovery)
        let journal = staging.join(".runtime-update-journal.json");
        fs::write(&journal, "{}\n").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::remove_file(&journal).unwrap();

        // 3. Legacy overlay markers (only when no old_openpilot backup blocks it)
        fs::write(repo.join(".overlay_init"), "").unwrap();
        fs::write(staging.join("finalized/.overlay_consistent"), "").unwrap();
        assert!(has_pending_update(&repo, &staging));
        fs::create_dir_all(staging.join("old_openpilot")).unwrap();
        assert!(!has_pending_update(&repo, &staging));
    }
}
