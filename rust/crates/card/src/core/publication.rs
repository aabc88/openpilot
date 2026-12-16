use super::{Card, Error, StepIo};
use capnp::message::Builder;
use num_traits::ToPrimitive;
use openpilot_cereal::{
    car_capnp::{car_control, car_output, car_params, car_state},
    log_capnp::event,
};

fn time(io: &mut impl StepIo) -> Result<u64, Error> {
    (io.now() * 1e9).to_u64().ok_or(Error::Numeric)
}
pub(super) fn publish(
    card: &mut Card,
    state: car_state::Reader<'_>,
    io: &mut impl StepIo,
) -> Result<(), Error> {
    if io.subscribers().frame() % 5000 == 0 {
        let mut message = Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_valid(true);
        event.set_log_mono_time(time(io)?);
        event.set_car_params(card.params.get_root_as_reader::<car_params::Reader>()?)?;
        io.publish(
            "carParams",
            &capnp::serialize::write_message_to_words(&message),
        )?;
    }
    let mut message = Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_valid(io.subscribers().all_checks(&["carControl"])?);
    event.set_log_mono_time(time(io)?);
    let mut output = event.init_car_output();
    write_receipts(output.reborrow(), io.subscribers(), card.previous_apply_ns)?;
    output.set_actuators_output(
        card.last_actuators
            .get_root_as_reader::<car_control::actuators::Reader>()?,
    )?;
    send_output(&message, &mut card.previous_apply_ns, |bytes| {
        io.publish("carOutput", bytes)
    })?;
    let now_ns = io.monotonic_ns();
    let sources = card.vision_sources;
    if card.vision_sources_published != Some(sources)
        || now_ns.saturating_sub(card.vision_sources_published_ns) >= 1_000_000_000
    {
        let payload = format!(
            r#"{{"type":"xiaogeBlindspotSources","version":1,"receivedMonoTimeNanos":{now_ns},"left":{{"oem":{},"vision":{}}},"right":{{"oem":{},"vision":{}}}}}"#,
            sources[0], sources[2], sources[1], sources[3]
        );
        let mut message = Builder::new_default();
        let mut event = message.init_root::<event::Builder>();
        event.set_valid(true);
        event.set_log_mono_time(time(io)?);
        event.set_custom_reserved_raw_data1(payload.as_bytes());
        io.publish(
            "customReservedRawData1",
            &capnp::serialize::write_message_to_words(&message),
        )?;
        card.vision_sources_published = Some(sources);
        card.vision_sources_published_ns = now_ns;
    }
    let mut message = Builder::new_default();
    let mut event = message.init_root::<event::Builder>();
    event.set_valid(state.get_can_valid());
    event.set_log_mono_time(time(io)?);
    event.set_car_state(state)?;
    let event::Which::CarState(state) = event.which()? else {
        return Err(Error::Event("carState"));
    };
    let mut state = state?;
    state.set_can_error_counter(u32::try_from(card.can_timeouts)?);
    state.set_cum_lag_ms((-card.remaining * 1000.).to_f32().ok_or(Error::Numeric)?);
    io.publish(
        "carState",
        &capnp::serialize::write_message_to_words(&message),
    )?;
    Ok(())
}

pub(super) fn event_time(io: &mut impl StepIo) -> Result<u64, Error> {
    time(io)
}

// carOutput precedes this cycle's apply. Never repeat an old apply timestamp
// on a cycle that did not generate a command.
fn write_receipts(
    mut output: car_output::Builder<'_>,
    subscribers: &openpilot_messaging::state::State,
    previous_apply_ns: u64,
) -> Result<(), Error> {
    output.set_car_control_mono_time(subscribers.topic("carControl")?.log_mono_time);
    output.set_model_mono_time(subscribers.topic("modelV2")?.log_mono_time);
    output.set_radar_state_mono_time(subscribers.topic("radarState")?.log_mono_time);
    output.set_previous_apply_mono_time(previous_apply_ns);
    Ok(())
}

// Building a packet is not a successful publication. Keep the receipt on error.
fn send_output(
    message: &super::Message,
    previous_apply_ns: &mut u64,
    send: impl FnOnce(&[u8]) -> Result<(), Error>,
) -> Result<(), Error> {
    send(&capnp::serialize::write_message_to_words(message))?;
    *previous_apply_ns = 0;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscriber_receipts_can_repeat_but_previous_apply_is_consumed_once() {
        use openpilot_messaging::state::State;
        let mut state = State::new(&super::super::SERVICES, Default::default()).unwrap();
        let messages = [200, 300, 400].map(|stamp| {
            let mut message = Builder::new_default();
            let mut event = message.init_root::<event::Builder>();
            event.set_log_mono_time(stamp);
            event.set_valid(true);
            match stamp {
                200 => {
                    event.init_car_control();
                }
                300 => {
                    event.init_model_v2();
                }
                _ => {
                    event.init_radar_state();
                }
            }
            capnp::serialize::write_message_to_words(&message)
        });
        state.update(0.000_000_5, &messages).unwrap();
        let mut previous = 150;
        for expected in [150, 0] {
            let mut message = Builder::new_default();
            let event = message.init_root::<event::Builder>();
            write_receipts(event.init_car_output(), &state, previous).unwrap();
            assert!(
                send_output(&message, &mut previous, |_| Err(Error::Event("carOutput"))).is_err()
            );
            assert_eq!(previous, expected);
            let mut bytes = Vec::new();
            send_output(&message, &mut previous, |packet| {
                bytes.extend_from_slice(packet);
                Ok(())
            })
            .unwrap();
            assert_eq!(previous, 0);
            let reader = capnp::serialize::read_message(&bytes[..], Default::default()).unwrap();
            let event::CarOutput(out) =
                reader.get_root::<event::Reader>().unwrap().which().unwrap()
            else {
                unreachable!()
            };
            let out = out.unwrap();
            assert_eq!(
                [
                    out.get_car_control_mono_time(),
                    out.get_model_mono_time(),
                    out.get_radar_state_mono_time()
                ],
                [200, 300, 400]
            );
            assert_eq!(out.get_previous_apply_mono_time(), expected);
            state.update(0.000_000_6, &[]).unwrap();
        }
    }
}
