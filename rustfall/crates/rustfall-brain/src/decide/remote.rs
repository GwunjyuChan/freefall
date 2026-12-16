//! The remote deciders: OpenAI Decisions (decide/openai_decisions.py),
//! TypeSafe Jev directly or through OpenRouter (decide/jev.py) and NVIDIA
//! Nemotron Decision on your own server (decide/nemotron.py).

use std::time::{Duration, Instant};

use rustfall_llm::Frame;
use rustfall_llm::http::post_json_raw;
use serde_json::{Map, Value, json};

use super::structured::{answers, levels, py_dumps, validate, value_error};
use super::{Answer, DecideError, DecideFuture, DecideInput, Decider, Kind, Question};

fn failed(kind: &str, message: impl Into<String>) -> DecideError {
    DecideError::Failed {
        kind: kind.into(),
        message: message.into(),
    }
}

fn image_url(f: &Frame) -> String {
    format!("data:image/jpeg;base64,{}", f.b64())
}

/// One Decisions API question.
pub fn decisions_question(q: &Question) -> Value {
    let mut item = json!({"name": q.name, "type": q.kind.as_str(), "instructions": q.instructions});
    match q.kind {
        Kind::Choice => {
            let choices: Vec<Value> = q
                .options
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(|o| json!({"value": o}))
                .collect();
            item["choices"] = json!(choices);
        }
        Kind::Score => {
            let lv: Vec<Value> = levels(q)
                .into_iter()
                .enumerate()
                .map(|(i, l)| json!({"label": i.to_string(), "description": l}))
                .collect();
            item["levels"] = json!(lv);
        }
        Kind::Predicate => {}
    }
    item
}

/// The OpenAI Decisions request body.
pub fn decisions_body(questions: &[Question], input: &DecideInput) -> Value {
    let mut parts = Vec::new();
    if !input.text.is_empty() {
        parts.push(json!({"type": "input_text", "text": input.text}));
    }
    if let Some(state) = input.state {
        parts.push(json!({"type": "input_json", "data": state}));
    }
    for f in input.images {
        parts.push(json!({"type": "input_image", "image_url": image_url(f)}));
    }
    json!({
        "model": "gpt-6-luna",
        "input": [{"role": "user", "content": parts}],
        "questions": questions.iter().map(decisions_question).collect::<Vec<_>>(),
    })
}

/// The System One question table (Jev, Nemotron).
pub fn systemone_questions(questions: &[Question]) -> Value {
    let mut items = Map::new();
    for q in questions {
        let mut item = json!({"instructions": q.instructions, "type": q.kind.as_str()});
        match q.kind {
            Kind::Predicate => item["type"] = json!("noul"),
            Kind::Choice => {
                let crit: Map<String, Value> = q
                    .options
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .map(|o| (o.clone(), json!(o)))
                    .collect();
                item["criteria"] = Value::Object(crit);
            }
            Kind::Score => item["criteria"] = json!(levels(q)),
        }
        items.insert(q.name.clone(), item);
    }
    Value::Object(items)
}

/// Answers from a System One reply.
pub fn systemone_answers(
    questions: &[Question],
    reply: &Value,
    backend: &str,
    start: Instant,
) -> Result<Vec<Answer>, String> {
    let Some(table) = reply
        .as_object()
        .and_then(|r| r.get("answers"))
        .and_then(Value::as_object)
    else {
        return Err("System One reply has no answers object".into());
    };
    let mut rows = Vec::new();
    for (name, row) in table {
        let Some(obj) = row.as_object() else {
            return Err("Invalid decision answer".into());
        };
        let mut obj = obj.clone();
        if obj.get("type") == Some(&json!("noul")) {
            let Some(p) = obj.get("noul").cloned() else {
                return Err("Missing noul in decision answer".into());
            };
            obj = Map::new();
            obj.insert("type".into(), json!("predicate"));
            obj.insert("probability".into(), p);
        }
        obj.insert("name".into(), json!(name));
        rows.push(Value::Object(obj));
    }
    answers(questions, &Value::Array(rows), backend, start)
}

/// The OpenAI Decisions API (`openai:gpt-6-luna`).
pub struct OpenAIDecisions {
    pub api_key: Option<String>,
    pub base_url: String,
}

impl Decider for OpenAIDecisions {
    fn name(&self) -> &str {
        "openai:gpt-6-luna"
    }

    fn decide<'a>(&'a self, questions: &'a [Question], input: DecideInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            if questions.is_empty() {
                return Ok(vec![]);
            }
            validate(questions).map_err(value_error)?;
            let start = Instant::now();
            let body = decisions_body(questions, &input);
            let key = self
                .api_key
                .clone()
                .ok_or_else(|| failed("KeyError", "OPENAI_API_KEY"))?;
            let url = format!("{}/decisions", self.base_url.trim_end_matches('/'));
            let headers = vec![("Authorization".to_string(), format!("Bearer {key}"))];
            let (status, raw) = post_json_raw(
                &url,
                &headers,
                &body,
                std::slice::from_ref(&key),
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| failed("ConnectError", e.to_string()))?;
            if status >= 400 {
                return Err(failed("HTTPStatusError", format!("HTTP {status}")));
            }
            let reply: Value = serde_json::from_slice(&raw).map_err(|_| failed("JSONDecodeError", "not JSON"))?;
            let rows = reply
                .get("answers")
                .cloned()
                .ok_or_else(|| failed("KeyError", "answers"))?;
            answers(questions, &rows, self.name(), start).map_err(value_error)
        })
    }
}

