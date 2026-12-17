//! onnx-asr's decoding loops, ported in local/decode.rs, against scripted
//! networks: what each step feeds the network and what text comes out.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rustfall_voice::local::decode::{Aed, Tdt, Whisper, nemo_vocab};
use rustfall_voice::local::net::{Data, Net, Tensor};
use serde_json::json;

type Step = Box<dyn FnMut(&HashMap<String, Tensor>) -> Vec<Tensor> + Send>;
/// Every run's inputs, by name.
type Seen = Arc<Mutex<Vec<HashMap<String, Tensor>>>>;

/// A network that answers each run with `step` and records the inputs.
struct Script {
    shapes: Vec<(String, Vec<i64>)>,
    step: Step,
    seen: Seen,
}

impl Net for Script {
    fn input_shape(&self, name: &str) -> Option<Vec<i64>> {
        self.shapes.iter().find(|(n, _)| n == name).map(|(_, s)| s.clone())
    }
    fn input_names(&self) -> Vec<String> {
        self.shapes.iter().map(|(n, _)| n.clone()).collect()
    }
    fn run(&mut self, inputs: &[(&str, &Tensor)], _outputs: &[&str]) -> Result<Vec<Tensor>, String> {
        let map: HashMap<String, Tensor> = inputs.iter().map(|(n, t)| (n.to_string(), (*t).clone())).collect();
        self.seen.lock().unwrap().push(map.clone());
        Ok((self.step)(&map))
    }
}

fn script(shapes: &[(&str, &[i64])], step: Step) -> (Box<dyn Net>, Seen) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    (
        Box::new(Script {
            shapes: shapes.iter().map(|(n, s)| (n.to_string(), s.to_vec())).collect(),
            step,
            seen: seen.clone(),
        }),
        seen,
    )
}

fn one_hot(n: usize, i: usize) -> Vec<f32> {
    (0..n).map(|k| if k == i { 1.0 } else { 0.0 }).collect()
}

#[test]
fn tdt_follows_tokens_and_durations() {
    // D = 2 features per frame, 3 frames; frame t is [t, 10 + t].
    let (encoder, _) = script(
        &[],
        Box::new(|_| {
            vec![
                Tensor::f32(&[1, 2, 3], vec![0.0, 1.0, 2.0, 10.0, 11.0, 12.0]),
                Tensor::i64(&[1], vec![3]),
            ]
        }),
    );
    // (token, duration) per step: "he" stay, "llo" +1, blank +0 -> +1, "llo" +2.
    let mut plan = vec![(0, 0), (1, 1), (2, 0), (1, 2)].into_iter();
    let mut n = 0.0;
    let (joint, seen) = script(
        &[("input_states_1", &[2, -1, 3]), ("input_states_2", &[2, -1, 3])],
        Box::new(move |_| {
            let (tok, dur) = plan.next().expect("no more steps");
            n += 1.0;
            let mut out = one_hot(3, tok);
            out.extend(one_hot(5, dur));
            vec![
                Tensor::f32(&[1, 1, 1, 8], out),
                Tensor::f32(&[2, 1, 3], vec![n; 6]),
                Tensor::f32(&[2, 1, 3], vec![-n; 6]),
            ]
        }),
    );
    let vocab = nemo_vocab("\u{2581}he 0\nllo 1\n<blk> 2\n").unwrap();
    let mut tdt = Tdt::new(encoder, joint, vocab, &json!({})).unwrap();
    assert_eq!(tdt.recognize(4, 24, 23, vec![0.0; 96]).unwrap(), "hellollo");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4);
    let frames: Vec<Vec<f32>> = seen
        .iter()
        .map(|s| s["encoder_outputs"].floats().unwrap().to_vec())
        .collect();
    assert_eq!(
        frames,
        [vec![0.0, 10.0], vec![0.0, 10.0], vec![1.0, 11.0], vec![2.0, 12.0]]
    );
    assert_eq!(seen[0]["encoder_outputs"].shape, [1, 2, 1]);
    let targets: Vec<Data> = seen.iter().map(|s| s["targets"].data.clone()).collect();
    // The blank starts; then the last emitted token.
    assert_eq!(
        targets,
        [
            Data::I32(vec![2]),
            Data::I32(vec![0]),
            Data::I32(vec![1]),
            Data::I32(vec![1])
        ]
    );
    // The state moves on only when a token is emitted (steps 1 and 2).
    let states: Vec<f32> = seen.iter().map(|s| s["input_states_1"].floats().unwrap()[0]).collect();
    assert_eq!(states, [0.0, 1.0, 2.0, 2.0]);
    assert_eq!(seen[0]["input_states_1"].shape, [2, 1, 3]);
}

