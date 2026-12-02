//! Soundboard: sounds are copied into %APPDATA%\ChudMic\sounds and listed in
//! sounds\index.txt ("id|name|file" per line). Each sound is decoded once to
//! 48 kHz mono and played into the ChudMic mic (and optionally the speakers).
//! Playing a sound stops the one that was playing before.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::audio::AudioShared;
use crate::proto::SAMPLE_RATE;

/// Longest clip we keep (longer files are cut).
const MAX_SECONDS: usize = 120;

pub struct Sound {
    pub id: u32,
    pub name: String,
    file: String,
    clip: Arc<Vec<f32>>,
}

pub struct Board {
    sounds: Mutex<Vec<Sound>>,
    /// Bumped on every change so the phone knows to re-fetch the list.
    version: AtomicU16,
    /// Also play sounds on the PC's speakers.
    pub hear: AtomicBool,
    /// [virtual mic, speakers monitor]
    outputs: [Arc<AudioShared>; 2],
}

pub fn sounds_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ChudMic").join("sounds")
}

impl Board {
    /// Load the saved sounds (files that fail to decode are skipped).
    pub fn load(outputs: [Arc<AudioShared>; 2], hear: bool) -> Arc<Board> {
        let dir = sounds_dir();
        let mut sounds = Vec::new();
        if let Ok(text) = std::fs::read_to_string(dir.join("index.txt")) {
            for line in text.lines() {
                let mut it = line.splitn(3, '|');
                let (Some(id), Some(name), Some(file)) = (it.next(), it.next(), it.next()) else {
                    continue;
                };
                let Ok(id) = id.parse() else { continue };
                if let Ok(clip) = decode_file(&dir.join(file)) {
                    sounds.push(Sound {
                        id,
                        name: name.to_string(),
                        file: file.to_string(),
                        clip: Arc::new(clip),
                    });
                }
            }
        }
        Arc::new(Board {
            sounds: Mutex::new(sounds),
            version: AtomicU16::new(1),
            hear: AtomicBool::new(hear),
            outputs,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Sound>> {
        self.sounds.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn version(&self) -> u16 {
        self.version.load(Ordering::Relaxed)
    }

    /// (id, name) of every sound, in display order.
    pub fn list(&self) -> Vec<(u32, String)> {
        self.lock().iter().map(|s| (s.id, s.name.clone())).collect()
    }

    fn changed(&self, sounds: &[Sound]) {
        self.version.fetch_add(1, Ordering::Relaxed);
        let index: String = sounds
            .iter()
            .map(|s| format!("{}|{}|{}\n", s.id, s.name, s.file))
            .collect();
        let dir = sounds_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("index.txt"), index);
    }

    /// Decode `path`, copy it into the sounds folder and add it to the board.
    /// Slow for long files: call from a background thread.
    pub fn add(&self, path: &Path) -> Result<(), String> {
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "sound".into());
        let clip = decode_file(path).map_err(|e| format!("{file_name}: {e}"))?;
        let dir = sounds_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

        let mut sounds = self.lock();
        let id = sounds.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let stored = format!("{id}_{}", file_name.replace('|', "_"));
        std::fs::copy(path, dir.join(&stored)).map_err(|e| format!("{file_name}: {e}"))?;
        let name = path
            .file_stem()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(file_name);
        sounds.push(Sound {
            id,
            name: clean_name(&name),
            file: stored,
            clip: Arc::new(clip),
        });
        self.changed(&sounds);
        Ok(())
    }

    pub fn remove(&self, id: u32) {
        let mut sounds = self.lock();
        if let Some(i) = sounds.iter().position(|s| s.id == id) {
            let s = sounds.remove(i);
            let _ = std::fs::remove_file(sounds_dir().join(&s.file));
            self.changed(&sounds);
        }
    }

    pub fn rename(&self, id: u32, name: &str) {
        let name = clean_name(name);
        if name.is_empty() {
            return;
        }
        let mut sounds = self.lock();
        if let Some(s) = sounds.iter_mut().find(|s| s.id == id) {
            s.name = name;
            self.changed(&sounds);
        }
    }

    /// Play a sound (stops the previous one). Unknown ids are ignored.
    pub fn play(&self, id: u32) {
        let clip = self
            .lock()
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.clip.clone());
        let Some(clip) = clip else { return };
        self.outputs[0].play_sfx(clip.clone());
        if self.hear.load(Ordering::Relaxed) {
            self.outputs[1].play_sfx(clip);
        } else {
            self.outputs[1].stop_sfx();
        }
    }

    pub fn stop(&self) {
        for o in &self.outputs {
            o.stop_sfx();
        }
    }

    pub fn playing(&self) -> bool {
        self.outputs[0].sfx_playing()
    }

    /// The list as sent to the phone: version, then "id\tname\n" lines.
    pub fn wire_list(&self) -> Vec<u8> {
        let mut out = self.version().to_le_bytes().to_vec();
        for (id, name) in self.list() {
            out.extend_from_slice(format!("{id}\t{name}\n").as_bytes());
            if out.len() > 1300 {
                break; // keep it within one UDP packet
            }
        }
        out
    }
}

/// Names are shown in a grid: one line, no separators used by the file format.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !matches!(c, '|' | '\t' | '\n' | '\r'))
        .take(40)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Decode any common audio file to 48 kHz mono f32.
pub fn decode_file(path: &Path) -> Result<Vec<f32>, String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let probed = symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .map_err(|_| "not a supported audio file".to_string())?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .ok_or_else(|| "no audio in this file".to_string())?;
    let track_id = track.id;
    let mut rate = track.codec_params.sample_rate.unwrap_or(SAMPLE_RATE);
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .map_err(|_| "this audio format isn't supported".to_string())?;

    let mut mono: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(Error::IoError(_)) | Err(Error::ResetRequired) => break, // end of file
            Err(e) => return Err(e.to_string()),
        };
        if packet.track_id() != track_id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(Error::DecodeError(_)) => continue, // skip a corrupt frame
            Err(e) => return Err(e.to_string()),
        };
        let spec = *decoded.spec();
        rate = spec.rate;
        let channels = spec.channels.count().max(1);
        let mut buf = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buf.copy_interleaved_ref(decoded);
        for frame in buf.samples().chunks(channels) {
            mono.push(frame.iter().sum::<f32>() / channels as f32);
        }
        if mono.len() > rate as usize * MAX_SECONDS {
            break;
        }
    }
    if mono.is_empty() {
        return Err("the file has no sound".into());
    }
    Ok(resample(&mono, rate, SAMPLE_RATE))
}

fn resample(input: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || from == 0 {
        return input.to_vec();
    }
    let step = from as f64 / to as f64;
    let out_len = ((input.len() as f64) / step) as usize;
    (0..out_len)
        .map(|i| {
            let pos = i as f64 * step;
            let j = pos as usize;
            let t = (pos - j as f64) as f32;
            let a = input[j.min(input.len() - 1)];
            let b = input[(j + 1).min(input.len() - 1)];
            a + (b - a) * t
        })
        .collect()
}
