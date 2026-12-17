use super::Error;
use std::{
    ffi::OsString,
    num::NonZeroU64,
    path::{Path, PathBuf},
};

pub(crate) fn torque_data_dir(root: &Path) -> PathBuf {
    let packaged = root.join("opendbc/car/torque_data");
    if packaged.is_dir() {
        packaged
    } else {
        root.join("opendbc_repo/opendbc/car/torque_data")
    }
}

fn default_dbc_dir(root: &Path) -> PathBuf {
    let packaged = root.join("rust/bin/radarcan-dbc");
    if packaged.is_dir() {
        return packaged;
    }
    let direct = root.join("opendbc/dbc");
    if direct.is_dir() {
        return direct;
    }
    root.join("opendbc_repo/opendbc/dbc")
}

pub struct RunOptions {
    pub root: PathBuf,
    pub numerics: PathBuf,
    pub dbc: PathBuf,
    pub max_steps: Option<NonZeroU64>,
    pub frequency_trace: Option<PathBuf>,
    pub fixture_phase_fence: Option<PathBuf>,
}

pub enum Command {
    Help,
    Run(RunOptions),
}

pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, Error> {
    let mut arguments = arguments.into_iter();
    let mut root = None;
    let mut numerics = None;
    let mut dbc = None;
    let mut max_steps = None;
    let mut frequency_trace = None;
    let mut fixture_phase_fence = None;
    while let Some(argument) = arguments.next() {
        let flag = argument
            .to_str()
            .ok_or(Error::Arguments("flag is not Unicode"))?;
        match flag {
            "--help" => return Ok(Command::Help),
            "--root" | "--numerics" | "--dbc" => {
                let target = match flag {
                    "--root" => &mut root,
                    "--dbc" => &mut dbc,
                    _ => &mut numerics,
                };
                if target.is_some() {
                    return Err(Error::Arguments("directory supplied twice"));
                }
                *target = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or(Error::Arguments("missing directory"))?,
                ));
            }
            "--max-steps" => {
                if max_steps.is_some() {
                    return Err(Error::Arguments("step count supplied twice"));
                }
                max_steps = Some(
                    arguments
                        .next()
                        .and_then(|value| value.into_string().ok())
                        .and_then(|value| value.parse::<NonZeroU64>().ok())
                        .ok_or(Error::Arguments("positive integer step count required"))?,
                );
            }
            "--frequency-trace" => {
                if frequency_trace.is_some() {
                    return Err(Error::Arguments("frequency trace supplied twice"));
                }
                frequency_trace = Some(PathBuf::from(
                    arguments
                        .next()
                        .ok_or(Error::Arguments("missing frequency trace path"))?,
                ));
            }
            "--fixture-phase-fence" => {
                if fixture_phase_fence.is_some() {
                    return Err(Error::Arguments("fixture phase fence supplied twice"));
                }
                fixture_phase_fence =
                    Some(PathBuf::from(arguments.next().ok_or(Error::Arguments(
                        "missing fixture phase fence path",
                    ))?));
            }
            _ => return Err(Error::Arguments("unknown argument")),
        }
    }
    if frequency_trace.is_some() && max_steps.is_none() {
        return Err(Error::Arguments(
            "frequency trace requires a fixture step bound",
        ));
    }
    if fixture_phase_fence.is_some() && (frequency_trace.is_none() || max_steps.is_none()) {
        return Err(Error::Arguments(
            "fixture phase fence requires frequency trace and a fixture step bound",
        ));
    }
    let root = root.ok_or(Error::Arguments("--root is required"))?;
    let dbc = dbc.unwrap_or_else(|| default_dbc_dir(&root));
    Ok(Command::Run(RunOptions {
        root,
        dbc,
        numerics: numerics.ok_or(Error::Arguments("--numerics is required"))?,
        max_steps,
        frequency_trace,
        fixture_phase_fence,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_artifacts_and_fixture_bound_are_typed() {
        let Command::Run(options) = parse(
            [
                "--root",
                "/owned checkout",
                "--numerics",
                "/owned numerics",
                "--max-steps",
                "5",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("run")
        };
        assert_eq!(options.root, PathBuf::from("/owned checkout"));
        assert_eq!(options.numerics, PathBuf::from("/owned numerics"));
        assert_eq!(
            options.dbc,
            PathBuf::from("/owned checkout/opendbc_repo/opendbc/dbc")
        );
        assert_eq!(options.max_steps.unwrap().get(), 5);
        for args in [
            vec![],
            vec!["--root"],
            vec!["--root", "/r", "--numerics", "/n", "--max-steps", "0"],
            vec!["--root", "/r", "--root", "/r"],
            vec!["--unknown"],
        ] {
            assert!(parse(args.into_iter().map(OsString::from)).is_err());
        }
    }

    #[test]
    fn explicit_dbc_companion_is_retained_and_duplicate_or_missing_paths_rejected() {
        let base = ["--root", "/r", "--numerics", "/n"];
        let Command::Run(options) = parse(
            base.into_iter()
                .chain(["--dbc", "/sealed binaries/radarcan-dbc"])
                .map(OsString::from),
        )
        .unwrap() else {
            panic!("run")
        };
        assert_eq!(options.dbc, PathBuf::from("/sealed binaries/radarcan-dbc"));
        for tail in [vec!["--dbc"], vec!["--dbc", "/a", "--dbc", "/b"]] {
            assert!(parse(base.into_iter().chain(tail).map(OsString::from)).is_err());
        }
    }

    #[test]
    fn phase_fence_is_rejected_outside_bounded_frequency_diagnostics() {
        let base = [
            "--root",
            "/r",
            "--numerics",
            "/n",
            "--fixture-phase-fence",
            "/f",
        ];
        for extra in [
            vec![],
            vec!["--max-steps", "4"],
            vec!["--frequency-trace", "/t"],
        ] {
            assert!(parse(base.into_iter().chain(extra).map(OsString::from)).is_err());
        }
        let Command::Run(options) = parse(
            base.into_iter()
                .chain(["--max-steps", "4", "--frequency-trace", "/t"])
                .map(OsString::from),
        )
        .unwrap() else {
            panic!("run")
        };
        assert_eq!(options.fixture_phase_fence, Some(PathBuf::from("/f")));
        assert!(parse(
            base.into_iter()
                .chain([
                    "--max-steps",
                    "4",
                    "--frequency-trace",
                    "/t",
                    "--fixture-phase-fence",
                    "/g"
                ])
                .map(OsString::from)
        )
        .is_err());
    }

    #[test]
    fn standalone_package_layout_resolves_torque_data_and_dbc_without_opendbc_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("opendbc/car/torque_data")).unwrap();
        std::fs::create_dir_all(root.join("rust/bin/radarcan-dbc")).unwrap();
        assert_eq!(torque_data_dir(root), root.join("opendbc/car/torque_data"));
        let Command::Run(options) = parse(
            [
                "--root",
                root.to_str().unwrap(),
                "--numerics",
                "/owned numerics",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("run")
        };
        assert_eq!(options.dbc, root.join("rust/bin/radarcan-dbc"));
    }

    #[test]
    fn source_checkout_layout_falls_back_to_opendbc_repo() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("opendbc_repo/opendbc/car/torque_data")).unwrap();
        std::fs::create_dir_all(root.join("opendbc_repo/opendbc/dbc")).unwrap();
        assert_eq!(
            torque_data_dir(root),
            root.join("opendbc_repo/opendbc/car/torque_data")
        );
        let Command::Run(options) = parse(
            [
                "--root",
                root.to_str().unwrap(),
                "--numerics",
                "/owned numerics",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("run")
        };
        assert_eq!(options.dbc, root.join("opendbc_repo/opendbc/dbc"));
    }
}
