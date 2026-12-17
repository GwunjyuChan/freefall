//! The decoding loops of onnx-asr 0.13 for the three model families in the
//! catalog: NeMo Conformer TDT (Parakeet), NeMo Conformer AED (Canary) and
//! Whisper exported by Optimum (encoder + merged decoder with a cache).

use std::collections::HashMap;

use super::net::{Data, Net, Tensor};

/// id -> text (a later line wins, like a Python dict) and text -> id (also
/// the later id), and the first id whose text is `first`.
fn maps(lines: &[(i64, String)]) -> (HashMap<i64, String>, HashMap<String, i64>) {
    let mut vocab = HashMap::new();
    for (i, t) in lines {
        vocab.insert(*i, t.clone());
    }
    // Python builds the reverse map from the id map, in first-insertion order.
    let mut order: Vec<i64> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (i, _) in lines {
        if seen.insert(*i) {
            order.push(*i);
        }
    }
    let mut ids = HashMap::new();
    for i in order {
        ids.insert(vocab[&i].clone(), i);
    }
    (vocab, ids)
}

/// numpy's argmax: the first largest value.
pub fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, x) in v.iter().enumerate() {
        if *x > v[best] {
            best = i;
        }
    }
    best
}

/// `vocab.txt` of a NeMo model: "token id" per line, ▁ as a space, in the
/// file's order (which id a token text maps back to depends on it).
pub fn nemo_vocab(text: &str) -> Result<Vec<(i64, String)>, String> {
    let mut out = Vec::new();
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() {
            continue;
        }
        let (token, id) = line
            .rsplit_once(' ')
            .ok_or_else(|| format!("bad vocab line {line:?}"))?;
        let id: i64 = id.parse().map_err(|_| format!("bad vocab line {line:?}"))?;
        out.push((id, token.replace('\u{2581}', " ")));
    }
    Ok(out)
}

fn nemo_text(vocab: &HashMap<i64, String>, ids: &[i64]) -> String {
    let text: String = ids.iter().filter_map(|i| vocab.get(i).map(String::as_str)).collect();
    text.trim_start_matches(' ').to_string()
}

pub struct Tdt {
    pub encoder: Box<dyn Net>,
    pub decoder_joint: Box<dyn Net>,
    pub vocab: HashMap<i64, String>,
    pub blank: i64,
    pub max_tokens_per_step: usize,
}

impl Tdt {
    pub fn new(
        encoder: Box<dyn Net>,
        decoder_joint: Box<dyn Net>,
        lines: Vec<(i64, String)>,
        config: &serde_json::Value,
    ) -> Result<Tdt, String> {
        let (vocab, _) = maps(&lines);
        let blank = lines
            .iter()
            .find(|(i, _)| vocab[i] == "<blk>")
            .map(|(i, _)| *i)
            .ok_or("the vocabulary has no <blk>")?;
        Ok(Tdt {
            encoder,
            decoder_joint,
            vocab,
            blank,
            max_tokens_per_step: config["max_tokens_per_step"].as_u64().unwrap_or(10) as usize,
        })
    }

