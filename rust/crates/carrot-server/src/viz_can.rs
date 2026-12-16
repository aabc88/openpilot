//! Live-view Viz WebSocket endpoints (`/ws/viz` and `/ws/viz_can`) ported from
//! `openpilot/selfdrive/ssikssik/server/features/viz_can.py`.
pub mod http;
pub mod hub;
mod owner;
pub mod pack;
mod session;
#[cfg(test)]
mod tests;

pub use hub::{BrandReader, Clock, Messaging, MonotonicClock, MsgqMessaging, ParamsBrandReader, Socket, VizHub};
pub use pack::{age_ms, is_wanted, mux, pack_raw, pack_records, CanBatch, CanFrame};

use crate::{web_sound::Shutdown, Error};
use openpilot_params::Params;
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    thread::JoinHandle,
};
use tokio::sync::{mpsc, watch};

pub const VERSION: u8 = 2;
pub const INTERVAL_MS: u64 = 100;
pub const CAN_NAME: &str = "vizCan";
pub const MAX_FRAMES: usize = 4000;
pub const SERVICE_INTERVALS: [(&str, f64); 7] = [
    ("carState", 0.1),
    ("modelV2", 0.1),
    ("radarState", 0.1),
    ("carControl", 0.2),
    ("selfdriveState", 0.4),
    ("carrotMan", 0.5),
    ("carrotNavi", 1.0),
];

pub fn is_opt_in_service(name: &str) -> bool {
    name == "carrotNavi"
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClientKind {
    Viz,
    VizNavi,
    Can,
}

impl ClientKind {
    pub fn wants_services(self) -> bool {
        matches!(self, Self::Viz | Self::VizNavi)
    }

    pub fn wants_navi(self) -> bool {
        matches!(self, Self::VizNavi)
    }
}

pub(super) struct Spec {
    pub kind: ClientKind,
    pub hello: String,
}

pub(super) enum Command {
    Launch {
        upgrade: hyper::upgrade::OnUpgrade,
        spec: Spec,
        admission: Admission,
    },
}

struct Counter {
    active: AtomicUsize,
    changed: watch::Sender<()>,
}

pub(super) struct Admission(Arc<Counter>);

impl Drop for Admission {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
        self.0.changed.send_replace(());
    }
}

pub struct Service {
    commands: mpsc::Sender<Command>,
    stop: watch::Sender<Shutdown>,
    quiescing: AtomicBool,
    count: Arc<Counter>,
    owner: Mutex<Option<JoinHandle<Result<(), Error>>>>,
}

impl Service {
    pub fn start(params: Option<Params>) -> Result<Arc<Self>, Error> {
        Self::start_with(move || {
            VizHub::new(
                Box::new(MsgqMessaging),
                Arc::new(ParamsBrandReader(params)),
                Box::new(MonotonicClock),
            )
        })
    }

    pub fn start_with<F>(factory: F) -> Result<Arc<Self>, Error>
    where
        F: FnOnce() -> VizHub + Send + 'static,
    {
        let (commands, receiver) = mpsc::channel(64);
        let (stop, stopped) = watch::channel(Shutdown::Running);
        let (changed, _) = watch::channel(());
        let owner = std::thread::Builder::new()
            .name("carrot-viz".into())
            .spawn(move || {
                let hub = factory();
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?
                    .block_on(
                        tokio::task::LocalSet::new().run_until(owner::run(receiver, stopped, hub)),
                    )
            })?;
        Ok(Arc::new(Self {
            commands,
            stop,
            quiescing: AtomicBool::new(false),
            count: Arc::new(Counter {
                active: AtomicUsize::new(0),
                changed,
            }),
            owner: Mutex::new(Some(owner)),
        }))
    }

    pub fn is_idle(&self) -> bool {
        self.count.active.load(Ordering::SeqCst) == 0
    }

    pub fn subscribe(&self) -> watch::Receiver<()> {
        self.count.changed.subscribe()
    }

    pub fn quiesce(&self) {
        self.quiescing.store(true, Ordering::SeqCst);
        self.stop.send_if_modified(|state| {
            if *state == Shutdown::Running {
                *state = Shutdown::Quiescing;
                true
            } else {
                false
            }
        });
    }

    pub fn force(&self) {
        self.quiesce();
        self.stop.send_replace(Shutdown::Force);
    }

    pub(super) async fn launch(
        &self,
        upgrade: hyper::upgrade::OnUpgrade,
        spec: Spec,
    ) -> Result<(), Error> {
        if self.quiescing.load(Ordering::SeqCst) {
            return Err(Error::Source("viz hub unavailable".into()));
        }
        self.count.active.fetch_add(1, Ordering::SeqCst);
        self.count.changed.send_replace(());
        self.commands
            .send(Command::Launch {
                upgrade,
                spec,
                admission: Admission(Arc::clone(&self.count)),
            })
            .await
            .map_err(|_| Error::Source("viz hub unavailable".into()))
    }

    pub async fn shutdown(&self) -> Result<(), Error> {
        self.force();
        let owner = self
            .owner
            .lock()
            .map_err(|_| Error::Source("viz owner lock poisoned".into()))?
            .take();
        if let Some(owner) = owner {
            tokio::task::spawn_blocking(move || join(owner))
                .await
                .map_err(|error| Error::Source(error.to_string()))??;
        }
        Ok(())
    }
}

fn join(owner: JoinHandle<Result<(), Error>>) -> Result<(), Error> {
    owner
        .join()
        .map_err(|_| Error::Source("viz owner panicked".into()))?
}

impl Drop for Service {
    fn drop(&mut self) {
        self.force();
        match self.owner.get_mut() {
            Ok(owner) => {
                if let Some(owner) = owner.take() {
                    if let Err(error) = join(owner) {
                        eprintln!("viz cleanup: {error}");
                    }
                }
            }
            Err(error) => eprintln!("viz cleanup: {error}"),
        }
    }
}
