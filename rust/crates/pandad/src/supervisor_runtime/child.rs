use openpilot_process_supervision::{CapturedCommand, Error};
use signal_hook::{
    consts::{SIGCHLD, SIGINT},
    iterator::{Handle, Signals},
};
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    },
    thread::JoinHandle,
};

#[derive(Default)]
struct State {
    active: bool,
    interrupts: Vec<bool>,
}
pub struct Children {
    state: Arc<(Mutex<State>, Condvar)>,
    exit: Arc<AtomicBool>,
    handle: Handle,
    thread: Option<JoinHandle<()>>,
}
impl Children {
    pub fn new() -> io::Result<Self> {
        let mut signals = Signals::new([SIGINT, SIGCHLD])?;
        let handle = signals.handle();
        let state = Arc::new((Mutex::new(State::default()), Condvar::new()));
        let exit = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_exit = exit.clone();
        let thread = std::thread::Builder::new()
            .name("panda-signals".into())
            .spawn(move || {
                for signal in &mut signals {
                    let (mutex, wake) = &*worker_state;
                    let mut state = match mutex.lock() {
                        Ok(state) => state,
                        Err(_) => break,
                    };
                    if signal == SIGINT {
                        worker_exit.store(true, Ordering::Release);
                        let forward = state.active;
                        state.interrupts.push(forward);
                    }
                    wake.notify_all();
                }
            })?;
        Ok(Self {
            state,
            exit,
            handle,
            thread: Some(thread),
        })
    }
    pub fn requested(&self) -> bool {
        self.exit.load(Ordering::Acquire)
    }
    pub fn take_interrupts(&self) -> io::Result<usize> {
        let mut state = self
            .state
            .0
            .lock()
            .map_err(|_| io::Error::other("Panda child lock poisoned"))?;
        Ok(std::mem::take(&mut state.interrupts).len())
    }
    pub fn run(
        &self,
        command: &CapturedCommand,
        interrupted: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        // Serialize the exit check, spawn and registration with the signal thread.
        let state = self
            .state
            .0
            .lock()
            .map_err(|_| io::Error::other("Panda child lock poisoned"))?;
        if self.requested() {
            return Ok(());
        }
        if state.active {
            return Err(
                io::Error::new(io::ErrorKind::AlreadyExists, "Panda child already active").into(),
            );
        }
        let mut child =
            command.spawn_inherited_with_env(&[("MANAGER_DAEMON".into(), "pandad".into())])?;
        self.monitor(state, &mut child.process, interrupted)
    }

    fn monitor(
        &self,
        mut state: std::sync::MutexGuard<'_, State>,
        child: &mut std::process::Child,
        mut interrupted: impl FnMut() -> Result<(), Error>,
    ) -> Result<(), Error> {
        state.active = true;
        let result = loop {
            let poll = (|| -> Result<bool, Error> {
                for forward in std::mem::take(&mut state.interrupts) {
                    interrupted()?;
                    if forward && child.try_wait()?.is_none() {
                        let pid = i32::try_from(child.id())
                            .ok()
                            .and_then(rustix::process::Pid::from_raw)
                            .ok_or_else(|| io::Error::other("invalid Panda child PID"))?;
                        match rustix::process::kill_process(pid, rustix::process::Signal::INT) {
                            Ok(()) | Err(rustix::io::Errno::SRCH) => (),
                            Err(error) => return Err(io::Error::from(error).into()),
                        }
                    }
                }
                Ok(child.try_wait()?.is_some())
            })();
            match poll {
                Ok(true) => break Ok(()),
                Err(error) => break Err(error),
                Ok(false) => (),
            }
            state = match self.state.1.wait(state) {
                Ok(guard) => guard,
                Err(poison) => {
                    state = poison.into_inner();
                    break Err(io::Error::other("Panda child lock poisoned").into());
                }
            };
        };
        // Dropping std::process::Child alone leaves its process alive. Never
        // release ownership before reaping it, even if interrupt logging failed.
        if result.is_err() {
            let _ = child.kill();
            child.wait()?;
        }
        state.active = false;
        result
    }
}
impl Drop for Children {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exit_and_duplicate_owner_never_start_a_child() -> Result<(), Error> {
        let children = Children::new()?;
        let command = CapturedCommand {
            launcher: "/missing-panda-test".into(),
            cwd: "/".into(),
            argv: vec!["mock".into()],
        };
        children.state.0.lock().unwrap().active = true;
        let err = children.run(&command, || Ok(())).unwrap_err();
        assert!(err.to_string().contains("already active"));
        children.state.0.lock().unwrap().active = false;
        children.exit.store(true, Ordering::Release);
        children.run(&command, || Ok(()))
    }

    #[test]
    fn logging_failure_reaps_the_owned_process_before_restart() -> Result<(), Error> {
        let children = Children::new()?;
        let mut state = children.state.0.lock().unwrap();
        state.interrupts.push(true);
        let mut child = std::process::Command::new("/bin/sleep").arg("10").spawn()?;
        let failed = children.monitor(state, &mut child, || {
            Err(io::Error::other("test log failure").into())
        });
        assert!(failed.is_err());
        assert!(child.try_wait()?.is_some());
        let state = children.state.0.lock().unwrap();
        assert!(!state.active);
        assert!(state.interrupts.is_empty());
        let mut next = std::process::Command::new("/bin/true").spawn()?;
        children.monitor(state, &mut next, || Ok(()))?;
        assert!(!children.state.0.lock().unwrap().active);
        Ok(())
    }
}