    /// Features `[mels][frames]` with `len` real frames to text.
    pub fn recognize(&mut self, mels: usize, frames: usize, len: usize, features: Vec<f32>) -> Result<String, String> {
        let audio = Tensor::f32(&[1, mels as i64, frames as i64], features);
        let length = Tensor::i64(&[1], vec![len as i64]);
        let out = self.encoder.run(
            &[("audio_signal", &audio), ("length", &length)],
            &["outputs", "encoded_lengths"],
        )?;
        let (enc, lens) = (&out[0], out[1].ints()?);
        let (d, t_all) = (enc.shape[1] as usize, enc.shape[2] as usize);
        let enc = enc.floats()?;
        let t_len = lens[0].max(0) as usize;
        if t_len > t_all {
            return Err("the encoder reports more frames than it made".into());
        }
        let state_shape = |name: &str| -> Result<Vec<i64>, String> {
            let s = self.decoder_joint.input_shape(name).ok_or(format!("no input {name}"))?;
            Ok(vec![s[0], 1, s[2]])
        };
        let (s1, s2) = (state_shape("input_states_1")?, state_shape("input_states_2")?);
        let zeros = |s: &[i64]| Tensor::f32(s, vec![0.0; s.iter().product::<i64>() as usize]);
        let mut state = (zeros(&s1), zeros(&s2));
        let vocab_size = self.vocab.len();
        let mut tokens: Vec<i64> = Vec::new();
        let (mut t, mut emitted) = (0usize, 0usize);
        let mut frame = vec![0f32; d];
        while t < t_len {
            for (k, f) in frame.iter_mut().enumerate() {
                *f = enc[k * t_all + t];
            }
            let enc_t = Tensor::f32(&[1, d as i64, 1], frame.clone());
            let target = Tensor::i32(&[1, 1], vec![*tokens.last().unwrap_or(&self.blank) as i32]);
            let target_len = Tensor::i32(&[1], vec![1]);
            let out = self.decoder_joint.run(
                &[
                    ("encoder_outputs", &enc_t),
                    ("targets", &target),
                    ("target_length", &target_len),
                    ("input_states_1", &state.0),
                    ("input_states_2", &state.1),
                ],
                &["outputs", "output_states_1", "output_states_2"],
            )?;
            let mut out = out.into_iter();
            let (logits, st1, st2) = (out.next().unwrap(), out.next().unwrap(), out.next().unwrap());
            let logits = logits.floats()?;
            if logits.len() <= vocab_size {
                return Err("the joint network has no durations".into());
            }
            let token = argmax(&logits[..vocab_size]) as i64;
            let step = argmax(&logits[vocab_size..]);
            if token != self.blank {
                state = (st1, st2);
                tokens.push(token);
                emitted += 1;
            }
            if step > 0 {
                t += step;
                emitted = 0;
            } else if token == self.blank || emitted == self.max_tokens_per_step {
                t += 1;
                emitted = 0;
            }
        }
        Ok(nemo_text(&self.vocab, &tokens))
    }
}

pub struct Aed {
    pub encoder: Box<dyn Net>,
    pub decoder: Box<dyn Net>,
    pub vocab: HashMap<i64, String>,
    pub ids: HashMap<String, i64>,
    pub max_sequence_length: usize,
}

const AED_PROMPT: [&str; 10] = [
    " ",
    "<|startofcontext|>",
    "<|startoftranscript|>",
    "<|emo:undefined|>",
    "<|en|>",
    "<|en|>",
    "<|pnc|>",
    "<|noitn|>",
    "<|notimestamp|>",
    "<|nodiarize|>",
];

impl Aed {
    pub fn new(
        encoder: Box<dyn Net>,
        decoder: Box<dyn Net>,
        lines: Vec<(i64, String)>,
        config: &serde_json::Value,
    ) -> Result<Aed, String> {
        let (vocab, ids) = maps(&lines);
        for t in AED_PROMPT.iter().chain(&["<|endoftext|>"]) {
            if !ids.contains_key(*t) {
                return Err(format!("the vocabulary has no {t}"));
            }
        }
        Ok(Aed {
            encoder,
            decoder,
            vocab,
            ids,
            max_sequence_length: config["max_sequence_length"].as_u64().unwrap_or(1024) as usize,
        })
    }

