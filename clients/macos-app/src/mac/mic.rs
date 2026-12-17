//! The microphone for push to talk: an AVAudioEngine input tap whose
//! buffers go through [`voice::Talk`] on the audio thread, out as 40 ms
//! PCM16 24 kHz chunks to the app's audio channel.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2_avf_audio::{
    AVAudioApplication, AVAudioApplicationRecordPermission, AVAudioEngine, AVAudioPCMBuffer, AVAudioTime,
};

use crate::voice::Talk;

/// The input level for the overlay, as f32 bits.
pub type Level = Arc<AtomicU32>;

pub fn level_of(l: &Level) -> f32 {
    f32::from_bits(l.load(Ordering::Relaxed))
}

pub struct Mic {
    engine: Retained<AVAudioEngine>,
    talk: Arc<Mutex<Talk>>,
    sink: Sender<Vec<u8>>,
    level: Level,
}

/// Start recording. Err when there is no input device or it does not start.
pub fn start(sink: Sender<Vec<u8>>, level: Level) -> Result<Mic, String> {
    // SAFETY: plain AVAudioEngine calls on a fresh engine.
    let engine = unsafe { AVAudioEngine::new() };
    let input = unsafe { engine.inputNode() };
    let format = unsafe { input.outputFormatForBus(0) };
    let (rate, channels) = unsafe { (format.sampleRate(), format.channelCount()) };
    if rate <= 0.0 || channels == 0 {
        return Err("no microphone input".into());
    }
    let talk = Arc::new(Mutex::new(Talk::new(rate)));
    let (t, s, l) = (talk.clone(), sink.clone(), level.clone());
    let tap = RcBlock::new(move |buf: NonNull<AVAudioPCMBuffer>, _when: NonNull<AVAudioTime>| {
        // SAFETY: AVAudioEngine hands the tap a valid buffer for the call.
        let buf = unsafe { buf.as_ref() };
        let (frames, stride, data) = unsafe { (buf.frameLength() as usize, buf.stride(), buf.floatChannelData()) };
        if frames == 0 || data.is_null() {
            return;
        }
        // SAFETY: floatChannelData has one pointer per channel; the first
        // channel holds `frames` samples `stride` apart.
        let first = unsafe { (*data).as_ptr() };
        let samples: Vec<f32> = (0..frames).map(|i| unsafe { *first.add(i * stride.max(1)) }).collect();
        if let Ok(mut talk) = t.lock() {
            for chunk in talk.feed(&samples) {
                let _ = s.send(chunk);
            }
            l.store(talk.level.to_bits(), Ordering::Relaxed);
        }
    });
    // SAFETY: the format is the node's own output format; AVFoundation copies the block.
    unsafe {
        input.installTapOnBus_bufferSize_format_block(0, 2048, Some(&format), RcBlock::as_ptr(&tap));
        engine.prepare();
    }
    if let Err(e) = unsafe { engine.startAndReturnError() } {
        unsafe { input.removeTapOnBus(0) };
        return Err(e.localizedDescription().to_string());
    }
    Ok(Mic {
        engine,
        talk,
        sink,
        level,
    })
}

impl Mic {
    /// Stop recording and send what is left (shorter than a chunk).
    pub fn stop(self) {
        // SAFETY: removing our own tap and stopping our own engine.
        unsafe {
            self.engine.inputNode().removeTapOnBus(0);
            self.engine.stop();
        }
        if let Ok(mut talk) = self.talk.lock()
            && let Some(rest) = talk.finish()
        {
            let _ = self.sink.send(rest);
        }
        self.level.store(0f32.to_bits(), Ordering::Relaxed);
    }
}

fn permission() -> AVAudioApplicationRecordPermission {
    // SAFETY: the shared instance and a read-only property.
    unsafe { AVAudioApplication::sharedInstance().recordPermission() }
}

pub fn granted() -> bool {
    permission() == AVAudioApplicationRecordPermission::Granted
}

/// Ask macOS for microphone access when it never asked. Returns false when
/// the user already answered (then only System Settings changes it).
pub fn request() -> bool {
    if permission() != AVAudioApplicationRecordPermission::Undetermined {
        return false;
    }
    // The answer is read again by the shell's timer; nothing to do here (the
    // block may run on another thread).
    let done = RcBlock::new(|_granted: Bool| {});
    // SAFETY: a class method taking a completion block, which it copies.
    unsafe { AVAudioApplication::requestRecordPermissionWithCompletionHandler(&done) };
    true
}
