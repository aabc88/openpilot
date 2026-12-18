//! ssikssik's fixed receiver for clip sharing and vision diagnostics.
//! Neither legacy uploader settings nor redirects may select a different host.
use hyper::header;
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::Value;
use std::time::Duration;

pub(crate) const BASE: &str = "https://logs.ssikssik.synology.me";

pub(crate) fn check_origin(headers: &header::HeaderMap) -> Result<(), &'static str> {
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err("json only");
    }
    for origin in headers.get_all(header::ORIGIN) {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .ok_or("origin mismatch")?;
        if origin != format!("http://{host}").as_str()
            && origin != format!("https://{host}").as_str()
        {
            return Err("origin mismatch");
        }
    }
    if headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|value| value != "same-origin" && value != "none")
    {
        return Err("cross-site request");
    }
    Ok(())
}

pub(crate) struct Nas {
    client: Client,
    base: String,
}
impl Nas {
    pub(crate) fn new() -> Result<Self, crate::Error> {
        let client = crate::native_http::builder()?
            .redirect(reqwest::redirect::Policy::none())
            .https_only(true)
            .connect_timeout(Duration::from_secs(20))
            .read_timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| crate::Error::Source(e.to_string()))?;
        Ok(Self {
            client,
            base: BASE.to_owned(),
        })
    }
    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client.request(method, format!("{}{path}", self.base))
    }
}

// Only short JSON receipts are expected. Never reflect response bodies, auth
// headers or deletion keys in errors returned to the browser.
pub(crate) async fn receipt(mut response: Response) -> Option<Value> {
    let mut data = Vec::new();
    while let Some(bytes) = response.chunk().await.ok()? {
        if data.len().saturating_add(bytes.len()) > 64 * 1024 {
            return None;
        }
        data.extend_from_slice(&bytes);
    }
    serde_json::from_slice(&data).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use bytes::Bytes;
    use http_body_util::{BodyExt, Full};
    use hyper::{body::Incoming, service::service_fn, Request};
    use hyper_util::rt::TokioIo;
    use std::convert::Infallible;
    use tokio::{net::TcpListener, task::JoinHandle};

    #[test]
    fn browser_uploads_require_json_and_reject_foreign_origins() {
        let mut headers = header::HeaderMap::new();
        headers.insert(header::HOST, "local.test:7000".parse().unwrap());
        assert!(check_origin(&headers).is_err());
        headers.insert(
            header::CONTENT_TYPE,
            "application/json; charset=utf-8".parse().unwrap(),
        );
        assert!(check_origin(&headers).is_ok());
        headers.insert(header::ORIGIN, "http://other.test".parse().unwrap());
        assert!(check_origin(&headers).is_err());
        headers.insert(header::ORIGIN, "http://local.test:7000".parse().unwrap());
        assert!(check_origin(&headers).is_ok());
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(check_origin(&headers).is_err());
    }

    pub(crate) async fn mock(replies: Vec<(u16, Value)>) -> (Nas, JoinHandle<Vec<Request<Bytes>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for (code, json) in replies {
                let (socket, _) = listener.accept().await.unwrap();
                let (tx, mut rx) = tokio::sync::mpsc::channel(1);
                let service = service_fn(move |req: Request<Incoming>| {
                    let tx = tx.clone();
                    let json = json.to_string();
                    async move {
                        let (parts, body) = req.into_parts();
                        tx.send(Request::from_parts(
                            parts,
                            body.collect().await.unwrap().to_bytes(),
                        ))
                        .await
                        .unwrap();
                        let response = hyper::Response::builder()
                            .status(code)
                            .header("Location", "/forbidden")
                            .body(Full::new(Bytes::from(json)))
                            .unwrap();
                        Ok::<_, Infallible>(response)
                    }
                });
                hyper::server::conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(TokioIo::new(socket), service)
                    .await
                    .unwrap();
                requests.push(rx.recv().await.unwrap());
            }
            requests
        });
        (Nas { client, base }, server)
    }
}
