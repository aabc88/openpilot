use crate::{
    io_policy::{sudo_read, sudo_write},
    Error, HardwareControl, Platform,
};

pub const CPU_THERMAL_CAP_ON_TEMP: f32 = 80.0;
pub const CPU_THERMAL_CAP_OFF_TEMP: f32 = 70.0;
pub const THERMAL_STATUS_GREEN: u8 = 0;
pub const THERMAL_STATUS_YELLOW: u8 = 1;
pub const THERMAL_STATUS_RED: u8 = 2;
pub const THERMAL_STATUS_DANGER: u8 = 3;

pub const CPU_THERMAL_CAP_KHZ: &str = "1689600";
pub const CPU_BIG_MID_MAX_KHZ: u32 = 2_227_200;
pub const GPU_UNLOCK_PWRLEVEL: &str = "0";
pub const GPU_THERMAL_CAP_PWRLEVEL: &str = "1";
pub const GPU_GOVERNOR_FIXED: &str = "performance";
pub const GPU_GOVERNOR_AUTO: &str = "msm-adreno-tz";
pub const CPU_CLOCK_MODE_STOCK: i32 = 0;
pub const CPU_CLOCK_MODE_2_2GHZ: i32 = 1;
pub const CPU_CLOCK_MODE_UNLOCK: i32 = 2;
pub const GPU_CLOCK_MODE_STOCK: i32 = 0;
pub const GPU_CLOCK_MODE_AUTO: i32 = 1;
pub const GPU_CLOCK_MODE_UNLOCK: i32 = 2;

pub fn next_cpu_thermal_cap(capped: bool, max_temp_c: f32, thermal_status: u8) -> bool {
    if thermal_status != THERMAL_STATUS_GREEN || max_temp_c >= CPU_THERMAL_CAP_ON_TEMP {
        return true;
    }
    if max_temp_c <= CPU_THERMAL_CAP_OFF_TEMP {
        return false;
    }
    capped
}

pub fn normalize_clock_mode(mode: i32) -> i32 {
    match mode {
        0..=2 => mode,
        _ => 0,
    }
}

pub fn parse_clock_mode(bytes: &[u8]) -> i32 {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return 0;
    };
    text.trim().parse::<i32>().map_or(0, normalize_clock_mode)
}

fn read_cpuinfo_max_freq(platform: &mut impl Platform, policy: &str) -> Option<u32> {
    let value = sudo_read(
        platform,
        &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/cpuinfo_max_freq"),
    );
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse::<u32>().ok()
    } else {
        None
    }
}

fn read_cpu_target_freq(
    platform: &mut impl Platform,
    policy: &str,
    max_khz: Option<u32>,
) -> Option<String> {
    if let Some(limit) = max_khz {
        let available = sudo_read(
            platform,
            &format!(
                "/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_available_frequencies"
            ),
        );
        if let Some(best) = available
            .split_whitespace()
            .filter(|token| !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_digit()))
            .filter_map(|token| token.parse::<u32>().ok())
            .filter(|&freq| freq <= limit)
            .max()
        {
            return Some(best.to_string());
        }
    }
    if let Some(hw_max) = read_cpuinfo_max_freq(platform, policy) {
        let target = max_khz.map_or(hw_max, |limit| hw_max.min(limit));
        return Some(target.to_string());
    }
    max_khz.map(|limit| limit.to_string())
}

pub(crate) fn apply_cpu_max_freq(
    platform: &mut impl Platform,
    policy: &str,
    capped: bool,
    cpu_mode: i32,
) -> Result<(), Error> {
    let effective = if capped {
        CPU_CLOCK_MODE_STOCK
    } else {
        normalize_clock_mode(cpu_mode)
    };
    let freq = match effective {
        CPU_CLOCK_MODE_2_2GHZ => {
            let limit = (policy == "4").then_some(CPU_BIG_MID_MAX_KHZ);
            read_cpu_target_freq(platform, policy, limit)
        }
        CPU_CLOCK_MODE_UNLOCK => read_cpu_target_freq(platform, policy, None),
        _ => Some(CPU_THERMAL_CAP_KHZ.to_owned()),
    };
    if let Some(freq) = freq {
        sudo_write(
            platform,
            &format!("/sys/devices/system/cpu/cpufreq/policy{policy}/scaling_max_freq"),
            &freq,
        )?;
    }
    Ok(())
}