#[test]
fn aed_prompts_with_the_language_and_feeds_back_one_token() {
    let (encoder, enc_seen) = script(
        &[],
        Box::new(|_| vec![Tensor::f32(&[1, 2, 4], vec![0.5; 8]), Tensor::i64(&[1, 2], vec![1, 1])]),
    );
    let lines = [
        " ",
        "<|startofcontext|>",
        "<|startoftranscript|>",
        "<|emo:undefined|>",
        "<|en|>",
        "<|fr|>",
        "<|pnc|>",
        "<|noitn|>",
        "<|notimestamp|>",
        "<|nodiarize|>",
        "<|endoftext|>",
        "\u{2581}bon",
        "jour",
        "<|x|>",
    ];
    let vocab_text: String = lines.iter().enumerate().map(|(i, t)| format!("{t} {i}\n")).collect();
    let mut plan = vec![11, 13, 12, 10].into_iter();
    let (decoder, seen) = script(
        &[("decoder_mems", &[2, -1, -1, 3])],
        Box::new(move |inputs| {
            let mems = &inputs["decoder_mems"];
            let len = mems.shape[2] + inputs["input_ids"].shape[1];
            vec![
                Tensor::f32(&[1, 1, 14], one_hot(14, plan.next().unwrap())),
                Tensor::f32(&[2, 1, len, 3], vec![0.0; (6 * len) as usize]),
            ]
        }),
    );
    let mut aed = Aed::new(encoder, decoder, nemo_vocab(&vocab_text).unwrap(), &json!({})).unwrap();
    let text = aed.recognize(2, 10, 9, vec![0.0; 20], Some("fr")).unwrap();
    assert_eq!(text, "bonjour");
    assert_eq!(enc_seen.lock().unwrap()[0]["length"].data, Data::I64(vec![9]));
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0]["input_ids"].data, Data::I64(vec![0, 1, 2, 3, 5, 5, 6, 7, 8, 9]));
    assert_eq!(seen[0]["decoder_mems"].shape, [2, 1, 0, 3]);
    assert_eq!(seen[1]["input_ids"].data, Data::I64(vec![11]));
    assert_eq!(seen[1]["decoder_mems"].shape, [2, 1, 10, 3]);
    assert_eq!(seen[3]["input_ids"].data, Data::I64(vec![12]));
    assert_eq!(seen.len(), 4);
    assert!(aed.recognize(2, 10, 9, vec![0.0; 20], Some("xx")).is_err());
}

#[test]
fn whisper_detects_the_language_and_keeps_the_encoder_cache() {
    let (encoder, _) = script(
        &[],
        Box::new(|inputs| {
            assert_eq!(inputs["input_features"].shape, [1, 2, 3]);
            vec![Tensor::f32(&[1, 2, 4], vec![0.25; 8])]
        }),
    );
    // "Ġ" is a space and "Ã©" is é in GPT-2's byte alphabet.
    let vocab = json!({"\u{120}caf": 0, "\u{c3}\u{a9}": 1, "!": 2}).to_string();
    let added = json!({
        "<|endoftext|>": 3, "<|startoftranscript|>": 4, "<|fr|>": 5, "<|transcribe|>": 6,
        "<|notimestamps|>": 7, "<|en|>": 8
    })
    .to_string();
    // Detection (two steps at most; the second token is the language): bos
    // -> fr, !. Then: caf, é, !, eos.
    let mut plan = vec![5, 2, 0, 1, 2, 3].into_iter();
    let (decoder, seen) = script(
        &[
            ("input_ids", &[-1, -1]),
            ("encoder_hidden_states", &[-1, -1, 4]),
            ("past_key_values.0.decoder.key", &[-1, 2, -1, 4]),
            ("past_key_values.0.encoder.key", &[-1, 2, -1, 4]),
            ("use_cache_branch", &[1]),
        ],
        Box::new(move |inputs| {
            let cache = inputs["use_cache_branch"].data == Data::Bool(vec![true]);
            let past = inputs["past_key_values.0.decoder.key"].shape[2];
            let n = inputs["input_ids"].shape[1];
            vec![
                Tensor::f32(
                    &[1, n, 9],
                    [vec![0.0; (9 * (n - 1)) as usize], one_hot(9, plan.next().unwrap())].concat(),
                ),
                Tensor::f32(&[1, 2, past + n, 4], vec![0.0; (8 * (past + n)) as usize]),
                // The encoder cache comes back only on the first step.
                if cache {
                    Tensor::f32(&[0, 2, 0, 4], vec![])
                } else {
                    Tensor::f32(&[1, 2, 2, 4], vec![1.0; 16])
                },
            ]
        }),
    );
    let mut w = Whisper::new(encoder, decoder, &vocab, &added).unwrap();
    assert_eq!(w.recognize(2, 3, vec![0.0; 6], None).unwrap(), "café!");
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0]["input_ids"].data, Data::I64(vec![4]));
    assert_eq!(seen[0]["past_key_values.0.encoder.key"].shape, [0, 2, 0, 4]);
    assert_eq!(seen[2]["input_ids"].data, Data::I64(vec![4, 5, 6, 7]));
    assert_eq!(seen[3]["input_ids"].data, Data::I64(vec![0]));
    assert_eq!(seen[3]["use_cache_branch"].data, Data::Bool(vec![true]));
    // The first step's encoder cache is kept although later steps return none.
    assert_eq!(seen[4]["past_key_values.0.encoder.key"].shape, [1, 2, 2, 4]);
    assert_eq!(seen[4]["past_key_values.0.decoder.key"].shape, [1, 2, 5, 4]);
    assert_eq!(seen.len(), 6);
}
