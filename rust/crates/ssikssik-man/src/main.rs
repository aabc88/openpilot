fn main() {
    if let Err(error) = openpilot_managed_entry::runtime(
        "openpilot.selfdrive.ssikssik.ssikssik_man",
        "ssikssik_man",
        || openpilot_ssikssik_man::native::run().map_err(openpilot_managed_entry::StepError::raised),
    ) {
        eprintln!("carrot_man: {error}");
        std::process::exit(1);
    }
}
