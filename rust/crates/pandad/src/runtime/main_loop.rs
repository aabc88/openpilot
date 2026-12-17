use super::{
    effects::{Effects, PeripheralEffects},
    platform, Error, Shared,
};
use crate::{
    can_io::BulkTransport, device::Control, health::Health, inputs::Inputs, peripheral::Peripheral,
    safety::Safety, state, state_wire,
};
use openpilot_cereal::{car_capnp::car_params::SafetyModel, log_capnp::event};
use openpilot_logging::record::Level;
use openpilot_messaging::{runtime::PubMaster, services};
use openpilot_msgq::{MultiSubscriber, Subscription};
use openpilot_params::Params;
use std::{sync::atomic::Ordering, time::Duration};

struct InputReader {
    subscriber: MultiSubscriber,
    state: Inputs,
}

impl InputReader {
    fn new(names: &[&str]) -> Result<Self, Error> {
        let specifications = names
            .iter()
            .map(|name| {
                let service =
                    services::lookup(name).ok_or(Error::Contract("missing Panda input service"))?;
                Ok(Subscription {
                    endpoint: name,
                    capacity: service.queue_size,
                    polled: true,
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        let simulation = std::env::var_os("SIMULATION").is_some_and(|value| value == "1");
        let frequency = services::lookup("selfdriveState")
            .ok_or(Error::Contract("missing selfdriveState service"))?
            .frequency as f32;
        Ok(Self {
            subscriber: MultiSubscriber::for_runtime(&specifications)?,
            state: Inputs::new(simulation, frequency),
        })
    }

    fn update(&mut self) -> Result<u64, Error> {
        let ready = self.subscriber.poll_ready(Duration::ZERO)?;
        let now = platform::now_ns();
        let mut messages = Vec::with_capacity(ready.len());
        for index in ready {
            if let Some(bytes) = self.subscriber.receive_one(index)? {
                messages.push(bytes);
            }
        }
        self.state.update(now, &messages)?;
        Ok(now)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MainLoopSchedule {
    peripheral_control: bool,
    panda_state: bool,
    peripheral_state: bool,
    serial_read: bool,
}

fn main_loop_schedule(frame: u64) -> MainLoopSchedule {
    MainLoopSchedule {
        peripheral_control: true,
        panda_state: frame.is_multiple_of(2),
        peripheral_state: frame % 10 == 1,
        serial_read: frame % 2 == 1,
    }
}

struct CachedHealthEffects<'a, 'b> {
    inner: &'a mut Effects<'b>,
    peripheral_health: &'a mut Option<Health>,
}

impl state::Effects for CachedHealthEffects<'_, '_> {
    type Error = Error;

    fn identities(&self) -> &[state::Identity] {
        self.inner.identities()
    }
    fn health(&mut self, index: usize) -> Result<Option<Health>, Error> {
        if index == 0 {
            *self.peripheral_health = None;
        }
        let health = self.inner.health(index)?;
        if index == 0 {
            *self.peripheral_health = health;
        }
        Ok(health)
    }
    fn can_health(
        &mut self,
        index: usize,
        bus: u16,
    ) -> Result<Option<crate::health::CanHealth>, Error> {
        self.inner.can_health(index, bus)
    }
    fn healthy(&self, index: usize) -> bool {
        self.inner.healthy(index)
    }
    fn set_safety(&mut self, index: usize, model: u16) -> Result<(), Error> {
        self.inner.set_safety(index, model)
    }
    fn set_power_saving(&mut self, index: usize, value: bool) -> Result<(), Error> {
        self.inner.set_power_saving(index, value)
    }
    fn publish(&mut self, states: &[state::Snapshot], valid: bool) -> Result<(), Error> {
        self.inner.publish(states, valid)
    }
    fn list_usb(&mut self) -> Result<Vec<Vec<u8>>, Error> {
        self.inner.list_usb()
    }
    fn heartbeat(&mut self, index: usize, engaged: bool) -> Result<(), Error> {
        self.inner.heartbeat(index, engaged)
    }
    fn request_exit(&mut self) {
        self.inner.request_exit()
    }
    fn diagnostic(&mut self, event: state::Diagnostic<'_>) -> Result<(), Error> {
        self.inner.diagnostic(event)
    }
}

fn resolve_peripheral_power<E>(
    hardware_power: (u32, u32),
    cached_health: Option<Health>,
    fallback_health: impl FnOnce() -> Result<Option<Health>, E>,
) -> Result<(u32, u32), E> {
    let (mut voltage, mut current) = hardware_power;
    if voltage == 0 && current == 0 {
        let health = match cached_health {
            Some(health) => Some(health),
            None => fallback_health()?,
        };
        if let Some(health) = health {
            voltage = health.voltage;
            current = health.current;
        }
    }
    Ok((voltage, current))
}

fn peripheral_state(
    shared: &Shared,
    publisher: &mut PubMaster,
    cached_health: Option<Health>,
) -> Result<(), Error> {
    let panda = &shared.pandas[0];
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder<'_>>();
    event.set_log_mono_time(platform::now_ns());
    event.set_valid(panda.transport().comms_healthy());
    let mut output = event.init_peripheral_state();
    state_wire::raw_enum(
        output.reborrow().into(),
        "pandaType",
        u16::from(panda.hardware_type()),
    )?;
    let started = platform::seconds() * 1000.0;
    let hardware_power = shared.hardware.power();
    let elapsed = platform::seconds() * 1000.0 - started;
    if elapsed > 50.0 {
        shared
            .logs
            .write(Level::Warning, format!("reading hwmon took {elapsed:.6}ms"));
    }
    let (voltage, current) =
        resolve_peripheral_power(hardware_power, cached_health, || -> Result<_, Error> {
            Ok(panda.health()?)
        })?;
    output.set_voltage(voltage);
    output.set_current(current);
    output.set_fan_speed_rpm(panda.fan_speed()?);
    publisher.send(
        "peripheralState",
        &capnp::serialize::write_message_to_words(&message),
    )?;
    Ok(())
}

pub fn run(shared: &Shared, frames: Option<u64>) -> Result<(), Error> {
    let params = Params::for_runtime()?;
    let mut rate = platform::RateKeeper::with_rate(20.0);
    let mut state_inputs = InputReader::new(&["selfdriveState"])?;
    let mut publisher = PubMaster::for_runtime(&["pandaStates", "peripheralState"])?;
    let mut safety = Safety::default();
    let mut state_publisher = state::Publisher::default();
    let mut peripheral = Peripheral::default();
    let mut peripheral_inputs = None;
    let mut peripheral_health = None;
    let identities = shared
        .pandas
        .iter()
        .map(|panda| state::Identity {
            hardware_type: panda.hardware_type(),
            serial: panda.transport().serial().to_vec(),
        })
        .collect::<Vec<_>>();
    let mut engaged = false;
    let mut onroad = false;
    let result = (|| {
        while shared.connected() {
            let schedule = main_loop_schedule(rate.frame);
            if schedule.peripheral_control {
                if peripheral_inputs.is_none() {
                    peripheral_inputs =
                        Some(InputReader::new(&["deviceState", "driverCameraState"])?);
                }
                if let Some(inputs) = peripheral_inputs.as_mut() {
                    inputs.update()?;
                    let input = inputs
                        .state
                        .peripheral(platform::now_ns(), !shared.no_fan_control);
                    let mut output = PeripheralEffects {
                        panda: &shared.pandas[0],
                        params: &params,
                        hardware: &shared.hardware,
                        error: None,
                    };
                    peripheral.update(input, &mut output)?;
                    if let Some(error) = output.error {
                        return Err(error);
                    }
                }
            }
            if schedule.panda_state {
                let now = state_inputs.update()?;
                engaged = state_inputs.state.engaged(now);
                onroad = params.get_bool("IsOnroad")?;
                shared.onroad.store(onroad, Ordering::Relaxed);
                let mut effects = Effects {
                    pandas: &shared.pandas,
                    identities: &identities,
                    factory: &shared.factory,
                    params: &params,
                    publisher: &mut publisher,
                    stop: &shared.stop,
                    logs: &shared.logs,
                    publication_ns: platform::now_ns(),
                };
                let ignition = {
                    let mut cached = CachedHealthEffects {
                        inner: &mut effects,
                        peripheral_health: &mut peripheral_health,
                    };
                    state_publisher.update(
                        state::Input {
                            onroad,
                            engaged,
                            spoofing_started: shared.spoofing_started,
                        },
                        &mut cached,
                    )?
                };
                safety.configure(onroad && ignition.unwrap_or(true), &mut effects)?;
            }
            if schedule.peripheral_state {
                peripheral_state(shared, &mut publisher, peripheral_health)?;
            }
            if schedule.serial_read {
                for (index, panda) in shared.pandas.iter().enumerate() {
                    let serial = panda.serial_read(0)?;
                    if !serial.is_empty() {
                        shared.logs.serial(index, &serial);
                    }
                }
            }
            rate.keep_time()?;
            if frames == Some(rate.frame) {
                shared.stop.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    })();
    close_relays_and_finish(
        onroad,
        engaged,
        result,
        &shared.pandas,
        |panda| panda.transport().connected(),
        |panda| panda.control(Control::new(0xdc, u16::from(SafetyModel::NoOutput), 0)),
    )
}

fn close_relays_and_finish<P, E>(
    onroad: bool,
    engaged: bool,
    result: Result<(), Error>,
    pandas: &[P],
    mut connected: impl FnMut(&P) -> bool,
    mut set_no_output: impl FnMut(&P) -> Result<(), E>,
) -> Result<(), Error>
where
    Error: From<E>,
{
    let mut close_error = None;
    if onroad && !engaged {
        for panda in pandas {
            if connected(panda) {
                if let Err(error) = set_no_output(panda) {
                    if close_error.is_none() {
                        close_error = Some(Error::from(error));
                    }
                }
            }
        }
    }
    result?;
    if let Some(error) = close_error {
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closes_connected_relays_before_propagating_error() {
        let pandas = [(0, true), (1, false), (2, true)];
        let mut closed = Vec::new();
        let err = close_relays_and_finish(
            true,
            false,
            Err(Error::Contract("loop failed")),
            &pandas,
            |(_, is_connected)| *is_connected,
            |(id, _)| {
                closed.push(*id);
                if *id == 0 {
                    Err(std::io::Error::other("secondary close failure"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(closed, vec![0, 2]);
        assert!(matches!(err, Error::Contract("loop failed")));
    }

    #[test]
    fn skips_relay_close_when_offroad_or_engaged() {
        let pandas = [(0, true)];
        for (onroad, engaged) in [(false, false), (true, true), (false, true)] {
            let mut closed = Vec::new();
            let result = close_relays_and_finish(
                onroad,
                engaged,
                Ok(()),
                &pandas,
                |(_, is_connected)| *is_connected,
                |(id, _)| -> Result<(), std::io::Error> {
                    closed.push(*id);
                    Ok(())
                },
            );
            assert!(result.is_ok());
            assert!(closed.is_empty());
        }
    }

    #[test]
    fn returns_relay_close_error_after_attempting_all_connected_pandas() {
        let pandas = [(0, true), (1, true)];
        let mut closed = Vec::new();
        let err = close_relays_and_finish(
            true,
            false,
            Ok(()),
            &pandas,
            |(_, is_connected)| *is_connected,
            |(id, _)| {
                closed.push(*id);
                if *id == 0 {
                    Err(std::io::Error::other("relay write failed"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(closed, vec![0, 1]);
        assert!(matches!(err, Error::Io(_)));
    }

    #[test]
    fn twenty_hz_schedule_preserves_cadences_and_staggers_control_transfers() {
        let mut peripheral_control = 0;
        let mut panda_state = 0;
        let mut peripheral_state = 0;
        let mut serial_read = 0;
        for frame in 0..20 {
            let s = main_loop_schedule(frame);
            assert!(s.peripheral_control);
            assert!(!(s.panda_state && s.peripheral_state));
            assert!(!(s.panda_state && s.serial_read));
            if s.peripheral_state {
                assert_eq!(frame % 10, 1);
            }
            peripheral_control += usize::from(s.peripheral_control);
            panda_state += usize::from(s.panda_state);
            peripheral_state += usize::from(s.peripheral_state);
            serial_read += usize::from(s.serial_read);
        }
        assert_eq!(peripheral_control, 20);
        assert_eq!(panda_state, 10);
        assert_eq!(peripheral_state, 2);
        assert_eq!(serial_read, 10);
    }

    #[test]
    fn peripheral_power_reuses_cached_health_without_spi_fallback() {
        let cached = Health {
            voltage: 12_450,
            current: 320,
            ..Health::default()
        };
        let mut fallback_calls = 0;
        let power = resolve_peripheral_power::<&str>((0, 0), Some(cached), || {
            fallback_calls += 1;
            Ok(Some(Health {
                voltage: 9999,
                current: 999,
                ..Health::default()
            }))
        })
        .unwrap();
        assert_eq!(power, (12_450, 320));
        assert_eq!(fallback_calls, 0);

        let fallback = Health {
            voltage: 12_100,
            current: 210,
            ..Health::default()
        };
        let power = resolve_peripheral_power::<&str>((0, 0), None, || {
            fallback_calls += 1;
            Ok(Some(fallback))
        })
        .unwrap();
        assert_eq!(power, (12_100, 210));
        assert_eq!(fallback_calls, 1);

        let power = resolve_peripheral_power::<&str>((12_800, 450), Some(cached), || {
            fallback_calls += 1;
            Ok(None)
        })
        .unwrap();
        assert_eq!(power, (12_800, 450));
        assert_eq!(fallback_calls, 1);
    }
}
