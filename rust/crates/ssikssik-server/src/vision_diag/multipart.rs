/// The NAS expects a single part, even when a console capture was supplied.
pub(super) fn encode(report: &str) -> (String, Vec<u8>) {
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    let body = format!(
        "--{boundary}\r\nContent-Type: text/plain\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"tmux.log\"\r\n\r\n{report}\r\n--{boundary}--\r\n"
    );
    (
        format!("multipart/form-data; boundary={boundary}"),
        body.into_bytes(),
    )
}
