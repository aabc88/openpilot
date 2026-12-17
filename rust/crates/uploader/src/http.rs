use crate::{diagnostics::python_text, Event, EventSink, Transfer, TransferError, UploadResponse};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use openpilot_http_transport::socket_timeout_agent;
use openpilot_logging::{log_site, record::Level, Value};
use p256::pkcs8::EncodePrivateKey;
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub struct SigningKey {
    algorithm: Algorithm,
    pem: Vec<u8>,
}
impl SigningKey {
    pub fn load(persist: &Path) -> io::Result<Option<Self>> {
        for (name, algorithm) in [("id_rsa", Algorithm::RS256), ("id_ecdsa", Algorithm::ES256)] {
            let path = persist.join("comma").join(name);
            let public = path.with_extension("pub");
            if path.is_file() && public.is_file() {
                let pem = fs::read_to_string(path)?.into_bytes();
                let _ = fs::read_to_string(public)?;
                return Ok(Some(Self { algorithm, pem }));
            }
        }
        Ok(None)
    }
    pub fn from_pem(algorithm: Algorithm, pem: Vec<u8>) -> Self {
        Self { algorithm, pem }
    }
    pub fn token(&self, identity: &str, seconds: u64) -> Result<String, TransferError> {
        self.token_claims(
            &json!({"identity":identity,"nbf":seconds,"iat":seconds,"exp":seconds+3600}),
        )
    }
    pub fn token_claims<T: serde::Serialize>(&self, claims: &T) -> Result<String, TransferError> {
        let key = match self.algorithm {
            Algorithm::RS256 => EncodingKey::from_rsa_pem(&self.pem),
            Algorithm::ES256 if self.pem.starts_with(b"-----BEGIN EC PRIVATE KEY-----") => {
                let pem = std::str::from_utf8(&self.pem)?;
                let key = p256::SecretKey::from_sec1_pem(pem)?;
                let pkcs8 = key.to_pkcs8_der()?;
                Ok(EncodingKey::from_ec_der(pkcs8.as_bytes()))
            }
            Algorithm::ES256 => EncodingKey::from_ec_pem(&self.pem),
            _ => {
                return Err(TransferError::Contract(
                    "unsupported upload signing algorithm",
                ))
            }
        }?;
        jsonwebtoken::encode(&Header::new(self.algorithm), claims, &key)
            .map_err(TransferError::from)
    }
}

pub struct HttpTransfer {
    pub api_host: String,
    pub dongle_id: String,
    pub key: Option<SigningKey>,
    pub version_header: PathBuf,
    pub fake_upload: bool,
    pub socket_timeout: Duration,
}
enum Body {
    File(File),
    Compressed(Cursor<Vec<u8>>),
}
impl Read for Body {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::File(f) => f.read(output),
            Self::Compressed(f) => f.read(output),
        }
    }
}
impl Seek for Body {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::File(f) => f.seek(position),
            Self::Compressed(f) => f.seek(position),
        }
    }
}
impl Body {
    fn open(path: &Path, compress: bool) -> io::Result<Self> {
        let mut file = File::open(path)?;
        if compress {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 10)?;
            io::copy(&mut file, &mut encoder)?;
            Ok(Self::Compressed(Cursor::new(encoder.finish()?)))
        } else {
            Ok(Self::File(file))
        }
    }
    fn length(&mut self) -> io::Result<u64> {
        let size = self.seek(SeekFrom::End(0))?;
        self.seek(SeekFrom::Start(0))?;
        Ok(size)
    }
}

