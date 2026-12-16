use super::{
    options::Options,
    platform::{self, Stop},
    tcp,
    tesla::Tesla,
    vision, Error,
};
use crate::wire;
use openpilot_logging::{Fields, Value};
use openpilot_params::Params;
use std::{
    net::UdpSocket,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::Duration,
};

fn device_ip() -> Result<String, std::io::Error> {
    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.connect("8.8.8.8:80")?;
    Ok(socket.local_addr()?.ip().to_string())
}

pub fn run(options: Options) -> Result<(), Error> {
    let stop = Stop::new()?;
    let interrupted = Arc::clone(&stop.requested);
    let (sender, receiver) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("xiaoge-main".to_owned())
        .spawn(move || {
            let result = owner(options, &interrupted);
            if sender.send(result).is_err() && !interrupted.load(Ordering::Acquire) {
                eprintln!("Xiaoge main result receiver closed");
            }
        })?;
    loop {
        if stop.requested() {
            return Ok(());
        }
        match receiver.recv_timeout(Duration::from_millis(20)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(Error::Contract("Xiaoge owner stopped without result"))
            }
        }
    }
}

pub(crate) fn collect_broadcast_data(
    tesla_data: Option<[(&'static str, Value); 2]>,
) -> Option<Fields> {
    let values = tesla_data?;
    let mut car_state = Fields::new();
    car_state.extend(
        values
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    let mut data = Fields::new();
    data.insert("carState".to_owned(), Value::Object(car_state));
    Some(data)
}

fn broadcast_step(
    tesla_data: Option<[(&'static str, Value); 2]>,
    sequence: &mut u64,
    timestamp: impl FnOnce() -> Result<f64, Error>,
    ip: &str,
    mut send: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<bool, Error> {
    let Some(data) = collect_broadcast_data(tesla_data) else {
        return Ok(false);
    };
    let packet = wire::packet(*sequence, timestamp()?, ip, data)?;
    send(&packet)?;
    *sequence = sequence
        .checked_add(1)
        .ok_or(Error::Contract("TCP sequence overflow"))?;
    Ok(true)
}

fn owner(options: Options, interrupted: &Arc<AtomicBool>) -> Result<(), Error> {
    let ip = match &options.device_ip {
        Some(ip) => ip.clone(),
        None => device_ip().unwrap_or_else(|_| "127.0.0.1".to_owned()),
    };
    let params = Params::for_runtime()?;
    let running = Arc::new(AtomicBool::new(true));
    let clients = Arc::new(Mutex::new(Vec::new()));
    let _tcp = tcp::start(options.tcp, Arc::clone(&clients), Arc::clone(&running))?;
    let root = options.root.clone();
    let assets = options.assets.clone();
    let config = options.config.clone();
    let http = options.http;
    let vision_running = Arc::clone(&running);
    let _vision = thread::Builder::new()
        .name("xiaoge-vision".to_owned())
        .spawn(move || {
            if let Err(error) = vision::run(
                vision::Options {
                    root,
                    assets,
                    config,
                    address: http,
                },
                vision_running,
            ) {
                eprintln!("Xiaoge vision server error: {error}");
            }
        })?;
    let mut tesla = Tesla::default();
    let mut sequence = 0u64;
    let mut ticks = 0u64;
    let mut next = None;
    let result = (|| {
        while running.load(Ordering::Acquire) && !interrupted.load(Ordering::Acquire) {
            broadcast_step(
                tesla.collect(&params, &options.root)?,
                &mut sequence,
                platform::monotonic,
                &ip,
                |packet| tcp::broadcast(&clients, packet),
            )?;
            ticks = ticks
                .checked_add(1)
                .ok_or(Error::Contract("frame counter overflow"))?;
            let deadline = match next {
                Some(value) => value,
                None => platform::monotonic()? + 0.05,
            };
            next = Some(deadline + 0.05);
            let remaining = deadline - platform::monotonic()?;
            if remaining > 0.0 {
                platform::sleep(remaining)?;
            }
            if options.frames.is_some_and(|frames| ticks >= frames.get()) {
                break;
            }
        }
        Ok::<_, Error>(())
    })();
    if let Err(error) = result {
        eprintln!("XiaogeDataBroadcaster error: {error}");
    }
    running.store(false, Ordering::Release);
    tcp::shutdown(&clients)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn collect_broadcast_data_contains_only_tesla_fields_when_present() {
        assert_eq!(collect_broadcast_data(None), None);
        let data = collect_broadcast_data(Some([
            ("stopLineDist", Value::Float(42.5)),
            ("trafficLightColor", Value::Integer(2)),
        ]))
        .unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&data.to_json().unwrap()).unwrap();
        assert_eq!(
            parsed,
            json!({
                "carState": {
                    "stopLineDist": 42.5,
                    "trafficLightColor": 2
                }
            })
        );
    }

    #[test]
    fn broadcast_step_skips_empty_frames_and_only_increments_sequence_when_sent() {
        let mut sequence = 0u64;
        let mut sent = Vec::<Vec<u8>>::new();

        // Absent Tesla traffic data: no broadcast, no sequence increment.
        let mut timestamp_called = false;
        for _ in 0..3 {
            let emitted = broadcast_step(
                None,
                &mut sequence,
                || {
                    timestamp_called = true;
                    Ok(0.0)
                },
                "127.0.0.1",
                |packet| {
                    sent.push(packet.to_vec());
                    Ok(())
                },
            )
            .unwrap();
            assert!(!emitted);
        }
        assert!(!timestamp_called);
        assert!(sent.is_empty());
        assert_eq!(sequence, 0);

        // Valid Tesla traffic data emits packet with sequence 0 and advances sequence to 1.
        let emitted = broadcast_step(
            Some([
                ("stopLineDist", Value::Float(80.0)),
                ("trafficLightColor", Value::Integer(1)),
            ]),
            &mut sequence,
            || Ok(12.5),
            "127.0.0.1",
            |packet| {
                sent.push(packet.to_vec());
                Ok(())
            },
        )
        .unwrap();
        assert!(emitted);
        assert_eq!(sequence, 1);
        assert_eq!(sent.len(), 1);
        let first: serde_json::Value = serde_json::from_slice(&sent[0]).unwrap();
        assert_eq!(first["version"], 1);
        assert_eq!(first["sequence"], 0);
        assert_eq!(first["timestamp"], 12.5);
        assert_eq!(first["ip"], "127.0.0.1");
        assert_eq!(
            first["data"],
            json!({"carState": {"stopLineDist": 80.0, "trafficLightColor": 1}})
        );

        // Intervening absent frame does not increment sequence.
        assert!(!broadcast_step(None, &mut sequence, || Ok(12.55), "127.0.0.1", |packet| {
            sent.push(packet.to_vec());
            Ok(())
        })
        .unwrap());
        assert_eq!(sequence, 1);
        assert_eq!(sent.len(), 1);

        // Next valid frame gets sequence 1 (contiguous with previous emission).
        assert!(broadcast_step(
            Some([
                ("stopLineDist", Value::Float(25.0)),
                ("trafficLightColor", Value::Integer(2)),
            ]),
            &mut sequence,
            || Ok(12.6),
            "127.0.0.1",
            |packet| {
                sent.push(packet.to_vec());
                Ok(())
            },
        )
        .unwrap());
        assert_eq!(sequence, 2);
        assert_eq!(sent.len(), 2);
        let second: serde_json::Value = serde_json::from_slice(&sent[1]).unwrap();
        assert_eq!(second["sequence"], 1);
        assert_eq!(
            second["data"],
            json!({"carState": {"stopLineDist": 25.0, "trafficLightColor": 2}})
        );
    }
}
