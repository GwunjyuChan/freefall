//! `rustfall doctor`'s model check: one tiny request that says whether the
//! model answers, whether it reads images, and how fast.

use std::time::{Duration, Instant};

use futures_util::StreamExt;

use crate::{Frame, Message, Provider, Request, StreamEvent};

#[derive(Debug, Default)]
pub struct ProbeResult {
    pub reply: String,
    /// Request start to response headers.
    pub headers: Option<Duration>,
    pub first_token: Option<Duration>,
    pub total: Duration,
    /// The model named the colour of the test image.
    pub sees_images: bool,
    pub error: Option<String>,
}

/// Send a plain red square and ask for its colour.
pub async fn probe(provider: &dyn Provider) -> ProbeResult {
    let start = Instant::now();
    let mut r = ProbeResult::default();
    let req = Request {
        messages: vec![
            Message::system("Answer with one lowercase English word."),
            Message::user("What colour fills the attached image?"),
        ],
        images: if provider.supports_images() {
            vec![Frame::solid(64, 64, [220, 20, 20])]
        } else {
            vec![]
        },
        max_tokens: 64,
    };
    let mut s = provider.stream(req);
    while let Some(ev) = s.next().await {
        match ev {
            Ok(StreamEvent::Headers) => r.headers = r.headers.or(Some(start.elapsed())),
            Ok(StreamEvent::Text(t)) => {
                r.first_token = r.first_token.or(Some(start.elapsed()));
                r.reply.push_str(&t);
            }
            Ok(StreamEvent::Usage { .. }) => {}
            Err(e) => {
                r.error = Some(e.to_string());
                break;
            }
        }
    }
    r.total = start.elapsed();
    r.sees_images = provider.supports_images() && r.reply.to_lowercase().contains("red");
    r
}
