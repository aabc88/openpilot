use super::{flags as f, parameters::setting_int, state::State, Error};
use crate::{
    ecu::{self, DisableConfig, EcuAddress},
    firmware_query::StartupIo,
    query::{ParallelQuery, QueryConfig, Target},
};

pub fn init(state: &mut State, io: &mut impl StartupIo) -> Result<(), Error> {
    state
        .param_writes
        .push(("LongitudinalPersonalityMax".to_owned(), b"4".to_vec()));
    let config = &state.config;
    let bosch_passive = config.ext_flags & f::ext::BOSCH_RADAR != 0
        && setting_int(&state.settings, "EnableRadarTracks")? > 0;
    let pedal = super::pedal::configured(&config.candidate, config.flags).is_some();
    if config.longitudinal && config.flags & f::CAMERA_SCC == 0 && !pedal && !bosch_passive {
        let target = if config.flags & f::HDA2 != 0 {
            EcuAddress(0x730, None, config.bus.ecan)
        } else {
            EcuAddress(0x7d0, None, 0)
        };
        ecu::disable(
            DisableConfig {
                target,
                communication_request: &[0x28, 0x83, 1],
                timeout: 0.1,
                retry: 10,
            },
            io,
        );
    }
    if setting_int(&state.settings, "EnableRadarTracks")? > 0
        && config.flags & f::CANFD == 0
        && !pedal
        && !bosch_passive
    {
        let result = enable_tracks(
            if config.flags & f::CAMERA_SCC != 0 {
                2
            } else {
                0
            },
            io,
            &mut state.inputs.diagnostics.prints,
        );
        state.settings.put_bool("EnableRadarTracksResult", result)?;
    }
    if config.flags & f::ENABLE_BLINKERS != 0 {
        ecu::disable(
            DisableConfig {
                target: EcuAddress(0x7b1, None, config.bus.ecan),
                communication_request: &[0x28, 0x83, 1],
                timeout: 0.1,
                retry: 10,
            },
            io,
        );
    }
    Ok(())
}

fn enable_tracks(bus: u8, io: &mut impl StartupIo, prints: &mut Vec<String>) -> bool {
    prints.push("################ Try To Enable Radar Tracks ####################".into());
    let result = tracks_query(bus, io, prints);
    let result = match result {
        Ok(result) => result,
        Err(error) => {
            prints.push(format!("Failed : {error}"));
            false
        }
    };
    prints.push("################ END Try to enable radar tracks".into());
    result
}

fn tracks_query(
    bus: u8,
    io: &mut impl StartupIo,
    prints: &mut Vec<String>,
) -> Result<bool, crate::query::Error> {
    let targets = [Target(0x7d0, None)];
    let mut query = ParallelQuery::new(QueryConfig {
        bus,
        targets: &targets,
        request: &[vec![0x10, 7]],
        response: &[vec![0x50, 7]],
        response_offset: 8,
        functional_addrs: &[],
        response_pending_timeout: 10.,
    })?;
    if query.get_data(0.1, 60., io)?.is_empty() {
        return Ok(false);
    }
    prints.push("ecu write data by id ...".into());
    let mut write = ParallelQuery::new(QueryConfig {
        bus,
        targets: &targets,
        request: &[vec![0x2e, 1, 0x42, 0, 0, 0, 1, 0, 1]],
        response: &[vec![0x68]],
        response_offset: 8,
        functional_addrs: &[],
        response_pending_timeout: 10.,
    })?;
    let result = write.get_data(0., 60., io)?;
    prints.push(format!(
        "result= {{{}}}",
        result
            .iter()
            .map(|(target, data)| format!(
                "({}, None): {}",
                target.0,
                crate::vehicle_params::bytes_repr(data)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        brands::hyundai::{bus::CanBus, config::CarConfig, state::CanSetup},
        isotp,
        query::QueryIo,
    };
    use openpilot_can::Frame;
    use openpilot_params::Params;
    use std::path::Path;

    struct DummyStartupIo;
    impl QueryIo for DummyStartupIo {
        fn receive(&mut self, _wait_for_one: bool) -> Result<Vec<Vec<Frame>>, isotp::Error> {
            Ok(Vec::new())
        }
        fn send(&mut self, _frames: &[Frame]) -> Result<(), isotp::Error> {
            Ok(())
        }
        fn sleep(&mut self, _seconds: f64) -> Result<(), isotp::Error> {
            Ok(())
        }
        fn now(&mut self) -> f64 {
            0.
        }
    }
    impl StartupIo for DummyStartupIo {
        fn set_obd_multiplexing(&mut self, _enabled: bool) -> Result<(), isotp::Error> {
            Ok(())
        }
    }

    #[test]
    fn init_queues_longitudinal_personality_max_as_nonblocking_write() {
        let dir = tempfile::tempdir().unwrap();
        let params = Params::open(dir.path(), "d").unwrap();
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../opendbc_repo/opendbc/dbc/hyundai_canfd_generated.dbc");
        let cfg = CarConfig {
            candidate: "KIA_EV6".into(),
            flags: f::CANFD | f::CAMERA_SCC,
            ext_flags: 0,
            bsm: true,
            longitudinal: true,
            pcm: false,
            wheel_speed_factor: 1.,
            wheelbase: 2.9,
            steer_ratio: 16.,
            bus: CanBus {
                ecan: 0,
                acan: 1,
                cam: 2,
            },
            kick: false,
            kick_no_lever: false,
            kick_alt_stalk: false,
            kick_no_stock: false,
            classic_cgw: false,
        };
        let mut state = State::new(
            cfg,
            params,
            CanSetup {
                path: &path,
                fingerprints: &[],
                now_ns: 0,
            },
        )
        .unwrap();
        let mut io = DummyStartupIo;
        init(&mut state, &mut io).unwrap();
        assert_eq!(
            state.param_writes,
            vec![("LongitudinalPersonalityMax".to_owned(), b"4".to_vec())]
        );
        // Must not have performed a blocking synchronous write on state.settings directly.
        assert_eq!(state.settings.get("LongitudinalPersonalityMax").unwrap(), None);
    }
}
