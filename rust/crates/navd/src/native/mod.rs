pub mod config;
mod diagnostics;
pub mod http;
mod http_body;
mod parameters;
mod ports;
mod publisher;
mod stop;
use crate::{
    position::{CarPark, CarrotFix, GpsFix, ParkedPosition, Sample},
    route::{RouteEngine, Tick},
    Error,
};
use num_traits::ToPrimitive;
use openpilot_beepd::Clock;
use openpilot_cereal::log_capnp::event;
use openpilot_logging::{producer::Factory, record::Level, Value};
use openpilot_messaging::{
    runtime::SubMaster,
    state::{Options as SubscriptionOptions, State},
};
use openpilot_params::Params;
use ports::NativePorts;
use publisher::Publisher;
use std::{num::NonZeroU64, path::PathBuf, time::Duration};
use stop::Stop;

#[derive(Debug, Default)]
pub struct Options {
    pub frames: Option<NonZeroU64>,
    pub mapbox_host: Option<String>,
    pub persist_root: Option<PathBuf>,
}

pub fn set_destination(argument: Option<&str>) -> Result<(), Error> {
    let params = Params::for_runtime()?;
    let destination = crate::destination::Destination::from_argument(argument)?;
    if destination.default_waypoint {
        println!("Setting to Taco Bell");
    }
    let value = destination.parameter()?;
    parameters::write_status(params.put("NavDestination", value.as_bytes()))?;
    // set_destination.py: a destination set here replaces Carrot Web's
    // session destination.
    let memory = Params::for_runtime_at(std::path::Path::new("/dev/shm/params"))?;
    parameters::write_status(memory.remove("NavDestinationTemporary"))?;
    if destination.default_waypoint {
        parameters::write_status(params.put(
            "NavDestinationWaypoints",
            b"[[-117.16020713111648, 32.71997612490662]]",
        ))?;
        println!("{}", value.replace('"', "'"));
        println!("[(-117.16020713111648, 32.71997612490662)]");
    } else {
        parameters::write_status(params.remove("NavDestinationWaypoints"))?;
    }
    Ok(())
}

pub fn timestamp() -> Result<u64, Error> {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (openpilot_beepd::monotonic_seconds(time)? * 1e9)
        .to_u64()
        .ok_or(Error::Runtime(
            "monotonic clock outside unsigned 64-bit range",
        ))
}

/// What `ParkedPosition` and the external-navigation check read, as navd.py's
/// SubMaster gives them; a service not heard yet is absent.
fn sample(state: &State, now: f64) -> Result<(Sample, bool), Error> {
    let mut sample = Sample {
        now,
        ..Sample::default()
    };
    let navi = state.topic("carrotNavi")?;
    let navi_live = navi.seen && navi.valid && navi.alive;
    let connected = navi_live
        && match navi.event()?.which().map_err(capnp::Error::from)? {
            event::CarrotNavi(value) => value?.get_connected(),
            _ => false,
        };
    let mut route_active = false;
    let carrot = state.topic("carrotMan")?;
    if carrot.seen {
        if let event::CarrotMan(value) = carrot.event()?.which().map_err(capnp::Error::from)? {
            let value = value?;
            route_active = value.get_external_route_active();
            sample.carrot = Some(CarrotFix {
                valid: carrot.valid,
                received: carrot.receive_time,
                position_source_empty: value.get_position_source()?.is_empty(),
                heading_valid: value.get_position_heading_valid(),
                fix_mono_ns: value.get_position_fix_mono_time(),
                position_mono_ns: value.get_position_mono_time(),
                latitude: f64::from(value.get_x_pos_lat()),
                longitude: f64::from(value.get_x_pos_lon()),
                angle: f64::from(value.get_x_pos_angle()),
                speed: f64::from(value.get_x_pos_speed()),
            });
        }
    }
    for name in ["gpsLocation", "gpsLocationExternal"] {
        let topic = state.topic(name)?;
        if !topic.seen {
            continue;
        }
        let gps = match topic.event()?.which().map_err(capnp::Error::from)? {
            event::GpsLocation(value) | event::GpsLocationExternal(value) => value?,
            _ => continue,
        };
        sample.gps.push(GpsFix {
            valid: topic.valid,
            has_fix: gps.get_has_fix(),
            received: topic.receive_time,
            log_mono_time: topic.log_mono_time,
            latitude: gps.get_latitude(),
            longitude: gps.get_longitude(),
            bearing: f64::from(gps.get_bearing_deg()),
            speed: f64::from(gps.get_speed()),
        });
    }
    let car = state.topic("carState")?;
    if car.seen {
        if let event::CarState(value) = car.event()?.which().map_err(capnp::Error::from)? {
            let value = value?;
            sample.car = Some(CarPark {
                valid: car.valid,
                alive: car.alive,
                received: car.receive_time,
                park: value.get_gear_shifter()
                    == Ok(openpilot_cereal::car_capnp::car_state::GearShifter::Park),
                standstill: value.get_standstill(),
                v_ego: f64::from(value.get_v_ego()),
            });
        }
    }
    let external = crate::external::external_navigation(
        navi_live,
        connected,
        carrot.seen && carrot.valid && carrot.alive,
        route_active,
    );
    Ok((sample, external))
}

