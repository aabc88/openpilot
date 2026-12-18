//! Session protocol for the fixed clip service. A delete key remains durable
//! until that service confirms deletion of this specific clip.
use super::{
    bundle::{Bundle, Piece},
    store::{self, Store},
    Job, CONNECTION,
};
use crate::nas::{self, Nas};
use bytes::Bytes;
use futures_util::stream;
use http_body_util::StreamBody;
use hyper::body::Frame;
use reqwest::{Method, RequestBuilder};
use serde_json::json;
use std::{
    io::{self, SeekFrom},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const ROOT: &str = "/clip/api/v1/clips";
const INVALID: &str = "공유 서버의 답을 이해하지 못했어요.";
const STORE_ERROR: &str = "공유 목록을 저장하지 못했어요.";
const VIDEO_ERROR: &str = "영상 파일을 읽지 못했어요. 다시 시도해 주세요.";
const TIMEOUT: &str = "서버가 영상을 너무 오래 만들고 있어요. 잠시 뒤 목록에서 확인해 주세요.";
const CHUNK: u64 = 4 * 1024 * 1024;

fn safe_link(url: &str) -> bool {
    let Some(code) = url
        .strip_prefix(nas::BASE)
        .and_then(|s| s.strip_prefix("/clip/v/"))
    else {
        return false;
    };
    code.len() == 43
        && code
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
}

pub(super) async fn delete(nas: &Nas, store: &Store, id: &str, key: &str) -> Result<(), String> {
    let response = nas
        .request(Method::POST, &format!("{ROOT}/{id}/delete"))
        .timeout(Duration::from_secs(15))
        .header("X-Delete-Key", key)
        .send()
        .await
        .map_err(|_| CONNECTION)?;
    let code = response.status().as_u16();
    let body = nas::receipt(response).await.unwrap_or_default();
    if (code == 200 && body["deleted"] == id) || (code == 404 && body["gone"] == true) {
        return store.remove(id).await.map_err(|_| STORE_ERROR.to_owned());
    }
    Err(format!("공유 서버가 지우지 않았어요 ({code})."))
}

enum Failure {
    Message(String),
    Original,
    Timeout,
}
impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self::Message(message.to_owned())
    }
}
fn server_problem(status: u16) -> Failure {
    match status {
        429 => "지금은 공유가 너무 많아요. 잠시 뒤 다시 해 주세요.".into(),
        507 => "공유 서버의 저장 공간이 부족해요.".into(),
        413 => "영상이나 기록이 너무 커요.".into(),
        _ => Failure::Message(format!("공유 서버가 요청을 받지 않았어요 ({status}).")),
    }
}

type ResultOf<T> = Result<T, Failure>;

async fn request(job: &Job, request: RequestBuilder) -> ResultOf<reqwest::Response> {
    job.check()?;
    let response = request.send().await.map_err(|_| CONNECTION)?;
    if response.status().as_u16() != 200 {
        return Err(server_problem(response.status().as_u16()));
    }
    Ok(response)
}

struct Reader {
    job: Arc<Job>,
    file: tokio::fs::File,
    piece: Piece,
    index: usize,
    sent: u64,
    total: u64,
    failed: Arc<AtomicBool>,
}
impl Reader {
    async fn chunk(&mut self) -> io::Result<Option<Frame<Bytes>>> {
        while let Some(range) = self.piece.ranges.get_mut(self.index) {
            if range.is_empty() {
                self.index += 1;
                continue;
            }
            self.job.check().map_err(io::Error::other)?;
            self.file.seek(SeekFrom::Start(range.start)).await?;
            let n = (range.end - range.start).min(CHUNK);
            let mut buf = vec![0; n as usize];
            self.file.read_exact(&mut buf).await?;
            range.start += n;
            if !self.piece.matches(&self.file.metadata().await?) {
                return Err(io::Error::other(VIDEO_ERROR));
            }
            self.job.check().map_err(io::Error::other)?;
            self.sent += n;
            self.job
                .update(json!({"percent":25+55*self.sent/self.total}));
            return Ok(Some(Frame::data(Bytes::from(buf))));
        }
        Ok(None)
    }
}

async fn send_piece(
    job: &Arc<Job>,
    request: RequestBuilder,
    piece: &Piece,
    original: bool,
    sent: u64,
    total: u64,
) -> ResultOf<()> {
    job.check()?;
    let read_error = || {
        if original {
            Failure::Original
        } else {
            Failure::from(VIDEO_ERROR)
        }
    };
    let file = tokio::fs::File::open(&piece.path)
        .await
        .map_err(|_| read_error())?;
    if !piece.matches(&file.metadata().await.map_err(|_| read_error())?) {
        return Err(read_error());
    }
    let failed = Arc::new(AtomicBool::new(false));
    let reader = Reader {
        file,
        piece: piece.clone(),
        job: job.clone(),
        index: 0,
        sent,
        total,
        failed: failed.clone(),
    };
    let stream = stream::try_unfold(reader, |mut reader| async move {
        match reader.chunk().await {
            Ok(chunk) => Ok(chunk.map(|data| (data, reader))),
            Err(e) => {
                reader.failed.store(true, Ordering::Relaxed);
                Err(e)
            }
        }
    });
    job.check()?;
    let response = request
        .header(
            "Content-Type",
            if original { "video/hevc" } else { "video/mp2t" },
        )
        .header("Content-Length", piece.size())
        .body(reqwest::Body::wrap(StreamBody::new(stream)))
        .send()
        .await;
    job.check()?;
    if failed.load(Ordering::Relaxed) {
        return Err(read_error());
    }
    match response.map_err(|_| CONNECTION)?.status().as_u16() {
        200 => Ok(()),
        400 | 413 if original => Err(Failure::Original),
        code => Err(server_problem(code)),
    }
}