    pub fn recognize(
        &mut self,
        mels: usize,
        frames: usize,
        len: usize,
        features: Vec<f32>,
        language: Option<&str>,
    ) -> Result<String, String> {
        let audio = Tensor::f32(&[1, mels as i64, frames as i64], features);
        let length = Tensor::i64(&[1], vec![len as i64]);
        let out = self.encoder.run(
            &[("audio_signal", &audio), ("length", &length)],
            &["encoder_embeddings", "encoder_mask"],
        )?;
        let (emb, mask) = (&out[0], &out[1]);
        let mut tokens: Vec<i64> = AED_PROMPT.iter().map(|t| self.ids[*t]).collect();
        if let Some(code) = language.filter(|c| !c.is_empty()) {
            let id = *self
                .ids
                .get(&format!("<|{code}|>"))
                .ok_or_else(|| format!("language {code} is not supported by the model"))?;
            tokens[4] = id;
            tokens[5] = id;
        }
        let eos = self.ids["<|endoftext|>"];
        let prefix = tokens.len();
        let s = self
            .decoder
            .input_shape("decoder_mems")
            .ok_or("no input decoder_mems")?;
        let mut mems = Tensor::f32(&[s[0], 1, 0, s[3]], vec![]);
        while tokens.len() < self.max_sequence_length {
            let input = if mems.shape[2] == 0 {
                Tensor::i64(&[1, tokens.len() as i64], tokens.clone())
            } else {
                Tensor::i64(&[1, 1], vec![*tokens.last().unwrap()])
            };
            let out = self.decoder.run(
                &[
                    ("input_ids", &input),
                    ("encoder_embeddings", emb),
                    ("encoder_mask", mask),
                    ("decoder_mems", &mems),
                ],
                &["logits", "decoder_hidden_states"],
            )?;
            let mut out = out.into_iter();
            let logits = out.next().unwrap();
            mems = out.next().unwrap();
            let v = *logits.shape.last().unwrap() as usize;
            let all = logits.floats()?;
            let next = argmax(&all[all.len() - v..]) as i64;
            if next == eos {
                break;
            }
            tokens.push(next);
        }
        let kept: Vec<i64> = tokens[prefix..]
            .iter()
            .copied()
            .filter(|i| self.vocab.get(i).is_some_and(|t| !t.starts_with("<|")))
            .collect();
        Ok(nemo_text(&self.vocab, &kept))
    }
}

/// GPT-2's byte to printable character table, reversed.
fn byte_decoder() -> HashMap<char, u8> {
    let mut bs: Vec<u32> = (u32::from('!')..=u32::from('~'))
        .chain(u32::from('¡')..=u32::from('¬'))
        .chain(u32::from('®')..=u32::from('ÿ'))
        .collect();
    let mut cs = bs.clone();
    let mut n = 0;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    bs.into_iter()
        .zip(cs)
        .map(|(b, c)| (char::from_u32(c).expect("char"), b as u8))
        .collect()
}

pub struct Whisper {
    pub encoder: Box<dyn Net>,
    pub decoder: Box<dyn Net>,
    pub vocab: HashMap<i64, String>,
    pub ids: HashMap<String, i64>,
    bytes: HashMap<char, u8>,
}

impl Whisper {
    /// `vocab.json` and `added_tokens.json`: token -> id.
    pub fn new(encoder: Box<dyn Net>, decoder: Box<dyn Net>, vocab: &str, added: &str) -> Result<Whisper, String> {
        let mut ids: HashMap<String, i64> = HashMap::new();
        for text in [vocab, added] {
            let v: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
            for (t, id) in v.as_object().ok_or("the vocabulary is not an object")? {
                ids.insert(t.clone(), id.as_i64().ok_or("bad token id")?);
            }
        }
        for t in [
            "<|startoftranscript|>",
            "<|endoftext|>",
            "<|transcribe|>",
            "<|notimestamps|>",
        ] {
            if !ids.contains_key(t) {
                return Err(format!("the vocabulary has no {t}"));
            }
        }
        let vocab = ids.iter().map(|(t, i)| (*i, t.clone())).collect();
        Ok(Whisper {
            encoder,
            decoder,
            vocab,
            ids,
            bytes: byte_decoder(),
        })
    }

