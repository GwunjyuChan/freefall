//! Speech-to-text requests against a tiny HTTP server on 127.0.0.1: what is
//! sent (and what never is), and how each answer reads.

use std::time::Duration;

use rustfall_voice::stt::{
    GeminiTranscription, LocalWhisper, OpenAiTranscription, Stt, SttError, Transport, probe_local, transcription_error,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// One request as the server read it.
struct Request {
    head: String,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<String> {
        self.head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    }

    fn line(&self) -> &str {
        self.head.lines().next().unwrap_or_default()
    }
}

/// Serve `reply` (status line onward, without Content-Length) to every
/// request; the requests come back on the channel.
async fn server(
    status: &'static str,
    extra: &'static str,
    body: &'static str,
) -> (String, mpsc::UnboundedReceiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let split = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..split]).to_string();
                let mut req = Request {
                    head,
                    body: buf[split + 4..].to_vec(),
                };
                let len: usize = req.header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
                while req.body.len() < len {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.body.extend_from_slice(&chunk[..n]);
                }
                let _ = tx.send(req);
                let reply = format!(
                    "HTTP/1.1 {status}\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(reply.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/v1"), rx)
}

/// 0.1 s of a loud square wave, 24 kHz PCM16.
fn speech() -> Vec<u8> {
    b"\x00\x10\x00\xf0".repeat(1_200)
}

fn contains(hay: &[u8], needle: &str) -> bool {
    hay.windows(needle.len()).any(|w| w == needle.as_bytes())
}

/// The sample rate in a WAV file somewhere in a multipart body.
fn wav_rate(body: &[u8]) -> u32 {
    let at = body.windows(4).position(|w| w == b"RIFF").expect("a WAV part");
    u32::from_le_bytes(body[at + 24..at + 28].try_into().unwrap())
}

#[tokio::test]
async fn local_whisper_sends_16khz_wav_and_no_key() {
    let (base, mut rx) = server("200 OK", "", r#"{"text": " open notes "}"#).await;
    let stt = LocalWhisper::new("", &base, "fr").unwrap();
    assert_eq!(stt.transcribe(&speech(), 24_000).await.unwrap(), "open notes");
    let req = rx.recv().await.unwrap();
    assert_eq!(req.line(), "POST /v1/audio/transcriptions HTTP/1.1");
    assert!(req.header("authorization").is_none());
    assert!(
        req.header("content-type")
            .unwrap()
            .starts_with("multipart/form-data; boundary=")
    );
    assert_eq!(wav_rate(&req.body), 16_000);
    for field in [
        "name=\"model\"",
        "whisper-1",
        "name=\"language\"",
        "fr",
        "name=\"file\"",
    ] {
        assert!(contains(&req.body, field), "{field}");
    }
}

#[tokio::test]
async fn local_whisper_refuses_a_redirect() {
    let (base, _rx) = server("302 Found", "Location: http://example.com/\r\n", "{}").await;
    let stt = LocalWhisper::new("", &base, "").unwrap();
    let err = stt.transcribe(&speech(), 24_000).await.unwrap_err();
    assert_eq!(err, SttError::LocalRedirect(302));
    assert_eq!(
        probe_local(&base, Duration::from_secs(2)).await,
        format!("REFUSED: {base}/models redirects elsewhere")
    );
}

#[tokio::test]
async fn local_whisper_not_running() {
    // Bind, then close: nothing listens on that port.
    let port = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let base = format!("http://127.0.0.1:{port}/v1");
    let stt = LocalWhisper::new("", &base, "").unwrap();
    let err = stt.transcribe(&speech(), 24_000).await.unwrap_err();
    // Windows retries a refused loopback connect for about 2 s, which can
    // run into the connect timeout instead.
    let SttError::LocalUnreachable { base: b, kind } = &err else {
        panic!("{err:?}")
    };
    assert_eq!(b, &base);
    let want = match kind {
        Transport::Connect => "Cannot reach the speech service.",
        Transport::Timeout if cfg!(windows) => "Speech service timed out. Try again.",
        other => panic!("{other:?}"),
    };
    assert_eq!(transcription_error("whisper-local", &err), want);
    assert_eq!(
        probe_local(&base, Duration::from_secs(2)).await,
        format!("not running ({base})")
    );
}

#[tokio::test]
async fn local_whisper_http_error() {
    let (base, _rx) = server("500 Internal Server Error", "", r#"{"error": "model not loaded"}"#).await;
    let stt = LocalWhisper::new("", &base, "").unwrap();
    let err = stt.transcribe(&speech(), 24_000).await.unwrap_err();
    assert!(
        matches!(
            err,
            SttError::Http {
                status: 500,
                local: true,
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(
        transcription_error("whisper-local", &err),
        "Transcription failed (HTTP 500)."
    );
    assert_eq!(
        probe_local(&base, Duration::from_secs(2)).await,
        format!("answers at {base} (HTTP 500 on GET; transcription not checked)")
    );
}

#[tokio::test]
async fn openai_sends_the_key_and_24khz() {
    let (base, mut rx) = server("200 OK", "", r#"{"text": "search"}"#).await;
    let stt = OpenAiTranscription::new("gpt-4o-mini-transcribe", Some("sk-test".into()), &base, "openai", "");
    assert_eq!(stt.transcribe(&speech(), 24_000).await.unwrap(), "search");
    let req = rx.recv().await.unwrap();
    assert_eq!(req.header("authorization").as_deref(), Some("Bearer sk-test"));
    assert_eq!(wav_rate(&req.body), 24_000);
    assert!(contains(&req.body, "gpt-4o-mini-transcribe"));
    assert!(!contains(&req.body, "name=\"language\""));
}

#[tokio::test]
async fn keyless_compatible_server_gets_no_auth_header() {
    let (base, mut rx) = server("200 OK", "", r#"{"text": "hi"}"#).await;
    let stt = OpenAiTranscription::new("whisper", None, &base, "openai-compatible", "");
    assert_eq!(stt.transcribe(&speech(), 24_000).await.unwrap(), "hi");
    assert!(rx.recv().await.unwrap().header("authorization").is_none());
}

#[tokio::test]
async fn gemini_skips_thoughts() {
    let (base, mut rx) = server(
        "200 OK",
        "",
        r#"{"candidates": [{"content": {"parts": [{"text": "hmm", "thought": true}, {"text": " open mail "}]}}]}"#,
    )
    .await;
    let stt = GeminiTranscription::new("", Some("g-test".into()), &base, "");
    assert_eq!(stt.transcribe(&speech(), 24_000).await.unwrap(), "open mail");
    let req = rx.recv().await.unwrap();
    assert!(req.line().contains(":generateContent"), "{}", req.line());
    assert_eq!(req.header("x-goog-api-key").as_deref(), Some("g-test"));
}