struct Attempt<'a> {
    job: &'a Arc<Job>,
    nas: &'a Nas,
    store: &'a Store,
    bundle: &'a Bundle,
    made: Option<(String, String)>,
    poll: Duration,
}

impl Attempt<'_> {
    async fn upload(&mut self, sources: &[Piece], original: bool) -> ResultOf<()> {
        let job = self.job;
        let clip = &job.clip;
        let video = if original { "hevc" } else { "ts" };
        job.update(
            json!({"phase":"uploading","message":"서버에 올리는 중","percent":25,"video":video}),
        );
        let meta = &self.bundle.meta;
        let body = json!({
            "device": job.device(),
            "video": video,
            "sources": sources.iter().map(|p| &p.frames).collect::<Vec<_>>(),
            "startWallMs": meta["startWallMs"],
            "title": clip.title,
            "note": clip.note,
            "car": meta["car"],
            "route": meta["route"],
        });
        let response = request(
            job,
            self.nas
                .request(Method::POST, ROOT)
                .header("Content-Type", "application/json")
                .body(body.to_string()),
        )
        .await?;
        let created = nas::receipt(response).await.ok_or(INVALID)?;
        let id = created["id"]
            .as_str()
            .filter(|id| store::valid_id(id))
            .ok_or(INVALID)?;
        let key = created["deleteKey"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(INVALID)?;
        self.made = Some((id.into(), key.into()));
        let token = created["token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(INVALID)?;
        let url = created["url"]
            .as_str()
            .filter(|s| safe_link(s))
            .ok_or(INVALID)?;
        if created["ok"] != true {
            return Err(INVALID.into());
        }
        let duration = meta["frames"].as_f64().ok_or(INVALID)? / 20.;
        let item = json!({
            "id": id, "url": url, "deleteKey": key,
            "title": clip.title, "note": clip.note, "segment": clip.segment,
            "start": clip.start, "end": clip.end,
            "durationS": super::telemetry::round(duration, 1),
            "created": chrono::Utc::now().timestamp(),
            "state": "uploading", "video": video, "expiresAt": created["expiresAt"],
        });
        self.store.add(item).await.map_err(|_| STORE_ERROR)?;
        let auth = |method, part: &str| {
            self.nas
                .request(method, &format!("{ROOT}/{id}/{part}"))
                .bearer_auth(token)
        };
        let mut sent = self.bundle.data.len() as u64;
        let total = sent + sources.iter().map(Piece::size).sum::<u64>();
        request(
            job,
            auth(Method::PUT, "data")
                .header("Content-Type", "application/gzip")
                .body(self.bundle.data.clone()),
        )
        .await?;
        for (n, piece) in sources.iter().enumerate() {
            send_piece(
                job,
                auth(Method::PUT, &format!("source/{n}")),
                piece,
                original,
                sent,
                total,
            )
            .await?;
            sent += piece.size();
        }
        job.update(
            json!({"phase":"processing","message":"서버에서 영상을 자르는 중","percent":82}),
        );
        request(job, auth(Method::POST, "finish")).await?;
        let start = Instant::now();
        let mut percent = 82;
        loop {
            tokio::time::sleep(self.poll).await;
            let response = request(job, auth(Method::GET, "status")).await?;
            let status = nas::receipt(response).await.unwrap_or_default();
            match status["state"].as_str() {
                Some("ready") => break,
                Some("failed") if original => return Err(Failure::Original),
                Some("failed") => return Err("서버에서 영상을 만들지 못했어요.".into()),
                _ if start.elapsed() > Duration::from_secs(360) => return Err(Failure::Timeout),
                _ => {
                    percent = (percent + 2).min(97);
                    job.update(json!({"percent":percent}));
                }
            }
        }
        job.check()?;
        self.store
            .mark(id, "ready")
            .await
            .map_err(|_| STORE_ERROR)?;
        job.check()?;
        job.update(json!({"phase":"ready","message":"링크가 준비됐어요","percent":100,"url":url}));
        Ok(())
    }
}

async fn guarded(
    job: &Job,
    future: impl std::future::Future<Output = ResultOf<()>>,
) -> ResultOf<()> {
    job.check()?;
    tokio::pin!(future);
    loop {
        tokio::select! {
            result = &mut future => {
                job.check()?;
                return result;
            },
            _ = tokio::time::sleep(Duration::from_millis(500)) => job.check()?,
        }
    }
}

pub(super) async fn run(
    nas: &Nas,
    store: &Store,
    job: &Arc<Job>,
    bundle: Bundle,
) -> Result<(), String> {
    let mut attempt = Attempt {
        nas,
        store,
        job,
        bundle: &bundle,
        made: None,
        poll: Duration::from_secs(2),
    };
    for original in [true, false] {
        let sources = if original {
            let Some(s) = &bundle.originals else {
                continue;
            };
            s
        } else {
            &bundle.low
        };
        let Err(problem) = guarded(job, attempt.upload(sources, original)).await else {
            return Ok(());
        };
        if let Some((id, key)) = attempt.made.take() {
            if matches!(problem, Failure::Timeout) {
                let _ = store.mark(&id, "processing").await;
            } else if delete(nas, store, &id, &key).await.is_err() {
                let _ = store.mark(&id, "failed").await;
            }
        }
        match problem {
            Failure::Timeout => return Err(TIMEOUT.to_owned()),
            Failure::Message(message) => return Err(message),
            Failure::Original => job.check()?,
        }
    }
    Err(VIDEO_ERROR.into())
}
