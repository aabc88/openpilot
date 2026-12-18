use super::{Failure, Service, State, Status, FETCH_TIMEOUT, GIT_TIMEOUT};
use std::{collections::HashSet, fs::File, sync::Arc, time::Duration};
use tokio::sync::watch;

pub(super) struct Context<'a> {
    pub service: &'a Service,
    // None only for read-only Git queries the original also ran outside the repository lock.
    pub lock: Option<Arc<File>>,
    pub stopped: watch::Receiver<bool>,
}

struct Tracking {
    remote: String,
    branch: String,
    upstream: String,
}

impl Context<'_> {
    async fn git(&self, args: &[&str], timeout: Duration) -> Result<(i32, String), Failure> {
        match super::commands::run(self, args, timeout).await {
            Ok(output) => Ok(output),
            Err(Failure::Cancelled) => Err(Failure::Cancelled),
            Err(error) => Ok((1, error.to_string())),
        }
    }

    async fn text(&self, args: &[&str]) -> Result<String, Failure> {
        let (code, output) = self.git(args, GIT_TIMEOUT).await?;
        Ok(if code == 0 { output } else { String::new() })
    }

    async fn tracking(&self, branch: &str) -> Result<Tracking, Failure> {
        let mut result = Tracking {
            remote: String::new(),
            branch: String::new(),
            upstream: String::new(),
        };
        if !branch.is_empty() {
            result.remote = self
                .text(&["config", "--get", &format!("branch.{branch}.remote")])
                .await?;
            let output = self
                .text(&["config", "--get-all", &format!("branch.{branch}.merge")])
                .await?;
            let refs: Vec<_> = output.lines().collect();
            let merge_ref = if refs.iter().collect::<HashSet<_>>().len() > 1 {
                format!("refs/heads/{branch}")
            } else {
                refs.first().copied().unwrap_or("").into()
            };
            if !result.remote.is_empty() {
                if let Some(remote_branch) = merge_ref.strip_prefix("refs/heads/") {
                    result.branch = remote_branch.into();
                    result.upstream = format!("{}/{}", result.remote, result.branch);
                }
            }
        }
        if result.upstream.is_empty() {
            result.upstream = self
                .text(&["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
                .await?;
            if let Some((remote, branch)) = result.upstream.split_once('/') {
                result.remote = remote.into();
                result.branch = branch.into();
            }
        }
        if result.remote.is_empty() {
            let output = self.text(&["remote"]).await?;
            let remotes: Vec<_> = output.split_whitespace().collect();
            result.remote = if remotes.contains(&"origin") {
                "origin".into()
            } else {
                remotes.first().copied().unwrap_or("").into()
            };
        }
        if !result.remote.is_empty() && result.branch.is_empty() && !branch.is_empty() {
            result.branch = branch.into();
            if result.upstream.is_empty() {
                result.upstream = format!("{}/{}", result.remote, result.branch);
            }
        }
        Ok(result)
    }

    pub async fn read(&self) -> Result<Status, Failure> {
        let (code, inside) = self
            .git(&["rev-parse", "--is-inside-work-tree"], GIT_TIMEOUT)
            .await?;
        if code != 0 || inside.to_lowercase() != "true" {
            return Status::error("not a git repository", (self.service.now)());
        }
        let head = self.text(&["rev-parse", "HEAD"]).await?;
        let mut branch = self.text(&["branch", "--show-current"]).await?;
        if branch.is_empty() {
            branch = self.text(&["rev-parse", "--short", "HEAD"]).await?;
        }
        let tracking = self.tracking(&branch).await?;
        let (fetch_code, fetch_output) =
            if !tracking.remote.is_empty() && !tracking.branch.is_empty() {
                let refspec = format!(
                    "+refs/heads/{}:refs/remotes/{}/{}",
                    tracking.branch, tracking.remote, tracking.branch
                );
                self.git(
                    &["fetch", "--quiet", &tracking.remote, &refspec],
                    FETCH_TIMEOUT,
                )
                .await?
            } else {
                (0, String::new())
            };
        if tracking.upstream.is_empty() {
            let mut status = Status::error("no upstream branch", (self.service.now)())?;
            status.state = State::NoUpstream;
            status.branch = branch;
            status.head = Some(head);
            status.target_head = Some(String::new());
            status.upstream = tracking.upstream;
            status.remote = Some(tracking.remote);
            status.remote_branch = Some(tracking.branch);
            status.fetch_error = Some(if fetch_code != 0 {
                fetch_output
            } else {
                String::new()
            });
            return Ok(status);
        }
        let range = format!("HEAD...{}", tracking.upstream);
        let (code, counts) = self
            .git(
                &["rev-list", "--left-right", "--count", &range],
                GIT_TIMEOUT,
            )
            .await?;
        if code != 0 {
            let mut status = Status::error(
                if counts.is_empty() {
                    "failed to compare git refs"
                } else {
                    &counts
                },
                (self.service.now)(),
            )?;
            status.branch = branch;
            status.upstream = tracking.upstream;
            return Ok(status);
        }
        let mut counts = counts.split_whitespace();
        let mut ahead = counts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mut behind = counts
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let mut target = self.text(&["rev-parse", &tracking.upstream]).await?;
        let mut prebuilt_pending = false;
        if fetch_code == 0
            && behind > 0
            && super::is_prebuilt_runtime_repo(&self.service.repository.directory)
        {
            match super::commands::resolve_prebuilt(self, &head, &target, super::PREBUILT_TIMEOUT)
                .await
            {
                Ok((code, output)) => match super::parse_prebuilt_resolution(code, &output) {
                    Ok(Some(ready_sha)) => {
                        if ready_sha != target {
                            prebuilt_pending = true;
                            let ready_range = format!("HEAD...{ready_sha}");
                            let (rc, ready_counts) = self
                                .git(
                                    &["rev-list", "--left-right", "--count", &ready_range],
                                    GIT_TIMEOUT,
                                )
                                .await?;
                            if rc != 0 {
                                let mut status = Status::error(
                                    if ready_counts.is_empty() {
                                        "failed to compare prebuilt git refs"
                                    } else {
                                        &ready_counts
                                    },
                                    (self.service.now)(),
                                )?;
                                status.branch = branch;
                                status.upstream = tracking.upstream;
                                return Ok(status);
                            }
                            let mut parts = ready_counts.split_whitespace();
                            ahead = parts
                                .next()
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0);
                            behind = parts
                                .next()
                                .and_then(|s| s.parse::<u64>().ok())
                                .unwrap_or(0);
                            target = ready_sha;
                        }
                    }
                    Ok(None) => {
                        prebuilt_pending = true;
                        behind = 0;
                        target = head.clone();
                    }
                    Err(message) => {
                        let mut status = Status::error(&message, (self.service.now)())?;
                        status.available = false;
                        status.state = State::FetchError;
                        status.ahead = ahead;
                        status.behind = 0;
                        status.branch = branch;
                        status.head = Some(head);
                        status.target_head = Some(target);
                        status.upstream = tracking.upstream;
                        status.remote = Some(tracking.remote);
                        status.remote_branch = Some(tracking.branch);
                        status.fetch_error = Some(message);
                        status.prebuilt_pending = true;
                        return Ok(status);
                    }
                },
                Err(Failure::Cancelled) => return Err(Failure::Cancelled),
                Err(error) => {
                    let message = error.to_string();
                    let mut status = Status::error(&message, (self.service.now)())?;
                    status.available = false;
                    status.state = State::FetchError;
                    status.ahead = ahead;
                    status.behind = 0;
                    status.branch = branch;
                    status.head = Some(head);
                    status.target_head = Some(target);
                    status.upstream = tracking.upstream;
                    status.remote = Some(tracking.remote);
                    status.remote_branch = Some(tracking.branch);
                    status.fetch_error = Some(message);
                    status.prebuilt_pending = true;
                    return Ok(status);
                }
            }
        }
        let mut status = Status::error(
            if fetch_code != 0 {
                fetch_output
            } else {
                String::new()
            },
            (self.service.now)(),
        )?;
        status.available = fetch_code == 0;
        status.state = if fetch_code == 0 {
            State::Ok
        } else {
            State::FetchError
        };
        status.ahead = ahead;
        status.behind = behind;
        status.branch = branch;
        status.head = Some(head);
        status.target_head = Some(target);
        status.upstream = tracking.upstream;
        status.remote = Some(tracking.remote);
        status.remote_branch = Some(tracking.branch);
        status.prebuilt_pending = prebuilt_pending;
        Ok(status)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Repository, Service, State};
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::Command,
    };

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

    fn write_stub_installer(repo: &Path, body: &str) {
        let bin = repo.join("rust/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(repo.join("rust/runtime-manifest.json"), b"{}\n").unwrap();
        let path = bin.join("openpilot-runtime-install");
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn prebuilt_resolution_filters_unbuilt_tip_and_exposes_ready_ancestor() {
        let launcher = launcher_path();
        assert!(
            launcher.is_file(),
            "build openpilot-process-child before running git_status tests"
        );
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

        // Push c2 (prebuilt ready) and c3 (still building).
        fs::write(work.join("file.txt"), "v2\n").unwrap();
        run_git(&work, &["add", "-A"]);
        run_git(&work, &["commit", "-m", "v2"]);
        let c2 = run_git(&work, &["rev-parse", "HEAD"]);

        fs::write(work.join("file.txt"), "v3\n").unwrap();
        run_git(&work, &["add", "-A"]);
        run_git(&work, &["commit", "-m", "v3"]);
        run_git(&work, &["push", "origin", "ssikssik-rust"]);
        let c3 = run_git(&work, &["rev-parse", "HEAD"]);

        let service = Service::with_clock(
            Repository {
                directory: device.clone(),
                lock: temp.path().join("repo.lock"),
                launcher,
            },
            || 1_700_000_000.0,
        );

        // 1. No prebuilt commit yet -> behind=0 (hides Git Pull in web UI), target_head=c1.
        write_stub_installer(&device, "exit 0");
        let status = service.get(true).await.unwrap();
        assert!(matches!(status.state, State::Ok));
        assert!(status.available);
        assert_eq!(status.behind, 0);
        assert_eq!(status.target_head.as_deref(), Some(c1.as_str()));
        assert!(status.prebuilt_pending);

        // 2. Tip c3 still building, earlier commit c2 prebuilt -> behind=1, target_head=c2.
        write_stub_installer(&device, &format!("printf '%s\\n' '{c2}'"));
        let status = service.get(true).await.unwrap();
        assert!(matches!(status.state, State::Ok));
        assert!(status.available);
        assert_eq!(status.behind, 1);
        assert_eq!(status.target_head.as_deref(), Some(c2.as_str()));
        assert!(status.prebuilt_pending);
        let commits = service.pending_commits(&status, &0.into()).await.unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "v2");

        // 3. Tip c3 becomes prebuilt -> behind=2, target_head=c3.
        write_stub_installer(&device, &format!("printf '%s\\n' '{c3}'"));
        let status = service.get(true).await.unwrap();
        assert!(matches!(status.state, State::Ok));
        assert_eq!(status.behind, 2);
        assert_eq!(status.target_head.as_deref(), Some(c3.as_str()));
        assert!(!status.prebuilt_pending);

        // 4. Probe failure -> FetchError with behind=0 (never shows unverified commits).
        write_stub_installer(&device, "echo 'network timeout' >&2; exit 1");
        let status = service.get(true).await.unwrap();
        assert!(matches!(status.state, State::FetchError));
        assert!(!status.available);
        assert_eq!(status.behind, 0);
        assert!(status.error.contains("network timeout"));
    }
}
