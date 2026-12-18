use super::{hub::VizHub, session, Command};
use crate::{web_sound::Shutdown, Error};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch, Notify},
    task::JoinSet,
};

pub(super) async fn run(
    mut commands: mpsc::Receiver<Command>,
    mut stop: watch::Receiver<Shutdown>,
    hub: VizHub,
) -> Result<(), Error> {
    let brand_reader = hub.brand_reader();
    let hub = Rc::new(RefCell::new(hub));
    let mut sessions = JoinSet::new();
    let mut next_id = 0_u64;
    let mut wake: Option<tokio::time::Instant> = None;
    let registrations = Rc::new(Notify::new());
    loop {
        if *stop.borrow() == Shutdown::Force {
            break;
        }
        if hub.borrow().is_empty() {
            wake = None;
        } else if wake.is_none() {
            wake = Some(tokio::time::Instant::now());
        }
        tokio::select! {
            changed = stop.changed() => {
                if changed.is_err() || *stop.borrow() == Shutdown::Force {
                    break;
                }
            }
            command = commands.recv() => match command {
                Some(Command::Launch { upgrade, spec, admission }) => {
                    next_id = next_id.wrapping_add(1);
                    sessions.spawn_local(session::run(session::Launch {
                        id: next_id,
                        upgrade,
                        spec,
                        admission,
                        hub: Rc::clone(&hub),
                        stop: stop.clone(),
                        registrations: Rc::clone(&registrations),
                    }));
                }
                None => break,
            },
            _ = tokio::time::sleep_until(
                wake.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86400))
            ), if wake.is_some() => {
                let tick_state = hub.borrow_mut().poll_services();
                if let Some(state) = tick_state {
                    let mut gm_update = None;
                    let mut forced = false;
                    if state.need_brand_check {
                        let reader = Arc::clone(&brand_reader);
                        let mut handle = tokio::task::spawn_blocking(move || reader.brand());
                        loop {
                            tokio::select! {
                                result = &mut handle => {
                                    gm_update = Some(result.unwrap_or_default() == "gm");
                                    break;
                                }
                                changed = stop.changed() => {
                                    if changed.is_err() || *stop.borrow() == Shutdown::Force {
                                        forced = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if forced {
                        break;
                    }
                    let delay = hub.borrow_mut().poll_can_and_finish(state, gm_update);
                    wake = delay.map(|delay| tokio::time::Instant::now() + delay);
                } else {
                    wake = None;
                }
            }
            _ = registrations.notified() => {
                if hub.borrow().is_empty() {
                    wake = None;
                } else if wake.is_none() {
                    wake = Some(tokio::time::Instant::now());
                }
            }
            _ = sessions.join_next(), if !sessions.is_empty() => {}
        }
    }
    commands.close();
    while commands.try_recv().is_ok() {}
    drop(commands);
    sessions.abort_all();
    while sessions.join_next().await.is_some() {}
    hub.borrow_mut().reset();
    Ok(())
}