pub(crate) fn apply_gpu_pwrlevel(
    platform: &mut impl Platform,
    capped: bool,
    gpu_mode: i32,
) -> Result<(), Error> {
    let effective = if capped {
        GPU_CLOCK_MODE_STOCK
    } else {
        normalize_clock_mode(gpu_mode)
    };
    // kgsl enforces min_pwrlevel <= max_pwrlevel on every write:
    // - target (0, 0) or (0, 1): write min_pwrlevel=0 first, then max_pwrlevel
    // - target (1, 1): write max_pwrlevel=1 first, then min_pwrlevel=1
    match effective {
        GPU_CLOCK_MODE_UNLOCK => {
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/min_pwrlevel",
                GPU_UNLOCK_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/max_pwrlevel",
                GPU_UNLOCK_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/devfreq/governor",
                GPU_GOVERNOR_FIXED,
            )
        }
        GPU_CLOCK_MODE_AUTO => {
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/min_pwrlevel",
                GPU_UNLOCK_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/max_pwrlevel",
                GPU_THERMAL_CAP_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/devfreq/governor",
                GPU_GOVERNOR_AUTO,
            )
        }
        _ => {
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/max_pwrlevel",
                GPU_THERMAL_CAP_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/min_pwrlevel",
                GPU_THERMAL_CAP_PWRLEVEL,
            )?;
            sudo_write(
                platform,
                "/sys/class/kgsl/kgsl-3d0/devfreq/governor",
                GPU_GOVERNOR_FIXED,
            )
        }
    }
}

impl HardwareControl {
    pub fn apply_clock_modes(
        &self,
        platform: &mut impl Platform,
        cpu_mode: i32,
        gpu_mode: i32,
        thermal_capped: bool,
    ) -> Result<(), Error> {
        if self.model.is_none() {
            return Ok(());
        }
        let mut first_error = None;
        for policy in ["0", "4"] {
            if let Err(error) = apply_cpu_max_freq(platform, policy, thermal_capped, cpu_mode) {
                if matches!(error, Error::Io { .. }) {
                    first_error.get_or_insert(error);
                } else {
                    return Err(error);
                }
            }
        }
        if let Err(error) = apply_gpu_pwrlevel(platform, thermal_capped, gpu_mode) {
            return Err(first_error.unwrap_or(error));
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub fn set_cpu_thermal_cap(
        &self,
        platform: &mut impl Platform,
        capped: bool,
    ) -> Result<(), Error> {
        if self.model.is_none() {
            return Ok(());
        }
        let (cpu_mode, gpu_mode) = platform
            .clock_modes()
            .unwrap_or((CPU_CLOCK_MODE_STOCK, GPU_CLOCK_MODE_STOCK));
        self.apply_clock_modes(platform, cpu_mode, gpu_mode, capped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AmplifierAction, Command, CommandOutput, LinuxPlatform, ProcessCommands};
    use std::{collections::HashMap, io};

    const POLICY0_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq";
    const POLICY4_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy4/cpuinfo_max_freq";
    const POLICY4_AVAIL: &str =
        "/sys/devices/system/cpu/cpufreq/policy4/scaling_available_frequencies";
    const POLICY0_SCALING_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq";
    const POLICY4_SCALING_MAX: &str = "/sys/devices/system/cpu/cpufreq/policy4/scaling_max_freq";
    const POLICY0_GOV: &str = "/sys/devices/system/cpu/cpufreq/policy0/scaling_governor";
    const POLICY4_GOV: &str = "/sys/devices/system/cpu/cpufreq/policy4/scaling_governor";
    const KGSL_MIN: &str = "/sys/class/kgsl/kgsl-3d0/min_pwrlevel";
    const KGSL_MAX: &str = "/sys/class/kgsl/kgsl-3d0/max_pwrlevel";
    const KGSL_GOV: &str = "/sys/class/kgsl/kgsl-3d0/devfreq/governor";

    struct FakePlatform {
        files: HashMap<String, String>,
        writes: Vec<(String, String)>,
        fail_writes: HashMap<String, io::ErrorKind>,
        clock_modes: (i32, i32),
        kgsl_min: u32,
        kgsl_max: u32,
    }

    impl FakePlatform {
        fn standard() -> Self {
            let mut files = HashMap::new();
            files.insert(POLICY0_MAX.into(), "1766400\n".into());
            files.insert(POLICY4_MAX.into(), "2803200\n".into());
            files.insert(
                POLICY4_AVAIL.into(),
                "825600 1689600 1996800 2150400 2227200 2323200 2400000 2649600 2803200\n".into(),
            );
            files.insert("/proc/interrupts".into(), String::new());
            Self {
                files,
                writes: Vec::new(),
                fail_writes: HashMap::new(),
                clock_modes: (CPU_CLOCK_MODE_STOCK, GPU_CLOCK_MODE_STOCK),
                kgsl_min: 0,
                kgsl_max: 0,
            }
        }

        fn kgsl_writes(&self) -> Vec<(&str, &str)> {
            self.writes
                .iter()
                .filter(|(path, _)| path.contains("kgsl-3d0"))
                .map(|(path, value)| (path.as_str(), value.as_str()))
                .collect()
        }

        fn last_write(&self, target: &str) -> Option<&str> {
            self.writes
                .iter()
                .rev()
                .find(|(path, _)| path == target)
                .map(|(_, value)| value.as_str())
        }
    }

    impl Platform for FakePlatform {
        fn read(&mut self, path: &str) -> Result<String, Error> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| Error::io(io::Error::from(io::ErrorKind::NotFound), path))
        }

        fn write(&mut self, path: &str, value: &str) -> Result<(), Error> {
            if let Some(&kind) = self.fail_writes.get(path) {
                return Err(Error::io(io::Error::from(kind), path));
            }
            // Enforce the real kgsl kernel invariant: min_pwrlevel <= max_pwrlevel on every write.
            if path == KGSL_MIN {
                let next = value.parse::<u32>().unwrap();
                if next > self.kgsl_max {
                    return Err(Error::io(
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "min_pwrlevel exceeds max_pwrlevel",
                        ),
                        path,
                    ));
                }
                self.kgsl_min = next;
            } else if path == KGSL_MAX {
                let next = value.parse::<u32>().unwrap();
                if self.kgsl_min > next {
                    return Err(Error::io(
                        io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "max_pwrlevel below min_pwrlevel",
                        ),
                        path,
                    ));
                }
                self.kgsl_max = next;
            }
            self.writes.push((path.into(), value.into()));
            Ok(())
        }

