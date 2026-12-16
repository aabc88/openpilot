use crate::{health::CanHealth, state::Snapshot};
use capnp::{dynamic_value, introspect::TypeVariant};
use openpilot_cereal::log_capnp::{event, panda_state};

const MAX_FAULT_ORDINAL: u16 = panda_state::FaultType::HeartbeatLoopWatchdog as u16;
const KNOWN_FAULTS_MASK: u32 = ((1u64 << (MAX_FAULT_ORDINAL + 1)) - 1) as u32;

pub(crate) fn raw_enum(
    value: dynamic_value::Builder<'_>,
    name: &str,
    ordinal: u16,
) -> capnp::Result<()> {
    let dynamic_value::Builder::Struct(mut builder) = value else {
        return Err(capnp::Error::failed("enum field requires a struct".into()));
    };
    let field = builder.get_schema().get_field_by_name(name)?;
    let TypeVariant::Enum(schema) = field.get_type().which() else {
        return Err(capnp::Error::failed(format!("{name} is not an enum")));
    };
    builder.set(
        field,
        dynamic_value::Reader::Enum(dynamic_value::Enum::new(ordinal, schema.into())),
    )
}

fn can_state(
    mut builder: panda_state::panda_can_state::Builder<'_>,
    state: CanHealth,
) -> capnp::Result<()> {
    builder.set_bus_off(state.bus_off != 0);
    builder.set_bus_off_cnt(state.bus_off_count);
    builder.set_error_warning(state.error_warning != 0);
    builder.set_error_passive(state.error_passive != 0);
    raw_enum(
        builder.reborrow().into(),
        "lastError",
        u16::from(state.last_error),
    )?;
    raw_enum(
        builder.reborrow().into(),
        "lastStoredError",
        u16::from(state.last_stored_error),
    )?;
    raw_enum(
        builder.reborrow().into(),
        "lastDataError",
        u16::from(state.last_data_error),
    )?;
    raw_enum(
        builder.reborrow().into(),
        "lastDataStoredError",
        u16::from(state.last_data_stored_error),
    )?;
    builder.set_receive_error_cnt(state.receive_error_count);
    builder.set_transmit_error_cnt(state.transmit_error_count);
    builder.set_total_error_cnt(state.total_errors);
    builder.set_total_tx_lost_cnt(state.total_tx_lost);
    builder.set_total_rx_lost_cnt(state.total_rx_lost);
    builder.set_total_tx_cnt(state.total_tx);
    builder.set_total_rx_cnt(state.total_rx);
    builder.set_total_fwd_cnt(state.total_forwarded);
    builder.set_can_speed(state.can_speed);
    builder.set_can_data_speed(state.can_data_speed);
    builder.set_canfd_enabled(state.canfd_enabled != 0);
    builder.set_brs_enabled(state.brs_enabled != 0);
    builder.set_canfd_non_iso(state.canfd_non_iso != 0);
    builder.set_irq0_call_rate(state.irq0_rate);
    builder.set_irq1_call_rate(state.irq1_rate);
    builder.set_irq2_call_rate(state.irq2_rate);
    builder.set_can_core_reset_cnt(state.core_reset_count);
    Ok(())
}

