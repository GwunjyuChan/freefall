//! Scripted provider for tests and offline demos (providers/fake.py): streams
//! canned text in small chunks, like a real model.

use rustfall_config::WireFormat;

use crate::{CoordinateSpace, EventStream, Frame, Provider, Request, StreamEvent};

pub const DEFAULT_SCRIPT: &str = "open \"Safari\"\nwait 500\ndone \"opened Safari (scripted)\"\n";

/// The demo keeps its usual target when it fits, otherwise the screenshot's
/// centre.
pub fn demo_script(frame: Option<&Frame>) -> String {
    let (mut x, mut y) = (640, 360);
    if let Some(f) = frame
        && (x >= f.width || y >= f.height)
    {
        (x, y) = (f.width / 2, f.height / 2);
    }
    format!(
        "say \"This is a dry run. I plan every click and key, and post nothing.\"\nmove {x} {y}\nclick {x} {y}\n\
         type \"hello from Freefall\"\ndone \"dry run finished, nothing was sent to your apps\"\n"
    )
}

pub struct FakeProvider {
    name: String,
    model: String,
    chunk: usize,
}

impl FakeProvider {
    pub fn new(model: &str) -> Self {
        let model = if model.is_empty() { "scripted" } else { model };
        Self {
            name: format!("fake:{model}"),
            model: model.into(),
            chunk: 7,
        }
    }
}

impl Provider for FakeProvider {
    fn name(&self) -> &str {
        &self.name
    }
    fn format(&self) -> Option<WireFormat> {
        None
    }
    fn base_url(&self) -> &str {
        ""
    }
    fn supports_images(&self) -> bool {
        true
    }
    fn coordinate_space(&self) -> CoordinateSpace {
        CoordinateSpace::Pixels
    }

    fn stream(&self, req: Request) -> EventStream {
        let text = if self.model == "demo" {
            demo_script(req.images.last())
        } else {
            DEFAULT_SCRIPT.to_string()
        };
        let chars: Vec<char> = text.chars().collect();
        let mut events = vec![Ok(StreamEvent::Headers)];
        events.extend(
            chars
                .chunks(self.chunk)
                .map(|c| Ok(StreamEvent::Text(c.iter().collect()))),
        );
        Box::pin(futures_util::stream::iter(events))
    }
}