        fn command(&mut self, _command: &Command) -> Result<CommandOutput, Error> {
            Ok(CommandOutput {
                status: 0,
                stdout: Vec::new(),
            })
        }

        fn print(&mut self, _value: &str) -> Result<(), Error> {
            Ok(())
        }

        fn sleep(&mut self, _seconds: f64) -> Result<(), Error> {
            Ok(())
        }

        fn monotonic(&mut self) -> Result<f64, Error> {
            Ok(0.0)
        }

        fn touch(&mut self, _path: &str) -> Result<(), Error> {
            Ok(())
        }

        fn sync(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn c3x_lite(&mut self) -> Result<bool, Error> {
            Ok(false)
        }

        fn amplifier(&mut self, _action: AmplifierAction<'_>) -> Result<bool, Error> {
            Ok(true)
        }

        fn clock_modes(&mut self) -> Result<(i32, i32), Error> {
            Ok(self.clock_modes)
        }
    }

    #[test]
    fn default_mode_0_matches_stock_openpilot_clock_caps() {
        let mut control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();
        // Start from unlocked (0, 0) to prove stock (1, 1) writes max_pwrlevel before min_pwrlevel.
        platform.kgsl_min = 0;
        platform.kgsl_max = 0;
        platform.clock_modes = (CPU_CLOCK_MODE_STOCK, GPU_CLOCK_MODE_STOCK);

        control.set_power_save(&mut platform, false).unwrap();

        assert_eq!(platform.last_write(POLICY0_GOV), Some("performance"));
        assert_eq!(platform.last_write(POLICY4_GOV), Some("performance"));
        assert_eq!(
            platform.last_write(POLICY0_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.last_write(POLICY4_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );
    }

    #[test]
    fn cpu_and_gpu_modes_are_independent_across_all_three_levels() {
        let control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();

        // CPU=1 (2.2GHz) + GPU=1 (Auto 596-710MHz) starting from stock (1, 1)
        platform.kgsl_min = 1;
        platform.kgsl_max = 1;
        control
            .apply_clock_modes(
                &mut platform,
                CPU_CLOCK_MODE_2_2GHZ,
                GPU_CLOCK_MODE_AUTO,
                false,
            )
            .unwrap();
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), Some("1766400"));
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), Some("2227200"));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MIN, GPU_UNLOCK_PWRLEVEL),
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_AUTO),
            ]
        );

        // CPU=2 (Unlocked max) + GPU=0 (Stock 596MHz) starting from unlocked (0, 0)
        platform.writes.clear();
        platform.kgsl_min = 0;
        platform.kgsl_max = 0;
        control
            .apply_clock_modes(
                &mut platform,
                CPU_CLOCK_MODE_UNLOCK,
                GPU_CLOCK_MODE_STOCK,
                false,
            )
            .unwrap();
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), Some("1766400"));
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), Some("2803200"));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );

        // CPU=0 (Stock 1.69GHz) + GPU=2 (Unlocked 710MHz fixed) starting from stock (1, 1)
        platform.writes.clear();
        platform.kgsl_min = 1;
        platform.kgsl_max = 1;
        control
            .apply_clock_modes(
                &mut platform,
                CPU_CLOCK_MODE_STOCK,
                GPU_CLOCK_MODE_UNLOCK,
                false,
            )
            .unwrap();
        assert_eq!(
            platform.last_write(POLICY0_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.last_write(POLICY4_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MIN, GPU_UNLOCK_PWRLEVEL),
                (KGSL_MAX, GPU_UNLOCK_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );

        // Out-of-range modes fall back to stock (0, 0).
        platform.writes.clear();
        control.apply_clock_modes(&mut platform, 99, -1, false).unwrap();
        assert_eq!(
            platform.last_write(POLICY0_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.last_write(POLICY4_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );
    }

    #[test]
    fn big_cpu_2_2ghz_falls_back_when_exact_step_absent() {
        let mut platform = FakePlatform::standard();
        platform.files.insert(POLICY4_MAX.into(), "2649600\n".into());
        platform.files.insert(
            POLICY4_AVAIL.into(),
            "825600 1689600 2150400 2246400 2476800 2649600\n".into(),
        );
        apply_cpu_max_freq(&mut platform, "4", false, CPU_CLOCK_MODE_2_2GHZ).unwrap();
        assert_eq!(
            platform.writes,
            vec![(POLICY4_SCALING_MAX.into(), "2150400".into())]
        );

        // When scaling_available_frequencies is absent, fall back to min(cpuinfo_max_freq, 2227200).
        platform.writes.clear();
        platform.files.remove(POLICY4_AVAIL);
        platform.files.insert(POLICY4_MAX.into(), "2803200\n".into());
        apply_cpu_max_freq(&mut platform, "4", false, CPU_CLOCK_MODE_2_2GHZ).unwrap();
        assert_eq!(
            platform.writes,
            vec![(POLICY4_SCALING_MAX.into(), "2227200".into())]
        );

        platform.writes.clear();
        platform.files.insert(POLICY4_MAX.into(), "2000000\n".into());
        apply_cpu_max_freq(&mut platform, "4", false, CPU_CLOCK_MODE_2_2GHZ).unwrap();
        assert_eq!(
            platform.writes,
            vec![(POLICY4_SCALING_MAX.into(), "2000000".into())]
        );

        // When both sysfs files are absent, still emit the 2227200 cap.
        platform.writes.clear();
        platform.files.remove(POLICY4_MAX);
        apply_cpu_max_freq(&mut platform, "4", false, CPU_CLOCK_MODE_2_2GHZ).unwrap();
        assert_eq!(
            platform.writes,
            vec![(POLICY4_SCALING_MAX.into(), "2227200".into())]
        );
    }

    #[test]
    fn thermal_cap_overrides_unlocked_modes_and_restores_in_safe_order() {
        let control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();
        platform.clock_modes = (CPU_CLOCK_MODE_UNLOCK, GPU_CLOCK_MODE_UNLOCK);
        platform.kgsl_min = 0;
        platform.kgsl_max = 0;

        control.set_cpu_thermal_cap(&mut platform, true).unwrap();
        assert_eq!(
            platform.last_write(POLICY0_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.last_write(POLICY4_SCALING_MAX),
            Some(CPU_THERMAL_CAP_KHZ)
        );
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );

        platform.writes.clear();
        control.set_cpu_thermal_cap(&mut platform, false).unwrap();
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), Some("1766400"));
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), Some("2803200"));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MIN, GPU_UNLOCK_PWRLEVEL),
                (KGSL_MAX, GPU_UNLOCK_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );
    }

    #[test]
    fn next_cpu_thermal_cap_hysteresis() {
        assert!(!next_cpu_thermal_cap(false, 56.0, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(false, 75.0, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(false, 79.99, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(false, 80.0, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(false, 72.0, THERMAL_STATUS_YELLOW));
        assert!(next_cpu_thermal_cap(false, 50.0, THERMAL_STATUS_RED));
        assert!(next_cpu_thermal_cap(false, 40.0, THERMAL_STATUS_DANGER));
        assert!(next_cpu_thermal_cap(true, 74.0, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(true, 70.01, THERMAL_STATUS_GREEN));
        assert!(!next_cpu_thermal_cap(true, 70.0, THERMAL_STATUS_GREEN));
        assert!(next_cpu_thermal_cap(true, 70.0, THERMAL_STATUS_YELLOW));
    }

    #[test]
    fn apply_clock_modes_continues_across_partial_cpu_policy_io_errors() {
        let control = HardwareControl::board("mici");

        // Failure on policy0 still applies policy4 and GPU, returning policy0's error.
        let mut platform = FakePlatform::standard();
        platform
            .fail_writes
            .insert(POLICY0_SCALING_MAX.into(), io::ErrorKind::NotFound);
        let error = control
            .apply_clock_modes(
                &mut platform,
                CPU_CLOCK_MODE_UNLOCK,
                GPU_CLOCK_MODE_AUTO,
                false,
            )
            .unwrap_err();
        assert!(matches!(
            error,
            Error::Io { ref source, .. } if source.kind() == io::ErrorKind::NotFound
        ));
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), Some("2803200"));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MIN, GPU_UNLOCK_PWRLEVEL),
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_AUTO),
            ]
        );

        // Failure on both policy0 and policy4 still applies GPU and returns the first (policy0) error.
        let mut platform = FakePlatform::standard();
        platform
            .fail_writes
            .insert(POLICY0_SCALING_MAX.into(), io::ErrorKind::NotFound);
        platform
            .fail_writes
            .insert(POLICY4_SCALING_MAX.into(), io::ErrorKind::BrokenPipe);
        let error = control
            .apply_clock_modes(
                &mut platform,
                CPU_CLOCK_MODE_UNLOCK,
                GPU_CLOCK_MODE_UNLOCK,
                true,
            )
            .unwrap_err();
        assert!(matches!(
            error,
            Error::Io { ref source, .. } if source.kind() == io::ErrorKind::NotFound
        ));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_MIN, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_FIXED),
            ]
        );
    }

    #[test]
    fn set_power_save_applies_configured_clock_modes_only_when_awake() {
        let mut control = HardwareControl::board("mici");
        let mut platform = FakePlatform::standard();
        platform.clock_modes = (CPU_CLOCK_MODE_UNLOCK, GPU_CLOCK_MODE_AUTO);
        platform.kgsl_min = 1;
        platform.kgsl_max = 1;

        control.set_power_save(&mut platform, false).unwrap();
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), Some("1766400"));
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), Some("2803200"));
        assert_eq!(
            platform.kgsl_writes(),
            vec![
                (KGSL_MIN, GPU_UNLOCK_PWRLEVEL),
                (KGSL_MAX, GPU_THERMAL_CAP_PWRLEVEL),
                (KGSL_GOV, GPU_GOVERNOR_AUTO),
            ]
        );

        platform.writes.clear();
        control.set_power_save(&mut platform, true).unwrap();
        assert_eq!(platform.last_write(POLICY0_GOV), Some("ondemand"));
        assert_eq!(platform.last_write(POLICY4_GOV), None);
        assert_eq!(platform.last_write(POLICY0_SCALING_MAX), None);
        assert_eq!(platform.last_write(POLICY4_SCALING_MAX), None);
        assert!(platform.kgsl_writes().is_empty());
    }

    #[test]
    fn linux_platform_reads_clock_modes_from_params_and_falls_back_on_invalid() {
        let root = tempfile::tempdir().unwrap();
        let mut platform = LinuxPlatform::new(
            root.path(),
            ProcessCommands {
                launcher: root.path().join("launcher"),
            },
        );
        // Without /data/params, falls back to stock without creating files.
        assert_eq!(
            platform.clock_modes().unwrap(),
            (CPU_CLOCK_MODE_STOCK, GPU_CLOCK_MODE_STOCK)
        );
        assert!(!root.path().join("data/params").exists());

        let params = openpilot_params::Params::open(&root.path().join("data/params"), "d").unwrap();
        params.put("CpuClockMode", b"1").unwrap();
        params.put("GpuClockMode", b"2").unwrap();
        assert_eq!(
            platform.clock_modes().unwrap(),
            (CPU_CLOCK_MODE_2_2GHZ, GPU_CLOCK_MODE_UNLOCK)
        );

        params.put("CpuClockMode", b"invalid").unwrap();
        params.put("GpuClockMode", b"99").unwrap();
        assert_eq!(
            platform.clock_modes().unwrap(),
            (CPU_CLOCK_MODE_STOCK, GPU_CLOCK_MODE_STOCK)
        );
    }
}
