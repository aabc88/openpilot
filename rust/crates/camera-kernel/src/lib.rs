#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(
    feature = "native-skip-miri",
    any(
        not(target_os = "linux"),
        not(target_pointer_width = "64"),
        not(target_endian = "little")
    )
))]
compile_error!("camera kernel ABI requires 64-bit little-endian Linux");

/// Qualcomm camera kernel `CAM_SENSOR_PROBE_CMD` ioctl opcode (`0x10a` = 266).
pub const CAM_SENSOR_PROBE_CMD: u32 = 0x10a;

/// Linux `ENODEV` errno (19), returned during sensor-candidate probing when an
/// unpopulated candidate sensor does not respond on a camera port.
pub const LINUX_ENODEV: i32 = 19;

/// Returns `true` when a `VIDIOC_CAM_CONTROL` failure is an expected sensor
/// candidate probe miss (`CAM_SENSOR_PROBE_CMD` + `ENODEV`) that should be
/// logged at `Debug` rather than `Error`.
pub const fn is_expected_probe_miss(opcode: u32, errno: i32) -> bool {
    opcode == CAM_SENSOR_PROBE_CMD && errno == LINUX_ENODEV
}

#[cfg(feature = "native-skip-miri")]
mod native;
#[cfg(feature = "native-skip-miri")]
pub use native::{parse_double_prefix, random_unit, DoubleParseError};
#[cfg(feature = "native-skip-miri")]
pub use native::{set_diagnostic_handler, KernelDiagnostic};
#[cfg(feature = "native-skip-miri")]
pub use native::{Allocation, AllocationOptions, MemoryPool, PacketLease};
#[cfg(feature = "native-skip-miri")]
pub use native::{
    CallResult, CreatedFences, Device, DeviceHandle, DeviceOperation, Error, Fence, Link, Master,
    MmuHandles, Session,
};
#[cfg(feature = "native-skip-miri")]
pub use native::{CameraEvent, ImportedBuffers, PollResult};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_sensor_probe_enodev_is_classified_as_expected_probe_miss() {
        assert_eq!(CAM_SENSOR_PROBE_CMD, 266);
        assert_eq!(LINUX_ENODEV, 19);
        assert!(is_expected_probe_miss(266, 19));
        // Other errnos on CAM_SENSOR_PROBE_CMD must remain errors.
        for errno in [0, 5, 11, 16, 22, 110] {
            assert!(
                !is_expected_probe_miss(CAM_SENSOR_PROBE_CMD, errno),
                "unexpected probe-miss classification for errno {errno}"
            );
        }
        // Other opcodes with ENODEV must remain errors.
        for opcode in [0x101, 265, 267, 0x10b, 0x200] {
            assert!(
                !is_expected_probe_miss(opcode, LINUX_ENODEV),
                "unexpected probe-miss classification for opcode {opcode}"
            );
        }
    }
}
