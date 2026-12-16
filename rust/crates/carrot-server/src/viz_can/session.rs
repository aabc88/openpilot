use super::{
    hub::{Pending, VizHub},
    Admission, Spec,
};
use crate::{
    web_sound::{socket, transport::Transport, Shutdown},
    Error,
};
use futures_util::{SinkExt, StreamExt};
use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
use tokio::{
    sync::{watch, Mutex, Notify},
    task::JoinSet,
};
use tokio_tungstenite::{
    tungstenite::{
        protocol::{frame::coding::CloseCode, CloseFrame, Role, WebSocketConfig},
        Message,
    },
    WebSocketStream,
};

pub(super) struct Launch {
    pub id: u64,
    pub upgrade: hyper::upgrade::OnUpgrade,
    pub spec: Spec,
    pub admission: Admission,
    pub hub: Rc<RefCell<VizHub>>,
    pub stop: watch::Receiver<Shutdown>,
    pub registrations: Rc<Notify>,
}

pub(super) async fn run(mut launch: Launch) -> Result<(), Error> {
    let _admission = launch.admission;
    if *launch.stop.borrow() == Shutdown::Force {
        return Ok(());
    }
    let upgraded = tokio::select! {
        result = launch.upgrade => result.map_err(|error| Error::Source(error.to_string()))?,
        _ = launch.stop.changed() => return Ok(()),
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(8 * 1024 * 1024))
        .max_frame_size(None)
        .reply_with_normal_close(true);
    let websocket = WebSocketStream::from_raw_socket(
        Transport::new(upgraded, launch.stop.clone()),
        Role::Server,
        Some(config),
    )
    .await;
    let (sink, stream) = websocket.split();
    let sink = Arc::new(Mutex::new(sink));
    tokio::select! {
        result = async { sink.lock().await.send(Message::text(launch.spec.hello)).await } => {
            result.map_err(|error| Error::Source(error.to_string()))?;
        }
        _ = launch.stop.changed() => return Ok(()),
    }
    let pending = Rc::new(Pending::new(launch.spec.kind));
    launch
        .hub
        .borrow_mut()
        .register(launch.id, Rc::clone(&pending));
    let mut tasks = JoinSet::new();
    let sender_sink = Arc::clone(&sink);
    tasks.spawn_local(async move { pending.send(sender_sink).await });
    launch.registrations.notify_one();
    let result = tokio::select! {
        result = socket::receive(Arc::clone(&sink), stream, launch.stop.clone()) => result,
        _ = tasks.join_next(), if !tasks.is_empty() => {
            close(&sink, "viz_send_timeout").await;
            socket::Exit::Drop
        }
    };
    launch.hub.borrow_mut().unregister(launch.id);
    launch.registrations.notify_one();
    tasks.abort_all();
    while tasks.join_next().await.is_some() {}
    socket::finish(sink, result, launch.stop).await
}

async fn close(sink: &socket::Sink, reason: &str) {
    match tokio::time::timeout(Duration::from_millis(750), async {
        sink.lock()
            .await
            .send(Message::Close(Some(CloseFrame {
                code: CloseCode::Error,
                reason: reason.to_owned().into(),
            })))
            .await
    })
    .await
    {
        Ok(Ok(())) | Ok(Err(_)) | Err(_) => {}
    }
}