/// TypeSafe Jev, directly (`jev[:model]`, POST /systemone) or through
/// OpenRouter's Decisions API (`jev:openrouter:typesafe/jev-1.14`).
pub struct JevDecider {
    pub model: String,
    pub api_key: Option<String>,
    pub base_url: String,
    pub openrouter: bool,
    name: String,
}

impl JevDecider {
    pub fn new(model: &str, api_key: Option<String>, base_url: &str, openrouter: bool) -> Self {
        let name = if openrouter {
            format!("openrouter:{model}")
        } else {
            format!("typesafe:{model}")
        };
        Self {
            model: model.into(),
            api_key,
            base_url: base_url.trim_end_matches('/').into(),
            openrouter,
            name,
        }
    }

    /// The request path and body.
    pub fn request(
        &self,
        questions: &[Question],
        input: &DecideInput,
        asset_id: impl Fn() -> String,
    ) -> (String, Value) {
        let mut evidence = json!({"text": input.text, "context": state_or_empty(input.state)});
        let mut body =
            json!({"model": self.model, "state": evidence.clone(), "questions": systemone_questions(questions)});
        if self.openrouter {
            let mut state = vec![json!(py_dumps(&evidence))];
            state.extend(
                input
                    .images
                    .iter()
                    .map(|f| json!({"type": "image_url", "image_url": {"url": image_url(f)}})),
            );
            body["state"] = json!(state);
            return ("decisions".into(), body);
        }
        if !input.images.is_empty() {
            let mut assets = Map::new();
            for f in input.images {
                assets.insert(
                    asset_id(),
                    json!({"type": "image", "format": "jpg", "data_base64": f.b64()}),
                );
            }
            evidence["frames"] = json!(assets.keys().collect::<Vec<_>>());
            body["state"] = evidence;
            body["assets"] = Value::Object(assets);
        }
        ("systemone".into(), body)
    }
}

/// Python's `state or {}`.
fn state_or_empty(state: Option<&Value>) -> Value {
    match state {
        None | Some(Value::Null) => json!({}),
        Some(Value::Object(o)) if o.is_empty() => json!({}),
        Some(v) => v.clone(),
    }
}

/// A random version-4 UUID string, for image asset ids.
pub fn uuid4() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        h.write_usize(i);
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

impl Decider for JevDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn decide<'a>(&'a self, questions: &'a [Question], input: DecideInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            if questions.is_empty() {
                return Ok(vec![]);
            }
            validate(questions).map_err(value_error)?;
            let env = if self.openrouter {
                "OPENROUTER_API_KEY"
            } else {
                "TYPESAFE_API_KEY"
            };
            let key = self.api_key.clone().ok_or_else(|| failed("KeyError", env))?;
            let start = Instant::now();
            let (path, body) = self.request(questions, &input, uuid4);
            let url = format!("{}/{path}", self.base_url);
            let headers = vec![("Authorization".to_string(), format!("Bearer {key}"))];
            let (status, raw) = post_json_raw(
                &url,
                &headers,
                &body,
                std::slice::from_ref(&key),
                Duration::from_secs(30),
            )
            .await
            .map_err(|e| failed("ConnectError", e.to_string()))?;
            if status >= 400 {
                return Err(failed("HTTPStatusError", format!("HTTP {status}")));
            }
            let reply: Value = serde_json::from_slice(&raw).map_err(|_| failed("JSONDecodeError", "not JSON"))?;
            systemone_answers(questions, &reply, &self.name, start).map_err(value_error)
        })
    }
}

pub const NEMOTRON_MODEL: &str = "nvidia/NVIDIA-Nemotron-3.5-Decision-8B-NVFP4";

/// NVIDIA Nemotron Decision on your own vLLM or SGLang server. Reads text
/// only and needs no key. A reply that is not a complete answer set fails
/// closed (the gate asks).
pub struct NemotronDecider {
    pub model: String,
    pub base_url: String,
    name: String,
}

impl NemotronDecider {
    pub fn new(model: &str, base_url: &str) -> Self {
        Self {
            model: model.into(),
            base_url: base_url.trim_end_matches('/').into(),
            name: format!("nemotron:{model}"),
        }
    }

    pub fn body(&self, questions: &[Question], input: &DecideInput) -> Value {
        json!({
            "model": self.model,
            "state": {"text": input.text, "context": state_or_empty(input.state)},
            "questions": systemone_questions(questions),
        })
    }
}

impl Decider for NemotronDecider {
    fn name(&self) -> &str {
        &self.name
    }

    fn text_only(&self) -> bool {
        true
    }

    fn decide<'a>(&'a self, questions: &'a [Question], input: DecideInput<'a>) -> DecideFuture<'a> {
        Box::pin(async move {
            if questions.is_empty() {
                return Ok(vec![]);
            }
            validate(questions).map_err(value_error)?;
            let no_state = matches!(input.state, None | Some(Value::Null)) || input.state == Some(&json!({}));
            if !input.images.is_empty() && input.text.is_empty() && no_state {
                return Err(value_error(
                    "Nemotron Decision reads text only and got only a screenshot",
                ));
            }
            let start = Instant::now();
            let url = format!("{}/systemone", self.base_url);
            let (status, raw) = post_json_raw(&url, &[], &self.body(questions, &input), &[], Duration::from_secs(10))
                .await
                .map_err(|e| failed("ConnectError", e.to_string()))?;
            if status >= 400 {
                return Err(DecideError::Malformed(format!(
                    "Nemotron server answered HTTP {status}"
                )));
            }
            let unusable = || DecideError::Malformed("Nemotron server sent no usable answers".into());
            let reply: Value = serde_json::from_slice(&raw).map_err(|_| unusable())?;
            systemone_answers(questions, &reply, &self.name, start).map_err(|_| unusable())
        })
    }
}
