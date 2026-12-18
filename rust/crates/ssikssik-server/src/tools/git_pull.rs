use super::{
    context::{Context, Reply},
    runner::{Completed, Failure},
};
use crate::{json_fields::set, Value};
use std::sync::Arc;

pub(super) async fn run(context: &Context) -> Result<Reply, Failure> {
    let (prepared, target) = context.prepare_pull().await?;
    if prepared.code != 0 {
        return context.result(prepared, None);
    }
    let before = context.git(&["rev-parse", "HEAD"], 15, false).await?;
    if before.code != 0 {
        return context.result(before, None);
    }
    let before_sha = before.output.trim();
    let upstream_sha = target.trim();
    let mut prebuilt_note = String::new();
    let effective_target = if before_sha != upstream_sha
        && crate::git_status::is_prebuilt_runtime_repo(&context.config.paths.repository)
    {
        match context.resolve_prebuilt(before_sha, upstream_sha).await? {
            Ok(Some(ready_sha)) => {
                if ready_sha != upstream_sha {
                    prebuilt_note = format!(
                        "Latest commit {} is still building; updating to latest prebuilt commit {}.",
                        &upstream_sha[..upstream_sha.len().min(10)],
                        &ready_sha[..ready_sha.len().min(10)],
                    );
                    context.append(&(prebuilt_note.clone() + "\n"))?;
                }
                ready_sha
            }
            Ok(None) => {
                let message = "최신 커밋의 사전빌드가 아직 완료되지 않았습니다. 빌드 완료 후 다시 시도하세요.\nAlready up to date.";
                context.append(&(message.to_owned() + "\n"))?;
                let output = format!("{}\n{}", prepared.output, message).trim().to_owned();
                let summary =
                    super::git_summary::build(context, before_sha, before_sha, &output).await?;
                context.clear_cache()?;
                let mut reply = context.result(
                    Completed {
                        code: 0,
                        output,
                        streams: None,
                    },
                    Some(("git_result_pull_done", Value::Null)),
                )?;
                set(&mut reply.value, "update_summary", summary)?;
                set(&mut reply.value, "staged", Value::Bool(false))?;
                set(&mut reply.value, "staged_commit", Value::text(before_sha))?;
                set(&mut reply.value, "reboot_required", Value::Bool(false))?;
                return Ok(reply);
            }
            Err(error) => {
                context.append(&(error.clone() + "\n"))?;
                let output = format!("{}\n{}", prepared.output, error).trim().to_owned();
                context.clear_cache()?;
                return context.result(
                    Completed {
                        code: 1,
                        output,
                        streams: None,
                    },
                    None,
                );
            }
        }
    } else {
        upstream_sha.to_owned()
    };
    let staged = context
        .stage_update(&effective_target, None, false, true)
        .await?;
    let ok = staged.code == 0;
    let output = [
        prepared.output.as_str(),
        prebuilt_note.as_str(),
        staged.output.as_str(),
    ]
    .into_iter()
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("\n");
    if ok {
        if let (Some(runtime), Some(lock)) = (&context.config.auto_update, &context.runner.lock) {
            runtime
                .clear_for_tools(Arc::clone(lock), context.runner.stopped.clone())
                .await
                .map_err(|error| crate::Error::Source(error.to_string()))?;
        }
    }
    let summary = if ok {
        context.record_staged_update()?;
        Some(
            super::git_summary::build(context, before_sha, &effective_target, &output).await?,
        )
    } else {
        None
    };
    context.clear_cache()?;
    let mut reply = context.result(
        Completed {
            code: staged.code,
            output,
            streams: None,
        },
        Some(("git_result_pull_done", Value::Null)),
    )?;
    if let Some(summary) = summary {
        set(&mut reply.value, "update_summary", summary)?;
    }
    set(&mut reply.value, "staged", Value::Bool(ok))?;
    set(
        &mut reply.value,
        "staged_commit",
        Value::text(&effective_target),
    )?;
    set(&mut reply.value, "reboot_required", Value::Bool(ok))?;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::super::{
        config::{Config, Paths},
        context::Context,
        jobs::Store,
        runner::Runner,
    };
    use crate::Value;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
        sync::Arc,
    };
    use tokio::sync::watch;

    fn run_git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn launcher_path() -> PathBuf {
        let exe = std::env::current_exe().unwrap();
        let dir = exe.parent().unwrap();
        let candidate = dir.join("openpilot-process-child");
        if candidate.is_file() {
            return candidate;
        }
        dir.parent().unwrap().join("openpilot-process-child")
    }

    fn make_context(temp: &Path, repo: &Path, launcher: &Path) -> (watch::Sender<bool>, Context) {
        let state = temp.join("state");
        fs::create_dir_all(&state).unwrap();
        let history = state.join("tool_jobs.json");
        let config = Arc::new(Config {
            paths: Paths {
                repository: repo.to_path_buf(),
                lock: temp.join("repo.lock"),
                launcher: launcher.to_path_buf(),
                videos: temp.join("videos"),
                logs: temp.join("logs"),
                calibration: [temp.join("cal1"), temp.join("cal2")],
                tmux_log: temp.join("tmux.log"),
                backup: temp.join("backup"),
                history: history.clone(),
            },
            params: None,
            git_status: None,
            auto_update: None,
        });
        let (tx, stopped) = watch::channel(false);
        (
            tx,
            Context {
                config,
                jobs: Store::new(history),
                id: None,
                runner: Runner {
                    repository: repo.to_path_buf(),
                    launcher: launcher.to_path_buf(),
                    lock: None,
                    stopped,
                },
            },
        )
    }

    #[tokio::test]
    async fn git_pull_waits_when_unbuilt_and_stages_latest_prebuilt_ancestor() {
        let launcher = launcher_path();
        assert!(launcher.is_file());
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote.git");
        let work = temp.path().join("work");
        let device = temp.path().join("device");

        fs::create_dir_all(&remote).unwrap();
        run_git(&remote, &["init", "--bare", "-b", "ssikssik-rust"]);
        run_git(
            temp.path(),
            &["clone", remote.to_str().unwrap(), work.to_str().unwrap()],
        );
        run_git(&work, &["checkout", "-B", "ssikssik-rust"]);
        run_git(&work, &["config", "user.name", "Test"]);
        run_git(&work, &["config", "user.email", "test@example.com"]);
        run_git(&work, &["config", "commit.gpgsign", "false"]);
        fs::write(work.join("file.txt"), "v1\n").unwrap();
        run_git(&work, &["add", "-A"]);
        run_git(&work, &["commit", "-m", "v1"]);
        run_git(&work, &["push", "-u", "origin", "ssikssik-rust"]);
        let c1 = run_git(&work, &["rev-parse", "HEAD"]);

        run_git(
            temp.path(),
            &[
                "clone",
                "-b",
                "ssikssik-rust",
                remote.to_str().unwrap(),
                device.to_str().unwrap(),
            ],
        );

        fs::write(work.join("file.txt"), "v2\n").unwrap();
        run_git(&work, &["add", "-A"]);
        run_git(&work, &["commit", "-m", "v2"]);
        let c2 = run_git(&work, &["rev-parse", "HEAD"]);

        fs::write(work.join("file.txt"), "v3\n").unwrap();
        run_git(&work, &["add", "-A"]);
        run_git(&work, &["commit", "-m", "v3"]);
        run_git(&work, &["push", "origin", "ssikssik-rust"]);

        let bin = device.join("rust/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(device.join("rust/runtime-manifest.json"), b"{}\n").unwrap();
        let installer = bin.join("openpilot-runtime-install");
        let log_file = temp.path().join("installer.log");

        // 1. No prebuilt commit ready -> returns ok without invoking --stage-update or reboot.
        fs::write(
            &installer,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = \"--resolve-prebuilt\" ]; then exit 0; fi\nexit 99\n",
                log_file.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&installer, fs::Permissions::from_mode(0o755)).unwrap();

        let (_stop_tx, ctx) = make_context(temp.path(), &device, &launcher);
        let reply = super::run(&ctx).await.unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.value.get("staged"), &Value::Bool(false));
        assert_eq!(reply.value.get("reboot_required"), &Value::Bool(false));
        assert!(reply.value.get("staged_commit").text_eq(&c1));
        assert_eq!(
            reply.value.get("update_summary").get("updated"),
            &Value::Bool(false)
        );
        let recorded = fs::read_to_string(&log_file).unwrap();
        assert!(!recorded.contains("--stage-update"), "{recorded}");

        // 2. Tip c3 still building, c2 prebuilt -> invokes --stage-update with --target c2.
        fs::write(&log_file, "").unwrap();
        fs::write(
            &installer,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nif [ \"$1\" = \"--resolve-prebuilt\" ]; then printf '%s\\n' '{}'; exit 0; fi\necho 'Complete native source/package update staged'\n",
                log_file.display(),
                c2
            ),
        )
        .unwrap();
        fs::set_permissions(&installer, fs::Permissions::from_mode(0o755)).unwrap();

        let reply = super::run(&ctx).await.unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(reply.value.get("staged"), &Value::Bool(true));
        assert_eq!(reply.value.get("reboot_required"), &Value::Bool(true));
        assert!(reply.value.get("staged_commit").text_eq(&c2));
        assert_eq!(
            reply.value.get("update_summary").get("updated"),
            &Value::Bool(true)
        );
        let recorded = fs::read_to_string(&log_file).unwrap();
        assert!(
            recorded.contains(&format!("--stage-update --root {} --target {c2} --ff-only", device.display())),
            "{recorded}"
        );
    }
}