pub fn encode(states: &[Snapshot], valid: bool, monotonic_ns: u64) -> capnp::Result<Vec<u8>> {
    let mut message = capnp::message::Builder::new_default();
    let mut event = message.init_root::<event::Builder<'_>>();
    event.set_log_mono_time(monotonic_ns);
    event.set_valid(valid);
    let count = u32::try_from(states.len())
        .map_err(|_| capnp::Error::failed("too many Panda states".into()))?;
    let mut list = event.init_panda_states(count);
    for (index, snapshot) in (0..count).zip(states) {
        let mut builder = list.reborrow().get(index);
        let health = snapshot.health;
        builder.set_voltage(health.voltage);
        builder.set_current(health.current);
        builder.set_uptime(health.uptime);
        builder.set_safety_tx_blocked(health.safety_tx_blocked);
        builder.set_safety_rx_invalid(health.safety_rx_invalid);
        builder.set_ignition_line(health.ignition_line != 0);
        builder.set_ignition_can(health.ignition_can != 0);
        builder.set_wake_on_can(health.wake_on_can != 0);
        builder.set_controls_allowed(health.controls_allowed != 0);
        builder.set_tx_buffer_overflow(health.tx_overflow);
        builder.set_rx_buffer_overflow(health.rx_overflow);
        raw_enum(
            builder.reborrow().into(),
            "pandaType",
            u16::from(snapshot.identity.hardware_type),
        )?;
        raw_enum(
            builder.reborrow().into(),
            "safetyModel",
            u16::from(health.safety_model),
        )?;
        builder.set_safety_param(health.safety_param);
        raw_enum(
            builder.reborrow().into(),
            "faultStatus",
            u16::from(health.fault_status),
        )?;
        builder.set_power_save_enabled(health.power_save != 0);
        builder.set_heartbeat_lost(health.heartbeat_lost != 0);
        builder.set_alternative_experience(i16::from_le_bytes(
            health.alternative_experience.to_le_bytes(),
        ));
        raw_enum(
            builder.reborrow().into(),
            "harnessStatus",
            u16::from(health.harness_status),
        )?;
        builder.set_interrupt_load(health.interrupt_load);
        builder.set_fan_power(health.fan_power);
        builder.set_fan_stall_count(health.fan_stall_count);
        builder.set_safety_rx_checks_invalid(health.safety_rx_checks_invalid != 0);
        builder.set_spi_checksum_error_count(health.spi_checksum_errors);
        builder.set_sbu1_voltage(f32::from(health.sbu1_mv) / 1000.0);
        builder.set_sbu2_voltage(f32::from(health.sbu2_mv) / 1000.0);
        can_state(builder.reborrow().init_can_state0(), snapshot.can[0])?;
        can_state(builder.reborrow().init_can_state1(), snapshot.can[1])?;
        can_state(builder.reborrow().init_can_state2(), snapshot.can[2])?;
        let known_faults = health.faults & KNOWN_FAULTS_MASK;
        let mut faults = builder.init_faults(known_faults.count_ones());
        let mut fault_index = 0;
        for ordinal in 0..=MAX_FAULT_ORDINAL {
            if known_faults & (1u32 << ordinal) != 0 {
                let fault = panda_state::FaultType::try_from(ordinal)
                    .map_err(|error| capnp::Error::failed(error.to_string()))?;
                faults.set(fault_index, fault);
                fault_index += 1;
            }
        }
    }
    Ok(capnp::serialize::write_message_to_words(&message))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{health::Health, state::Identity};

    fn snapshot_with_faults(faults: u32) -> Snapshot {
        Snapshot {
            identity: Identity {
                hardware_type: 7,
                serial: b"test-panda".to_vec(),
            },
            health: Health {
                faults,
                ..Health::default()
            },
            can: [CanHealth::default(); 3],
        }
    }

    fn decode_faults(faults_mask: u32) -> Vec<panda_state::FaultType> {
        let bytes = encode(&[snapshot_with_faults(faults_mask)], true, 123_456).unwrap();
        let mut slice = bytes.as_slice();
        let message = capnp::serialize::read_message_from_flat_slice(
            &mut slice,
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let event = message.get_root::<event::Reader<'_>>().unwrap();
        assert!(event.get_valid());
        assert_eq!(event.get_log_mono_time(), 123_456);
        let event::Which::PandaStates(pandas) = event.which().unwrap() else {
            panic!("expected pandaStates event");
        };
        let pandas = pandas.unwrap();
        assert_eq!(pandas.len(), 1);
        pandas
            .get(0)
            .get_faults()
            .unwrap()
            .iter()
            .map(|entry| entry.unwrap())
            .collect()
    }

    #[test]
    fn unknown_high_fault_bits_emit_no_phantom_relay_malfunction() {
        assert!(decode_faults(0).is_empty());
        // FAULT_INTERRUPT_RATE_SOUND_DMA = 1 << 27 is not in log.capnp FaultType (0..=26).
        assert!(decode_faults(1u32 << 27).is_empty());
        assert!(decode_faults(0xF800_0000).is_empty());
    }

    #[test]
    fn unknown_bit_27_with_known_fault_emits_only_known_fault() {
        let decoded = decode_faults((1u32 << 27) | (1u32 << 3));
        assert_eq!(decoded, vec![panda_state::FaultType::InterruptRateCan2]);
        assert_eq!(u16::from(decoded[0]), 3);

        let boundary = decode_faults(0xF800_0000 | (1u32 << 0) | (1u32 << 26));
        assert_eq!(
            boundary,
            vec![
                panda_state::FaultType::RelayMalfunction,
                panda_state::FaultType::HeartbeatLoopWatchdog,
            ]
        );
    }

    #[test]
    fn all_valid_fault_bits_map_to_exact_ordinals() {
        for ordinal in 0..=MAX_FAULT_ORDINAL {
            let expected = panda_state::FaultType::try_from(ordinal).unwrap();
            assert_eq!(decode_faults(1u32 << ordinal), vec![expected]);
        }

        let all = decode_faults(u32::MAX);
        assert_eq!(all.len(), usize::from(MAX_FAULT_ORDINAL) + 1);
        for (index, fault) in all.into_iter().enumerate() {
            assert_eq!(usize::from(u16::from(fault)), index);
        }
    }

    #[test]
    fn encode_preserves_scalar_fields_and_signed_alternative_experience() {
        let mut snapshot = snapshot_with_faults(0);
        snapshot.health.controls_allowed = 1;
        snapshot.health.safety_param = 0x41BD;
        snapshot.health.alternative_experience = u16::from_le_bytes((-5_i16).to_le_bytes());
        snapshot.health.sbu1_mv = 1234;
        snapshot.health.sbu2_mv = 2500;
        snapshot.can[0].bus_off = 1;
        snapshot.can[0].total_rx = 42;
        snapshot.can[0].canfd_enabled = 1;

        let bytes = encode(&[snapshot], false, 999).unwrap();
        let mut slice = bytes.as_slice();
        let message = capnp::serialize::read_message_from_flat_slice(
            &mut slice,
            capnp::message::ReaderOptions::new(),
        )
        .unwrap();
        let event = message.get_root::<event::Reader<'_>>().unwrap();
        assert!(!event.get_valid());
        assert_eq!(event.get_log_mono_time(), 999);
        let event::Which::PandaStates(pandas) = event.which().unwrap() else {
            panic!("expected pandaStates event");
        };
        let ps = pandas.unwrap().get(0);
        assert!(ps.get_controls_allowed());
        assert_eq!(ps.get_safety_param(), 0x41BD);
        assert_eq!(ps.get_alternative_experience(), -5);
        assert!((ps.get_sbu1_voltage() - 1.234).abs() < 1e-6);
        assert!((ps.get_sbu2_voltage() - 2.5).abs() < 1e-6);
        let can0 = ps.get_can_state0().unwrap();
        assert!(can0.get_bus_off());
        assert_eq!(can0.get_total_rx_cnt(), 42);
        assert!(can0.get_canfd_enabled());
    }
}