fn decode_utf8_ignore(mut bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len());
    while !bytes.is_empty() {
        match std::str::from_utf8(bytes) {
            Ok(valid) => {
                output.push_str(valid);
                break;
            }
            Err(error) => {
                let (valid, rest) = bytes.split_at(error.valid_up_to());
                if let Ok(text) = std::str::from_utf8(valid) {
                    output.push_str(text);
                }
                let skip = error.error_len().unwrap_or(rest.len());
                bytes = &rest[skip..];
            }
        }
    }
    output
}

/// navd.py `refresh_token`: `MAPBOX_TOKEN`, else `MapboxPublicKey`.
fn token(params: &Params) -> Result<String, Error> {
    token_with_env(std::env::var_os("MAPBOX_TOKEN"), params)
}

fn token_with_env(
    env_token: Option<std::ffi::OsString>,
    params: &Params,
) -> Result<String, Error> {
    // carrot 0bf62edd4: a pasted key often carries a newline or spaces.
    if let Some(token) = env_token {
        let token = decode_utf8_ignore(token.as_encoded_bytes());
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let bytes = match params.get("MapboxPublicKey") {
        Ok(Some(bytes)) if !bytes.is_empty() => bytes,
        Ok(_) | Err(openpilot_params::Error::Io(_)) => return Ok(String::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(decode_utf8_ignore(&bytes).trim().to_owned())
}

fn ui_pid(state: &State) -> Result<Option<i32>, Error> {
    let event::ManagerState(manager) = state
        .topic("managerState")?
        .event()?
        .which()
        .map_err(capnp::Error::from)?
    else {
        return Err(Error::Runtime(
            "managerState service has a different event type",
        ));
    };
    for process in manager?.get_processes()? {
        if process.get_running()
            && process
                .get_name()?
                .to_str()
                .map_err(|_| Error::Runtime("manager name is not UTF-8"))?
                == "ui"
        {
            return Ok(Some(process.get_pid()));
        }
    }
    Ok(None)
}

pub fn run(options: Options) -> Result<(), Error> {
    let stop = Stop::new()?;
    let factory = Factory::for_runtime()?;
    factory.bind_global(
        [("daemon".into(), Value::Text("navd".into()))]
            .into_iter()
            .collect(),
    )?;
    let publisher = Publisher::new()?;
    let mut subscriber = SubMaster::for_runtime(
        &[
            "managerState",
            "carrotMan",
            "carrotNavi",
            "gpsLocation",
            "gpsLocationExternal",
            "carState",
        ],
        SubscriptionOptions::default(),
    )?;
    let mut ports = NativePorts {
        params: Params::for_runtime()?,
        memory: Params::for_runtime_at(std::path::Path::new("/dev/shm/params"))?,
        logger: factory.logger(),
        publisher,
        stop: &stop,
        pending: None,
    };
    let mut parked = ParkedPosition::default();
    let mut engine = RouteEngine::new_configured(&mut ports, |ports| {
        config::load(&ports.params, &mut ports.logger, &options)
    })?;
    let clock = openpilot_beepd::SystemClock;
    let mut next = None;
    let mut frame = 0_u64;
    let result = (|| loop {
        stop.check()?;
        subscriber.update(Duration::ZERO)?;
        let now = clock.monotonic()?;
        if subscriber.state.topic("managerState")?.updated
            && engine.update_ui_pid(ui_pid(&subscriber.state)?, now)
        {
            diagnostics::text(
                &mut ports.logger,
                Level::Warning,
                "UI restarting, sending route".into(),
            );
            println!("########## UI restarting, sending route");
        }
        let (sample, external) = sample(&subscriber.state, now)?;
        let tick = Tick {
            now,
            // navd polls at 1 Hz: a 1.5 s gap still counts as continuous.
            position: parked.update(&sample, 1.5),
            external,
            token: token(&ports.params)?,
        };
        engine.update(tick, &mut ports)?;
        let deadline = match next {
            Some(value) => value,
            None => clock.monotonic()? + 1.,
        };
        let remaining = deadline - clock.monotonic()?;
        next = Some(deadline + 1.);
        if remaining < 0. {
            println!(
                "openpilot.selfdrive.navd.navd lagging by {:.2} ms",
                -remaining * 1000.
            );
        }
        if remaining > 0. {
            stop.wait(openpilot_beepd::sleep_duration(remaining)?)?;
        }
        frame = frame.saturating_add(1);
        if options.frames.is_some_and(|limit| frame >= limit.get()) {
            return Ok(());
        }
    })();
    match result {
        Err(Error::Interrupted) => {
            diagnostics::text(
                &mut ports.logger,
                Level::Warning,
                "child openpilot.selfdrive.navd.navd got SIGINT".into(),
            );
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        os::unix::ffi::OsStringExt,
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(prefix: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "openpilot-navd-{prefix}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn decode_utf8_ignore_strips_invalid_bytes_like_python_errors_ignore() {
        assert_eq!(decode_utf8_ignore(b""), "");
        assert_eq!(decode_utf8_ignore(b"pk.clean"), "pk.clean");
        assert_eq!(decode_utf8_ignore(b"pk.\xffabc\xfe123\x80"), "pk.abc123");
        assert_eq!(decode_utf8_ignore(b"pk.\xe2\x82"), "pk.");
        assert_eq!(decode_utf8_ignore(b"pk.\xe2\x82xyz"), "pk.xyz");
        assert_eq!(decode_utf8_ignore(b"pk.\xc3\xa9\xffok"), "pk.\u{e9}ok");
        assert_eq!(decode_utf8_ignore(b"\xff\xfe\x80"), "");
    }

    #[test]
    fn mapbox_public_key_ignores_invalid_utf8_bytes_instead_of_dropping_token() {
        let dir = TempDir::new("token");
        let params = Params::open(&dir.0, "d").unwrap();

        assert_eq!(token_with_env(None, &params).unwrap(), "");

        params
            .put("MapboxPublicKey", b"  pk.eyJ1\xff\xfeIjoi\x80test  \n")
            .unwrap();
        assert_eq!(token_with_env(None, &params).unwrap(), "pk.eyJ1Ijoitest");

        assert_eq!(
            token_with_env(Some(OsString::from("  \n\t ")), &params).unwrap(),
            "pk.eyJ1Ijoitest"
        );

        assert_eq!(
            token_with_env(
                Some(OsString::from_vec(b" pk.env\xff123 \n".to_vec())),
                &params
            )
            .unwrap(),
            "pk.env123"
        );

        params.put("MapboxPublicKey", b"\xff\xfe\x80").unwrap();
        assert_eq!(token_with_env(None, &params).unwrap(), "");
    }
}
