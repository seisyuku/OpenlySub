use base64::Engine as _;
use openlysub_core::endpoint::RATE;
use openlysub_core::session::{Asr, Transcript, WordTimes};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

pub(crate) const HAAS: &str = "haas-ja-v1.0";
pub(crate) const WHISPER: &str = "whisper-large-v3-turbo";
pub(crate) const WHISPER_Q8: &str = "whisper-large-v3-turbo-q8_0";
pub(crate) const HAAS_F16: &str = "haas-ja-v1.0-f16";
pub(crate) const SUPPORTED_ASR: [&str; 4] = [WHISPER, WHISPER_Q8, HAAS_F16, HAAS];

pub(crate) struct Speech {
    model: PathBuf,
    gpu: bool,
    threads: usize,
    worker: Option<Worker>,
}

impl Speech {
    pub(crate) fn load(model: &Path, gpu: bool, threads: usize) -> Result<Self, String> {
        let mut speech = Self { model: model.into(), gpu, threads, worker: None };
        speech.worker()?;
        Ok(speech)
    }

    fn worker(&mut self) -> Result<&mut Worker, String> {
        if self.worker.is_none() {
            let app = std::env::current_exe().map_err(|e| e.to_string())?;
            let runtime = app.with_file_name("speech-runtime").join(format!("speech{}", std::env::consts::EXE_SUFFIX));
            let device = if self.gpu {
                gpu_device(&runtime).unwrap_or_else(|| "gpu".into())
            } else {
                "cpu".into()
            };
            self.worker = Some(Worker::start(&runtime, &self.model, &device, self.threads)?);
        }
        Ok(self.worker.as_mut().unwrap())
    }
}