struct Response {
    status: u16,
    body: Vec<u8>,
    length: String,
}
impl HttpTransfer {
    fn agent(&self) -> ureq::Agent {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .timeout_connect(Some(self.socket_timeout))
            .timeout_global(None)
            .max_idle_connections(0)
            // Preserve the inherited PUT default from the repository's uv.lock.
            .user_agent("python-requests/2.34.2")
            .build();
        socket_timeout_agent(config, self.socket_timeout)
    }
    fn api_request_with_enabled(
        &self,
        mut url: url::Url,
        mut method: ureq::http::Method,
        mut headers: BTreeMap<String, String>,
        mut body: Option<&mut Body>,
        enabled: bool,
    ) -> Result<Response, TransferError> {
        if !enabled {
            return Err(TransferError::Contract("comma Connect is disabled"));
        }
        let agent = self.agent();
        for redirects in 0..=30 {
            let mut request = ureq::http::Request::builder()
                .method(method.clone())
                .uri(url.as_str());
            let length = if let Some(ref mut body) = body {
                let length = body.length()?.to_string();
                headers.insert("content-length".into(), length.clone());
                length
            } else {
                headers
                    .get("content-length")
                    .cloned()
                    .unwrap_or_else(|| "0".into())
            };
            for (name, value) in &headers {
                request = request.header(name, value);
            }
            let mut response = if let Some(ref mut body) = body {
                agent.run(request.body(ureq::SendBody::from_reader(&mut **body))?)
            } else {
                agent.run(request.body(())?)
            }?;
            let status = response.status().as_u16();
            let location = response
                .headers()
                .get("location")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let mut bytes = Vec::new();
            response.body_mut().as_reader().read_to_end(&mut bytes)?;
            if let Some(location) =
                location.filter(|_| matches!(status, 301 | 302 | 303 | 307 | 308))
            {
                if redirects == 30 {
                    return Err(TransferError::Contract("exceeded 30 redirects"));
                }
                let next = url.join(&location)?;
                let standard_upgrade = url.scheme() == "http"
                    && next.scheme() == "https"
                    && url.port_or_known_default() == Some(80)
                    && next.port_or_known_default() == Some(443);
                if url.host_str() != next.host_str()
                    || (!standard_upgrade
                        && (url.scheme() != next.scheme()
                            || url.port_or_known_default() != next.port_or_known_default()))
                {
                    headers.remove("authorization");
                }
                if status == 302
                    || status == 303
                    || (status == 301 && method == ureq::http::Method::POST)
                {
                    method = ureq::http::Method::GET;
                }
                if !matches!(status, 307 | 308) {
                    body = None;
                    headers.remove("content-length");
                    headers.remove("content-type");
                    headers.remove("transfer-encoding");
                }
                headers.remove("cookie");
                url = next;
            } else {
                return Ok(Response {
                    status,
                    body: bytes,
                    length,
                });
            }
        }
        Err(TransferError::Contract("redirect limit"))
    }
    fn do_upload(
        &self,
        key: &Path,
        path: &Path,
        events: &mut dyn EventSink,
    ) -> Result<UploadResponse, TransferError> {
        self.do_upload_with_enabled(key, path, events, crate::comma_connect_enabled())
    }
    pub(crate) fn do_upload_with_enabled(
        &self,
        key: &Path,
        path: &Path,
        events: &mut dyn EventSink,
        enabled: bool,
    ) -> Result<UploadResponse, TransferError> {
        if !enabled {
            return Err(TransferError::Contract("comma Connect is disabled"));
        }
        let key_text = key
            .to_str()
            .ok_or(TransferError::Contract("upload key is not UTF-8"))?;
        let seconds = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let token = self
            .key
            .as_ref()
            .ok_or(TransferError::Contract("uploader signing key unavailable"))?
            .token(&self.dongle_id, seconds)?;
        let version = fs::read_to_string(&self.version_header)?;
        let version = version
            .split('"')
            .nth(1)
            .ok_or(TransferError::Contract("invalid version.h"))?;
        let mut url = url::Url::parse(&format!(
            "{}/v1.4/{}/upload_url/",
            self.api_host, self.dongle_id
        ))?;
        url.query_pairs_mut().append_pair("path", key_text);
        let response = self.api_request_with_enabled(
            url,
            ureq::http::Method::GET,
            BTreeMap::from([
                ("authorization".into(), format!("JWT {token}")),
                ("user-agent".into(), format!("openpilot-{version}")),
            ]),
            None,
            enabled,
        )?;
        if response.status == 412 {
            return Ok(UploadResponse {
                status: 412,
                content_length: response.length,
            });
        }
        let value: Value = serde_json::from_slice(&response.body)?;
        let Value::Object(value) = value else {
            return Err(TransferError::Contract("upload URL missing"));
        };
        let url = value
            .get("url")
            .ok_or(TransferError::Contract("upload URL missing"))?;
        let headers = value
            .get("headers")
            .ok_or(TransferError::Contract("upload headers missing"))?;
        events.emit(Event::text(
            log_site!(),
            Level::Debug,
            format!(
                "upload_url v1.4 {} {}",
                python_text(url)?,
                python_text(headers)?
            ),
        ))?;
        if self.fake_upload {
            return Ok(UploadResponse {
                status: 200,
                content_length: "0".into(),
            });
        }
        let Value::Text(url) = url else {
            return Err(TransferError::Contract("upload URL is not a string"));
        };
        let Value::Object(headers) = headers else {
            return Err(TransferError::Contract("upload headers are not an object"));
        };
        let headers = headers
            .iter()
            .map(|(name, value)| {
                let Value::Text(value) = value else {
                    return Err(TransferError::Contract("upload header is not a string"));
                };
                Ok((name.to_ascii_lowercase(), value.clone()))
            })
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let compress =
            key_text.ends_with(".zst") && !path.as_os_str().as_encoded_bytes().ends_with(b".zst");
        let mut body = Body::open(path, compress)?;
        let response = self.api_request_with_enabled(
            url::Url::parse(url)?,
            ureq::http::Method::PUT,
            headers,
            Some(&mut body),
            enabled,
        )?;
        Ok(UploadResponse {
            status: response.status,
            content_length: response.length,
        })
    }
}
impl Transfer for HttpTransfer {
    fn upload(
        &mut self,
        key: &Path,
        path: &Path,
        events: &mut dyn EventSink,
    ) -> Result<UploadResponse, TransferError> {
        self.do_upload(key, path, events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        ffi::OsString,
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    struct EnvGuard {
        key: &'static str,
        previous: Option<OsString>,
    }

    impl EnvGuard {
        fn new(key: &'static str) -> Self {
            let previous = std::env::var_os(key);
            Self { key, previous }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }

    fn pem_encode(label: &str, der: &[u8]) -> Vec<u8> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::with_capacity(der.len().div_ceil(3) * 4);
        for chunk in der.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let triple = (b0 << 16) | (b1 << 8) | b2;
            encoded.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
            encoded.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
            encoded.push(if chunk.len() > 1 {
                TABLE[((triple >> 6) & 0x3f) as usize] as char
            } else {
                '='
            });
            encoded.push(if chunk.len() > 2 {
                TABLE[(triple & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        let mut pem = format!("-----BEGIN {label}-----\n");
        for line in encoded.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).expect("ASCII base64"));
            pem.push('\n');
        }
        pem.push_str(&format!("-----END {label}-----\n"));
        pem.into_bytes()
    }

    fn test_signing_key() -> SigningKey {
        let secret = p256::SecretKey::from_slice(&[1u8; 32]).expect("valid P-256 scalar");
        let pkcs8 = secret.to_pkcs8_der().expect("encode PKCS#8 DER");
        SigningKey::from_pem(Algorithm::ES256, pem_encode("PRIVATE KEY", pkcs8.as_bytes()))
    }

    fn test_transfer(api_host: String, dir: &Path) -> (HttpTransfer, PathBuf) {
        let version_header = dir.join("version.h");
        fs::write(&version_header, "#define COMMA_VERSION \"1.0-test\"\n").expect("write version.h");
        let payload = dir.join("qlog");
        fs::write(&payload, b"test-log-payload").expect("write payload");
        let transfer = HttpTransfer {
            api_host,
            dongle_id: "0123456789abcdef".into(),
            key: Some(test_signing_key()),
            version_header,
            fake_upload: false,
            socket_timeout: Duration::from_secs(5),
        };
        (transfer, payload)
    }

    fn spawn_mock_upload_server() -> (String, thread::JoinHandle<(String, String, Vec<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local mock server");
        let addr = listener.local_addr().expect("mock server addr");
        let base_url = format!("http://{addr}");
        let put_url = format!("{base_url}/upload");
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept GET");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set GET timeout");
            let mut reader = BufReader::new(stream);
            let mut get_line = String::new();
            reader.read_line(&mut get_line).expect("read GET line");
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("read GET header");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
            }
            let body = format!(r#"{{"url":"{put_url}","headers":{{"x-test-header":"ok"}}}}"#);
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .expect("write GET response");
            stream.flush().expect("flush GET response");
            drop(stream);

            let (stream, _) = listener.accept().expect("accept PUT");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set PUT timeout");
            let mut reader = BufReader::new(stream);
            let mut put_line = String::new();
            reader.read_line(&mut put_line).expect("read PUT line");
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("read PUT header");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if let Some((name, value)) = line.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.trim().parse().expect("valid content-length");
                    }
                }
            }
            let mut uploaded = vec![0u8; content_length];
            reader.read_exact(&mut uploaded).expect("read PUT body");
            let mut stream = reader.into_inner();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .expect("write PUT response");
            stream.flush().expect("flush PUT response");
            (get_line, put_line, uploaded)
        });
        (base_url, handle)
    }

    #[test]
    fn http_transfer_blocks_requests_when_comma_connect_disabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let addr = listener.local_addr().expect("listener addr");
        let (transfer, payload) = test_transfer(format!("http://{addr}"), dir.path());
        let mut events = Vec::new();

        let err = match transfer.do_upload_with_enabled(
            Path::new("seg/qlog"),
            &payload,
            &mut events,
            false,
        ) {
            Err(err) => err,
            Ok(_) => panic!("upload must fail when comma Connect is disabled"),
        };
        assert!(matches!(
            err,
            TransferError::Contract("comma Connect is disabled")
        ));

        let req_err = match transfer.api_request_with_enabled(
            url::Url::parse(&format!("http://{addr}/v1.4/test/upload_url/")).expect("valid url"),
            ureq::http::Method::GET,
            BTreeMap::new(),
            None,
            false,
        ) {
            Err(err) => err,
            Ok(_) => panic!("request must fail when comma Connect is disabled"),
        };
        assert!(matches!(
            req_err,
            TransferError::Contract("comma Connect is disabled")
        ));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn http_transfer_allows_upload_when_comma_connect_enabled() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (base_url, server) = spawn_mock_upload_server();
        let (transfer, payload) = test_transfer(base_url, dir.path());
        let mut events = Vec::new();

        let response = transfer
            .do_upload_with_enabled(Path::new("seg/qlog"), &payload, &mut events, true)
            .expect("upload succeeds when enabled");
        assert_eq!(response.status, 200);
        assert_eq!(response.content_length, "16");

        let (get_line, put_line, uploaded) = server.join().expect("mock server thread");
        assert!(get_line.starts_with("GET /v1.4/0123456789abcdef/upload_url/?path=seg%2Fqlog "));
        assert!(put_line.starts_with("PUT /upload "));
        assert_eq!(uploaded, b"test-log-payload");
    }

    #[test]
    fn transfer_trait_enforces_comma_connect_enabled_env() {
        let _lock = crate::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _guard = EnvGuard::new("COMMA_CONNECT_ENABLED");
        let dir = tempfile::tempdir().expect("tempdir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let addr = listener.local_addr().expect("listener addr");
        let (mut transfer, payload) = test_transfer(format!("http://{addr}"), dir.path());
        let mut events = Vec::new();

        std::env::remove_var("COMMA_CONNECT_ENABLED");
        let err = match transfer.upload(Path::new("seg/qlog"), &payload, &mut events) {
            Err(err) => err,
            Ok(_) => panic!("unset COMMA_CONNECT_ENABLED must disable uploads"),
        };
        assert!(matches!(
            err,
            TransferError::Contract("comma Connect is disabled")
        ));

        std::env::set_var("COMMA_CONNECT_ENABLED", "0");
        let err = match transfer.upload(Path::new("seg/qlog"), &payload, &mut events) {
            Err(err) => err,
            Ok(_) => panic!("COMMA_CONNECT_ENABLED=0 must disable uploads"),
        };
        assert!(matches!(
            err,
            TransferError::Contract("comma Connect is disabled")
        ));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        let (base_url, server) = spawn_mock_upload_server();
        transfer.api_host = base_url;
        std::env::set_var("COMMA_CONNECT_ENABLED", "1");
        let response = transfer
            .upload(Path::new("seg/qlog"), &payload, &mut events)
            .expect("COMMA_CONNECT_ENABLED=1 enables uploads");
        assert_eq!(response.status, 200);
        let (_, _, uploaded) = server.join().expect("mock server thread");
        assert_eq!(uploaded, b"test-log-payload");
    }
}