    pub fn recognize(
        &mut self,
        mels: usize,
        frames: usize,
        features: Vec<f32>,
        language: Option<&str>,
    ) -> Result<String, String> {
        let input = Tensor::f32(&[1, mels as i64, frames as i64], features);
        let hidden = self
            .encoder
            .run(&[("input_features", &input)], &["last_hidden_state"])?
            .remove(0);
        let (bos, eos) = (self.ids["<|startoftranscript|>"], self.ids["<|endoftext|>"]);
        let mut prompt = vec![bos, eos, self.ids["<|transcribe|>"], self.ids["<|notimestamps|>"]];
        match language.filter(|c| !c.is_empty()) {
            Some(code) => {
                prompt[1] = *self
                    .ids
                    .get(&format!("<|{code}|>"))
                    .ok_or_else(|| format!("language {code} is not supported by the model"))?;
            }
            None => prompt[1] = self.decoding(&hidden, vec![bos], 3)?[1],
        }
        let tokens = self.decoding(&hidden, prompt, 448)?;
        let text: String = tokens
            .iter()
            .filter_map(|i| self.vocab.get(i))
            .filter(|t| !t.is_empty() && !t.starts_with("<|"))
            .map(String::as_str)
            .collect();
        let raw: Vec<u8> = text.chars().filter_map(|c| self.bytes.get(&c).copied()).collect();
        let s = String::from_utf8_lossy(&raw).to_string();
        Ok(s.strip_prefix(' ').unwrap_or(&s).to_string())
    }

    /// Greedy decoding with the merged decoder's cache, as WhisperHf does.
    fn decoding(&mut self, hidden: &Tensor, mut tokens: Vec<i64>, max_length: usize) -> Result<Vec<i64>, String> {
        let eos = self.ids["<|endoftext|>"];
        let names: Vec<String> = self
            .decoder
            .input_names()
            .into_iter()
            .filter(|n| n.starts_with("past_key_values."))
            .collect();
        let mut state: Vec<Tensor> = names
            .iter()
            .map(|n| {
                let s = self.decoder.input_shape(n).unwrap_or_default();
                Tensor::f32(
                    &[0, s.get(1).copied().unwrap_or(0), 0, s.get(3).copied().unwrap_or(0)],
                    vec![],
                )
            })
            .collect();
        let outputs: Vec<String> = std::iter::once("logits".to_string())
            .chain(names.iter().map(|n| n.replacen("past_key_values.", "present.", 1)))
            .collect();
        let outputs: Vec<&str> = outputs.iter().map(String::as_str).collect();
        for _ in tokens.len()..max_length {
            let use_cache = state.iter().any(|s| s.shape[0] != 0);
            let ids = if use_cache {
                Tensor::i64(&[1, 1], vec![*tokens.last().unwrap()])
            } else {
                Tensor::i64(&[1, tokens.len() as i64], tokens.clone())
            };
            let branch = Tensor {
                shape: vec![1],
                data: Data::Bool(vec![use_cache]),
            };
            let mut inputs: Vec<(&str, &Tensor)> = vec![("input_ids", &ids), ("encoder_hidden_states", hidden)];
            if !names.is_empty() {
                inputs.push(("use_cache_branch", &branch));
                inputs.extend(names.iter().map(String::as_str).zip(state.iter()));
            }
            let mut out = self.decoder.run(&inputs, &outputs)?.into_iter();
            let logits = out.next().unwrap();
            let v = *logits.shape.last().unwrap() as usize;
            let all = logits.floats()?;
            let mut next = argmax(&all[all.len() - v..]) as i64;
            if *tokens.last().unwrap() == eos {
                next = eos;
            }
            state = state
                .into_iter()
                .zip(out)
                .map(|(prev, new)| {
                    if new.shape.first().copied().unwrap_or(0) != 0 {
                        new
                    } else {
                        prev
                    }
                })
                .collect();
            tokens.push(next);
            if next == eos {
                break;
            }
        }
        Ok(tokens)
    }
}
