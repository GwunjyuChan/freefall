//! `rustfall bench`: how fast a provider answers (`freefall bench
//! --provider`), and how fast a screenshot becomes the JPEG the model sees.
//!
//! The screen itself is captured by the app (or the Windows and Linux
//! clients), not by the brain, so the grab half of `freefall bench capture`
//! is measured there; `bench live` needs the macOS app.

use std::path::Path;
use std::time::Instant;

use futures_util::StreamExt;
use rustfall_brain::commands::text::{py_repr, py_strip};
use rustfall_config::i18n::Lang;
use rustfall_config::{Config, Env};
use rustfall_llm::{Frame, Message, ProviderError, Request, StreamEvent, get_provider};

/// `sorted(xs)[len(xs) // 2]`.
fn median(xs: &[f64]) -> f64 {
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

/// One tiny request (`_ping`): whether the model answers, and how fast.
pub async fn ping(spec: &str, cfg: &Config, env: &dyn Env) -> (bool, String) {
    let fail = |e: ProviderError| {
        let kind = match e {
            ProviderError::Config(_) => "ValueError",
            ProviderError::Failed(_) => "ProviderError",
        };
        let text: String = e.to_string().chars().take(160).collect();
        (false, format!("FAIL {kind}: {text}"))
    };
    let p = match get_provider(spec, cfg, env) {
        Ok(p) => p,
        Err(e) => return fail(e),
    };
    let start = Instant::now();
    let mut first = None;
    let mut text = String::new();
    let mut s = p.stream(Request {
        messages: vec![Message::user("Reply with the single word: ok")],
        images: vec![],
        max_tokens: 20,
    });
    while let Some(ev) = s.next().await {
        match ev {
            Ok(StreamEvent::Text(t)) => {
                first = first.or(Some(start.elapsed().as_secs_f64() * 1000.0));
                text.push_str(&t);
            }
            Ok(_) => {}
            Err(e) => return fail(e),
        }
    }
    let total = start.elapsed().as_secs_f64() * 1000.0;
    let reply = py_strip(&text);
    if reply.is_empty() {
        return (false, "FAIL no text returned within the 20-token ping limit".into());
    }
    let short: String = reply.chars().take(20).collect();
    (
        true,
        format!(
            "ok  first token {:.0} ms, total {total:.0} ms, reply {}",
            first.unwrap_or(0.0),
            py_repr(&short)
        ),
    )
}

pub struct Options<'a> {
    pub target: &'a str,
    pub n: usize,
    pub frame: Option<&'a Path>,
    pub provider: Option<&'a str>,
    pub provider_n: usize,
}

pub async fn run(o: Options<'_>, cfg: &Config, env: &dyn Env, lang: Lang) -> Result<u8, String> {
    if o.target == "live" {
        eprintln!(
            "{}",
            lang.pick("bench live requires the macOS app", "bench live 需要 macOS 应用")
        );
        return Ok(2);
    }
    match o.frame {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let mut encs = Vec::new();
            let mut sizes = Vec::new();
            let mut last = None;
            for _ in 0..o.n.max(1) {
                let t0 = Instant::now();
                let f = Frame::from_image_bytes(&bytes, cfg.max_edge, cfg.jpeg_quality)?;
                encs.push(t0.elapsed().as_secs_f64() * 1000.0);
                sizes.push(f.jpeg.len() as f64);
                last = Some(f);
            }
            let f = last.expect("at least one run");
            let (w, h, q) = (f.width, f.height, cfg.jpeg_quality);
            let (enc, kb) = (median(&encs), median(&sizes) as u64 / 1024);
            println!(
                "{}",
                lang.pick(
                    format!("frame {w}x{h}: decode, resize and jpeg q{q} median {enc:.1} ms, {kb} KB"),
                    format!("截图 {w}x{h}：解码、缩放和 jpeg q{q} 中位数 {enc:.1} ms，{kb} KB"),
                )
            );
        }
        None => println!(
            "{}",
            lang.pick(
                "capture: the app grabs the screen (time it there); --frame PNG times the JPEG the model sees",
                "截屏：由应用抓取屏幕（请在应用里计时）；--frame PNG 可测模型看到的 JPEG 的编码时间",
            )
        ),
    }
    if let Some(spec) = o.provider {
        for _ in 0..o.provider_n {
            let (_, message) = ping(spec, cfg, env).await;
            println!("{spec}: {message}");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_takes_the_upper_middle() {
        assert_eq!(median(&[3.0, 1.0, 2.0, 4.0]), 3.0);
        assert_eq!(median(&[5.0]), 5.0);
    }
}
