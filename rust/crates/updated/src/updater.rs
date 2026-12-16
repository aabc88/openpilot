use crate::{
    agnos::Agnos,
    params::Params,
    paths::Paths,
    process::{args, Commands},
    report, Error,
};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use openpilot_hardware_info::HardwareInfo;
use openpilot_logging::producer::Logger;
use openpilot_timed::clock::Clock;
use std::path::Path;

pub struct Context<'a> {
    pub paths: &'a Paths,
    pub commands: &'a mut dyn Commands,
    pub hardware: &'a dyn HardwareInfo,
    pub agnos: &'a mut dyn Agnos,
    pub clock: &'a dyn Clock,
    pub logger: &'a mut Logger,
    pub is_agnos: bool,
}
impl Context<'_> {
    pub fn now(&self) -> Result<DateTime<Utc>, Error> {
        let nanos = self.clock.wall_nanos()?;
        DateTime::from_timestamp(
            i64::try_from(nanos / 1_000_000_000)
                .map_err(|_| Error::Contract("wall clock range"))?,
            ((nanos % 1_000_000_000) / 1000 * 1000) as u32,
        )
        .ok_or(Error::Contract("wall clock range"))
    }
}
pub struct Updater<'a> {
    pub params: Params,
    pub context: Context<'a>,
    pub branches: IndexMap<String, Option<String>>,
    pub has_internet: bool,
    default_none: bool,
}
impl<'a> Updater<'a> {
    pub fn new(params: Params, context: Context<'a>) -> Self {
        Self {
            params,
            context,
            branches: IndexMap::new(),
            has_internet: false,
            default_none: false,
        }
    }
    pub fn target_branch(&mut self) -> Result<String, Error> {
        let branch = match self
            .params
            .text("UpdaterTargetBranch", self.context.logger)?
        {
            Some(branch) => branch,
            None => self.get_branch(&self.context.paths.base.clone())?,
        };
        Ok(
            if self.context.hardware.get_device_type()? == "tizi" && branch == "release3" {
                "release-tizi".into()
            } else {
                branch
            },
        )
    }
    fn branch_hash(&mut self, branch: &str) -> Option<String> {
        self.branches
            .entry(branch.into())
            .or_insert_with(|| {
                if self.default_none {
                    None
                } else {
                    Some(String::new())
                }
            })
            .clone()
    }
    pub fn get_branch(&mut self, path: &Path) -> Result<String, Error> {
        Ok(self
            .context
            .commands
            .run(
                &args(&["git", "rev-parse", "--abbrev-ref", "HEAD"]),
                Some(path),
            )?
            .trim_end()
            .into())
    }
    pub fn get_commit_hash(&mut self, path: &Path) -> Result<String, Error> {
        Ok(self
            .context
            .commands
            .run(&args(&["git", "rev-parse", "HEAD"]), Some(path))?
            .trim_end()
            .into())
    }
    pub fn update_ready(&mut self) -> Result<bool, Error> {
        let finalized = self.context.paths.finalized();
        if !crate::common::get_consistent_flag(&finalized) {
            return Ok(false);
        }
        let ready_path = finalized.join(".runtime-update-ready.json");
        match std::fs::symlink_metadata(&ready_path) {
            Ok(_) => {
                let Some(ready) = crate::common::read_standalone_ready(&finalized) else {
                    return Ok(false);
                };
                let base = self.context.paths.base.clone();
                let current_hash = self.get_commit_hash(&base)?;
                if ready.previous_commit != current_hash {
                    return Ok(false);
                }
                let staged_hash = match self.get_commit_hash(&finalized) {
                    Ok(hash) => hash,
                    Err(Error::Command { .. }) => return Ok(false),
                    Err(error) => return Err(error),
                };
                if staged_hash != ready.target_commit {
                    return Ok(false);
                }
                let current_branch = self.get_branch(&base)?;
                let staged_branch = match self.get_branch(&finalized) {
                    Ok(branch) => branch,
                    Err(Error::Command { .. }) => return Ok(false),
                    Err(error) => return Err(error),
                };
                return Ok(ready.target_commit != current_hash || staged_branch != current_branch);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let base = self.context.paths.base.clone();
        let current_hash = self.get_commit_hash(&base)?;
        let target = self.target_branch()?;
        let hash_mismatch = Some(current_hash) != self.branch_hash(&target);
        let current_branch = self.get_branch(&base)?;
        let target = self.target_branch()?;
        let branch_mismatch = current_branch != target;
        let staged_branch = self.get_branch(&finalized)?;
        let target = self.target_branch()?;
        Ok((hash_mismatch || branch_mismatch) && staged_branch == target)
    }
    pub fn update_available(&mut self) -> Result<bool, Error> {
        let merged = self.context.paths.merged();
        if !merged.is_dir() || self.branches.is_empty() {
            return Ok(false);
        }
        let current_hash = self.get_commit_hash(&merged)?;
        let target = self.target_branch()?;
        let hash_mismatch = Some(current_hash) != self.branch_hash(&target);
        let current_branch = self.get_branch(&merged)?;
        let target = self.target_branch()?;
        Ok(hash_mismatch || current_branch != target)
    }
    pub fn setup_git_options(&mut self, path: &Path) -> Result<(), Error> {
        for (key, value) in [
            ("core.trustctime", "false"),
            ("core.checkStat", "minimal"),
            ("protocol.version", "2"),
            ("gc.auto", "0"),
            ("gc.autoDetach", "false"),
        ] {
            self.context
                .commands
                .run(&args(&["git", "config", key, value]), Some(path))?;
        }
        Ok(())
    }
    pub fn check_for_update(&mut self) -> Result<(), Error> {
        report::info(self.context.logger, "checking for updates")?;
        let merged = self.context.paths.merged();
        match self.context.commands.run(
            &args(&["git", "ls-remote", "origin", "HEAD"]),
            Some(&merged),
        ) {
            Ok(_) => self.has_internet = true,
            Err(Error::Command { .. }) => self.has_internet = false,
            Err(error) => return Err(error),
        }
        self.setup_git_options(&merged)?;
        let output = self
            .context
            .commands
            .run(&args(&["git", "ls-remote", "--heads"]), Some(&merged))?;
        self.branches.clear();
        self.default_none = true;
        for line in output.split('\n') {
            if let Some((hash, branch)) = remote_head(line) {
                self.branches.insert(branch.into(), Some(hash.into()));
            }
        }
        let current_branch = self.get_branch(&merged)?;
        let current_hash = self.get_commit_hash(&merged)?;
        let target = self.target_branch()?;
        let hash = self.branch_hash(&target);
        if current_branch != target || Some(&current_hash) != hash.as_ref() {
            report::info(
                self.context.logger,
                &format!(
                    "update available, {current_branch} ({}) -> {target} ({})",
                    short(&current_hash),
                    short(hash.as_deref().unwrap_or("None"))
                ),
            )?;
        } else {
            report::info(
                self.context.logger,
                &format!("up to date on {current_branch} ({})", short(&current_hash)),
            )?;
        }
        Ok(())
    }
    pub fn fetch_update(&mut self) -> Result<(), Error> {
        report::info(
            self.context.logger,
            "attempting git fetch inside staging overlay",
        )?;
        self.params.put("UpdaterState", b"downloading...")?;
        if crate::common::read_standalone_ready(&self.context.paths.finalized()).is_none() {
            crate::common::set_consistent_flag(
                self.context.paths,
                &self.context.paths.finalized(),
                false,
            )?;
            self.params.put_bool("UpdateAvailable", false)?;
        }
        let merged = self.context.paths.merged();
        self.setup_git_options(&merged)?;
        self.context.commands.run(
            &args(&[
                "git",
                "config",
                "--replace-all",
                "remote.origin.fetch",
                "+refs/heads/*:refs/remotes/origin/*",
            ]),
            Some(&merged),
        )?;
        let branch = self.target_branch()?;
        let output = self
            .context
            .commands
            .run(&args(&["git", "fetch", "origin", &branch]), Some(&merged))?;
        report::info(self.context.logger, &format!("git fetch success: {output}"))?;
        report::info(self.context.logger, "git reset in progress")?;
        let commands = [
            args(&[
                "git",
                "checkout",
                "--force",
                "--no-recurse-submodules",
                "-B",
                &branch,
                "FETCH_HEAD",
            ]),
            args(&[
                "git",
                "branch",
                "--set-upstream-to",
                &format!("origin/{branch}"),
            ]),
            args(&["git", "reset", "--hard"]),
            args(&["git", "clean", "-xdff"]),
            args(&["git", "submodule", "sync"]),
            args(&["git", "submodule", "update", "--init", "--recursive"]),
            args(&[
                "git",
                "submodule",
                "foreach",
                "--recursive",
                "git",
                "reset",
                "--hard",
            ]),
        ];
        let mut outputs = Vec::new();
        for command in commands {
            outputs.push(self.context.commands.run(&command, Some(&merged))?);
        }
        report::info(
            self.context.logger,
            &format!("git reset success: {}", outputs.join("\n")),
        )?;
        if self.context.is_agnos {
            self.handle_agnos_update()?;
        }
        self.params.put("UpdaterState", b"finalizing update...")?;
        self.finalize_update()?;
        report::info(self.context.logger, "finalize success!")?;
        Ok(())
    }
}
fn short(value: &str) -> String {
    value.chars().take(7).collect()
}
pub fn remote_head(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'));
    let (hash, rest) =
        line.split_once(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))?;
    if !(5..=40).contains(&hash.len())
        || !hash
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return None;
    }
    let branch = rest
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
        .strip_prefix("refs/heads/")?;
    if matches!(branch, "release2" | "release2-staging") {
        return None;
    }
    Some((hash, branch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{
        self,
        test_support::{
            test_env, write_ready_marker, FakeAgnos, FakeClock, FakeCommands, FakeHardware,
        },
    };
    use std::{fs, os::unix::fs::symlink};

    fn check_standalone_ready(
        base_hash: &str,
        base_branch: &str,
        staged_hash: &str,
        staged_branch: &str,
        setup_finalized: impl FnOnce(&Path),
    ) -> bool {
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        let finalized = paths.finalized();
        fs::create_dir_all(&finalized).unwrap();
        common::set_consistent_flag(&paths, &finalized, true).unwrap();
        setup_finalized(&finalized);

        let base_path = paths.base.clone();
        let finalized_path = finalized.clone();
        let base_hash = base_hash.to_owned();
        let base_branch = base_branch.to_owned();
        let staged_hash = staged_hash.to_owned();
        let staged_branch = staged_branch.to_owned();
        let mut commands = FakeCommands::new(move |argv, cwd| {
            let is_finalized = cwd == Some(finalized_path.as_path());
            let is_base = cwd == Some(base_path.as_path());
            assert!(is_base || is_finalized, "unexpected cwd: {cwd:?}");
            match argv {
                [g, r, h] if g == "git" && r == "rev-parse" && h == "HEAD" => Ok(format!(
                    "{}\n",
                    if is_finalized {
                        &staged_hash
                    } else {
                        &base_hash
                    }
                )),
                [g, r, a, h]
                    if g == "git" && r == "rev-parse" && a == "--abbrev-ref" && h == "HEAD" =>
                {
                    Ok(format!(
                        "{}\n",
                        if is_finalized {
                            &staged_branch
                        } else {
                            &base_branch
                        }
                    ))
                }
                _ => panic!("unexpected command: {argv:?}"),
            }
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        updater.update_ready().unwrap()
    }

    #[test]
    fn update_ready_validates_standalone_ready_markers() {
        let old = "1".repeat(40);
        let new = "2".repeat(40);
        let other = "3".repeat(40);

        // Valid commit update on same branch -> ready.
        assert!(check_standalone_ready(&old, "main", &new, "main", |dir| {
            write_ready_marker(dir, &old, &new, "abc123");
        }));

        // Valid same-commit branch switch -> ready.
        assert!(check_standalone_ready(&old, "main", &old, "next", |dir| {
            write_ready_marker(dir, &old, &old, "abc123");
        }));

        // Up-to-date marker (same commit AND same branch) -> rejected.
        assert!(!check_standalone_ready(&old, "main", &old, "main", |dir| {
            write_ready_marker(dir, &old, &old, "abc123");
        }));

        // Stale marker (previous_commit != current BASEDIR HEAD) -> rejected.
        assert!(!check_standalone_ready(&other, "main", &new, "main", |dir| {
            write_ready_marker(dir, &old, &new, "abc123");
        }));

        // Corrupt / truncated JSON -> rejected.
        assert!(!check_standalone_ready(&old, "main", &new, "main", |dir| {
            fs::write(dir.join(".runtime-update-ready.json"), b"{\"schema\":1").unwrap();
        }));

        // Invalid schema version -> rejected.
        assert!(!check_standalone_ready(&old, "main", &new, "main", |dir| {
            let bad = serde_json::json!({
                "schema": 2,
                "previous_commit": old,
                "target_commit": new,
                "nonce": "abc123",
            });
            fs::write(
                dir.join(".runtime-update-ready.json"),
                serde_json::to_vec(&bad).unwrap(),
            )
            .unwrap();
        }));

        // Finalized HEAD mismatch with marker target_commit -> rejected.
        assert!(!check_standalone_ready(&old, "main", &other, "main", |dir| {
            write_ready_marker(dir, &old, &new, "abc123");
        }));

        // Symlinked ready marker -> rejected.
        assert!(!check_standalone_ready(&old, "main", &new, "main", |dir| {
            let real = dir.join("real.json");
            let json = serde_json::json!({
                "schema": 1,
                "previous_commit": old,
                "target_commit": new,
                "nonce": "abc123",
            });
            fs::write(&real, serde_json::to_vec(&json).unwrap()).unwrap();
            symlink(&real, dir.join(".runtime-update-ready.json")).unwrap();
        }));

        // Missing .overlay_consistent flag -> rejected even with valid marker.
        assert!(!check_standalone_ready(&old, "main", &new, "main", |dir| {
            write_ready_marker(dir, &old, &new, "abc123");
            fs::remove_file(dir.join(".overlay_consistent")).unwrap();
        }));
    }
}
