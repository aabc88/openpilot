fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    let mode = args
        .peek()
        .and_then(|arg| arg.to_str())
        .filter(|arg| {
            matches!(
                *arg,
                "--stage-update" | "--adopt-update" | "--resolve-prebuilt" | "--check-prebuilt"
            )
        })
        .map(str::to_owned);
    if mode.as_deref() == Some("--resolve-prebuilt") {
        args.next();
        match openpilot_runtime_installer::prebuilt::ResolveOptions::parse(args).and_then(
            |options| {
                openpilot_runtime_installer::prebuilt::resolve(
                    &options,
                    &openpilot_runtime_installer::prebuilt::CurlProbe,
                )
            },
        ) {
            Ok(Some(sha)) => println!("{sha}"),
            Ok(None) => {}
            Err(error) => {
                eprintln!("runtime installer: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if mode.as_deref() == Some("--check-prebuilt") {
        args.next();
        let sha = args
            .next()
            .and_then(|arg| arg.into_string().ok())
            .filter(|_| args.next().is_none());
        let result = match sha {
            Some(sha) => openpilot_runtime_installer::prebuilt::check_commit(
                &sha,
                &openpilot_runtime_installer::prebuilt::CurlProbe,
            )
            .map(|ready| ready.then_some(sha)),
            None => Err(openpilot_runtime_installer::Error::Invalid(
                "usage: openpilot-runtime-install --check-prebuilt SHA".into(),
            )),
        };
        match result {
            Ok(Some(sha)) => println!("{sha}"),
            Ok(None) => {}
            Err(error) => {
                eprintln!("runtime installer: {error}");
                std::process::exit(1);
            }
        }
        return;
    }
    let result = if let Some(mode) = mode {
        args.next();
        let mut arguments: Vec<_> = args.collect();
        if mode == "--adopt-update" {
            arguments.extend(["--target".into(), "HEAD".into()]);
        }
        openpilot_runtime_installer::transaction::StageOptions::parse(arguments.into_iter())
            .and_then(|options| {
                let sha = if mode == "--adopt-update" {
                    openpilot_runtime_installer::transaction::adopt(
                        options,
                        &openpilot_runtime_installer::CurlDownload,
                    )?
                } else {
                    openpilot_runtime_installer::transaction::prepare(
                        options,
                        &openpilot_runtime_installer::CurlDownload,
                    )?
                };
                println!("Complete native source/package update staged for {sha}; reboot required");
                Ok(())
            })
    } else {
        openpilot_runtime_installer::Options::parse(args).and_then(|options| {
            openpilot_runtime_installer::run(&options, &openpilot_runtime_installer::CurlDownload)
        })
    };
    match result {
        Ok(()) => println!("Runtime package verified for checkout"),
        Err(error) => {
            eprintln!("runtime installer: {error}");
            std::process::exit(1);
        }
    }
}