impl Asr for Speech {
    fn transcribe(&mut self, pcm: &[f32], _lang: Option<&str>, _prompt: &str) -> Result<Transcript, String> {
        if pcm.is_empty() {
            return Ok(Transcript { text: String::new(), lang: "ja".into(), word_ends: vec![], word_starts: vec![] });
        }
        let request = json!({
            "type": "transcribe",
            "id": "asr",
            "sample_rate": RATE,
            "language": "ja",
            "timestamps": true,
        });
        let audio: Vec<u8> = pcm.iter().flat_map(|&sample| {
            ((sample.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()
        }).collect();
        let result = self.worker()?.transcribe(audio, request);
        let reply = match result {
            Ok(reply) => reply,
            Err(error) => {
                self.worker = None;
                return Err(error);
            }
        };
        let text = reply["text"].as_str().ok_or("speech.cpp response has no transcript")?.to_string();
        let lang = reply["languages"].get(0).and_then(Value::as_str).unwrap_or("ja");
        let lang = lang.split('-').next().unwrap_or("ja").to_owned();
        let (word_starts, word_ends) = token_times(&text, &reply["tokens"], pcm.len());
        Ok(Transcript { text, lang, word_ends, word_starts })
    }
}

// Reuse native timestamps only when tokens reconstruct the transcript exactly.
fn token_times(text: &str, tokens: &Value, samples: usize) -> (WordTimes, WordTimes) {
    let Some(tokens) = tokens.as_array() else { return (vec![], vec![]) };
    let mut offset = 0;
    let (mut starts, mut ends) = (vec![], vec![]);
    let sample = |t: &Value| t.as_f64().filter(|t| *t >= 0.0).map(|t| ((t * RATE as f64).round() as usize).min(samples));
    for token in tokens {
        let Some(piece) = token["text"].as_str() else { return (vec![], vec![]) };
        if !text[offset..].starts_with(piece) {
            return (vec![], vec![]);
        }
        if !piece.is_empty() {
            if let Some(start) = sample(&token["start"]) {
                starts.push((offset, start));
            }
            if let Some(end) = sample(&token["end"]) {
                ends.push((offset + piece.len(), end));
            }
        }
        offset += piece.len();
    }
    if offset == text.len() { (starts, ends) } else { (vec![], vec![]) }
}

fn runtime_command(runtime: &Path) -> Command {
    let mut command = Command::new(runtime);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

// Use speech.cpp's own device names. Its Vulkan enumeration can differ from Whisper's.
fn preferred_gpu(devices: &Value) -> Option<&Value> {
    devices["devices"].as_array()?.iter()
        .filter(|d| d["kind"] == "gpu" && d["name"].as_str().is_some_and(|name| !name.is_empty()))
        .max_by_key(|d| d["memory_total"].as_u64().unwrap_or(0))
}

fn gpu_device(runtime: &Path) -> Option<String> {
    let output = runtime_command(runtime).args(["devices", "--json"]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let devices: Value = serde_json::from_slice(&output.stdout).ok()?;
    let device = preferred_gpu(&devices)?;
    let name = device["name"].as_str()?;
    log::info!("Haas-ja device {name}: {}", device["description"]);
    Some(name.to_owned())
}

struct Worker {
    child: Child,
    input: Sender<(Vec<u8>, Value)>,
    output: Receiver<Result<Value, String>>,
}

impl Worker {
    fn start(runtime: &Path, model: &Path, device: &str, threads: usize) -> Result<Self, String> {
        let mut command = runtime_command(runtime);
        command.arg("worker").arg(model)
            .args(["--device", device, "--threads", &threads.min(8).to_string(), "--no-warmup"])
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| format!("Cannot launch speech.cpp at {}: {e}", runtime.display()))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (input, requests) = mpsc::channel::<(Vec<u8>, Value)>();
        let (responses, output) = mpsc::channel();
        std::thread::spawn(move || {
            let mut stdin = BufWriter::new(stdin);
            for (audio, request) in requests {
                let result = (|| -> std::io::Result<()> {
                    for (seq, pcm) in audio.chunks(24_000).enumerate() {
                        let pcm = base64::engine::general_purpose::STANDARD.encode(pcm);
                        writeln!(stdin, "{}", json!({"type":"chunk","id":"asr","seq":seq,"pcm":pcm}))?;
                    }
                    writeln!(stdin, "{request}")?;
                    stdin.flush()
                })();
                if let Err(e) = result {
                    log::error!("speech.cpp input: {e}");
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let response = line.map_err(|e| e.to_string())
                    .and_then(|line| serde_json::from_str(&line).map_err(|e| e.to_string()));
                if responses.send(response).is_err() {
                    return;
                }
            }
        });
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                log::info!(target: "speech.cpp", "{line}");
            }
        });
        let worker = Self { child, input, output };
        let ready = worker.receive(Duration::from_secs(90))?;
        if ready["type"] != "ready" || ready["protocol"] != 4 {
            return Err(protocol_error(&ready));
        }
        log::info!("speech.cpp model loaded on {}", ready["model"]["device"]);
        Ok(worker)
    }

    fn receive(&self, timeout: Duration) -> Result<Value, String> {
        self.output.recv_timeout(timeout).map_err(|e| format!("speech.cpp: {e}"))?
    }

    fn transcribe(&self, audio: Vec<u8>, request: Value) -> Result<Value, String> {
        self.input.send((audio, request)).map_err(|_| "speech.cpp input closed".to_string())?;
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let remaining = deadline.checked_duration_since(Instant::now()).ok_or("speech.cpp timeout")?;
            let reply = self.receive(remaining)?;
            if reply["id"] != "asr" {
                return Err(protocol_error(&reply));
            }
            match reply["type"].as_str() {
                Some("end") if reply["text"].is_string() => return Ok(reply),
                Some("progress") => continue,
                _ => return Err(protocol_error(&reply)),
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn protocol_error(message: &Value) -> String {
    format!("speech.cpp: {}", message["error"]["message"].as_str().or_else(|| message["type"].as_str()).unwrap_or("invalid protocol response"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn haas_prefers_discrete_gpu_even_when_integrated_memory_is_larger() {
        let devices = json!({"devices": [
            {"kind":"igpu","name":"Vulkan0","memory_total":17000},
            {"kind":"gpu","name":"Vulkan1","memory_total":12000},
            {"kind":"gpu","name":"Vulkan2","memory_total":8000},
            {"kind":"cpu","name":"CPU","memory_total":32000}
        ]});
        assert_eq!(preferred_gpu(&devices).unwrap()["name"], "Vulkan1");
        assert!(preferred_gpu(&json!({"devices":[{"kind":"igpu","name":"Vulkan0"}]})).is_none());
        assert!(preferred_gpu(&json!({"devices":[{"kind":"gpu"}]})).is_none());
    }

    #[test]
    fn native_timestamps_use_utf8_offsets_only_for_matching_tokens() {
        let tokens = json!([{"text":"台","end":0.10},{"text":"灣","end":0.20}]);
        assert_eq!(token_times("台灣", &tokens, RATE).1, [(3,1600), (6,3200)]);
        assert!(token_times("台湾", &tokens, RATE).1.is_empty());
    }
}

#[cfg(test)]
impl Speech {
    pub(crate) fn simulate_exit(&mut self) {
        let child = &mut self.worker.as_mut().unwrap().child;
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
