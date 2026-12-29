//! マイクなどの音声入力と、音のスレッドへの受け渡し。

use crate::Result;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, HostId, SampleRate, StreamConfig};
use rtrb::{Consumer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::Duration;

/// マイクから一度に受け取りたいサンプル数。
const BLOCK: usize = 256;
/// 溜めておける最大サンプル数。
const CAPACITY: usize = 16384;
const OPEN_TIMEOUT: Duration = Duration::from_secs(3);
/// マイクが抜けていないかを調べる間隔。
const WATCH_INTERVAL: Duration = Duration::from_millis(200);

/// 選べる音声入力。
pub struct Input {
    device: cpal::Device,
    pub id: String,
    pub name: String,
}

/// 使える音声入力の一覧。普段使いの入力が先頭。
pub fn list() -> Vec<Input> {
    // PulseAudio (PipeWireも同じ窓口を持つ) なら、サウンド設定と同じ名前で選べる
    let inputs = list_from(HostId::PulseAudio).or_else(|_| list_from(HostId::Alsa));
    inputs.unwrap_or_else(|e| {
        eprintln!("注意: 音声入力を調べられません: {e}");
        Vec::new()
    })
}

fn list_from(host: HostId) -> Result<Vec<Input>> {
    let host = cpal::host_from_id(host)?;
    let default = host.default_input_device();
    let devices: Vec<_> = if host.id() == HostId::Alsa {
        // ALSAの一覧には使えない項目が大量に混ざるので、既定のものだけにする
        default.iter().cloned().collect()
    } else {
        host.input_devices()?.collect()
    };
    let default_id = default.and_then(|d| d.id().ok());
    let mut inputs = Vec::new();
    for device in devices {
        let id = device.id()?;
        // 「.monitor」はスピーカーに出ている音そのもので、つなぐと音が回り続ける
        if id.id().ends_with(".monitor") {
            continue;
        }
        let input = Input {
            id: id.id().to_string(),
            name: device.to_string(),
            device,
        };
        if Some(&id) == default_id.as_ref() {
            inputs.insert(0, input);
        } else {
            inputs.push(input);
        }
    }
    Ok(inputs)
}

/// 開いているマイク。捨てると閉じる。
pub struct Mic {
    _stream: cpal::Stream,
    pub id: String,
    pub name: String,
    lost: Arc<AtomicBool>,
}

impl Mic {
    pub fn open(input: &Input, sample_rate: SampleRate) -> Result<(Self, Reader)> {
        let (mut samples, queue) = RingBuffer::new(CAPACITY);
        let lost = Arc::new(AtomicBool::new(false));
        let config = StreamConfig {
            channels: 1,
            sample_rate,
            buffer_size: BufferSize::Fixed(BLOCK as u32),
        };
        let device = input.device.clone();
        let (is_lost, on_lost) = (lost.clone(), lost.clone());
        let (done, opened) = mpsc::channel();
        // 応答しないデバイスで本体まで止まらないよう、別のスレッドで開く
        std::thread::spawn(move || {
            let stream = device
                .build_input_stream(
                    config,
                    move |data: &[f32], _: &_| {
                        if is_lost.load(Relaxed) {
                            return;
                        }
                        for &sample in data {
                            // 音のスレッドが止まっていて満杯なら捨てる
                            let _ = samples.push(sample);
                        }
                    },
                    move |e: cpal::Error| {
                        // 取りこぼしなど、続けられるものは無視する
                        if matches!(
                            e.kind(),
                            cpal::ErrorKind::DeviceNotAvailable
                                | cpal::ErrorKind::StreamInvalidated
                        ) && !on_lost.swap(true, Relaxed)
                        {
                            eprintln!("マイク: {e}");
                        }
                    },
                    Some(OPEN_TIMEOUT),
                )
                .and_then(|stream| stream.play().map(|()| stream));
            let _ = done.send(stream);
        });
        let stream = opened
            .recv_timeout(OPEN_TIMEOUT)
            .map_err(|_| "マイクから応答がありません")??;
        let mic = Self {
            _stream: stream,
            id: input.id.clone(),
            name: input.name.clone(),
            lost,
        };
        watch(input, &mic.lost);
        Ok((mic, Reader::new(queue)))
    }

    /// 抜かれるなどして、使えなくなったか。
    pub fn is_lost(&self) -> bool {
        self.lost.load(Relaxed)
    }
}

/// マイクが一覧から消えたら `lost` を立てる。マイクが閉じられたら終わる。
///
/// PulseAudioは、使っているマイクが抜けると別の入力に勝手につなぎ替える。それがスピーカーの音を拾う入力だと
/// 音が回って大きくなるので、エラーを待たずに自分で調べる。
fn watch(input: &Input, lost: &Arc<AtomicBool>) {
    let Ok(id) = input.device.id() else { return };
    if id.host() != HostId::PulseAudio {
        return;
    }
    let lost = Arc::downgrade(lost);
    std::thread::spawn(move || {
        let Ok(host) = cpal::host_from_id(id.host()) else {
            return;
        };
        loop {
            std::thread::sleep(WATCH_INTERVAL);
            // ストリームも `lost` を持っているので、マイクが閉じられるまでは残っている
            let Some(lost) = lost.upgrade() else { return };
            if host.device_by_id(&id).is_none() {
                lost.store(true, Relaxed);
                return;
            }
        }
    });
}

/// 音のスレッドで、マイクの音を出力の速さに合わせて取り出す。
///
/// マイクと出力は別々の時計で動くので、同じ48000Hzでも少しずつずれる。
/// 溜まっている量が目標に近づくように、読む速さをわずかに変えて吸収する。
pub struct Reader {
    queue: Consumer<f32>,
    /// 溜めておきたい余裕。途切れるたびに増やす。
    margin: usize,
    /// 溜まっている量と目標の差を、ならしたもの。
    drift: f32,
    speed: f32,
    playing: bool,
    /// `previous` から `next` までのどこを読んでいるか (0〜1)。
    position: f32,
    previous: f32,
    next: f32,
}

/// 読む速さを変える最大の割合。0.5%は音程にして約9セント。
const MAX_BEND: f32 = 0.005;

impl Reader {
    fn new(queue: Consumer<f32>) -> Self {
        Self {
            queue,
            margin: BLOCK,
            drift: 0.0,
            speed: 1.0,
            playing: false,
            position: 0.0,
            previous: 0.0,
            next: 0.0,
        }
    }

    /// 出力デバイスから `frames` サンプルを求められるたびに、最初に1回呼ぶ。
    pub fn begin(&mut self, frames: usize) {
        // 届くのは `BLOCK` ごとなので、平均でその半分だけ多く溜まって見える
        let target = frames + BLOCK / 2 + self.margin;
        let level = self.queue.slots();
        if !self.playing {
            if level < target {
                return;
            }
            self.playing = true;
            self.drift = 0.0;
            self.skip(level - target);
        } else if level > 2 * target + 4 * BLOCK {
            // 一時停止などで溜まりすぎた分は、遅れになるので捨てる
            self.drift = 0.0;
            self.skip(level - target);
        }
        let difference = self.queue.slots() as f32 - target as f32;
        self.drift += (difference - self.drift) * 0.02;
        self.speed = 1.0 + (self.drift / target as f32 * 0.02).clamp(-MAX_BEND, MAX_BEND);
    }

    fn skip(&mut self, count: usize) {
        if let Ok(chunk) = self.queue.read_chunk(count) {
            chunk.commit_all();
        }
    }

    /// `out` を音で埋め、最大音量を返す。
    pub fn read(&mut self, out: &mut [f32]) -> f32 {
        let mut peak = 0.0f32;
        for sample in out {
            *sample = if self.playing { self.step() } else { 0.0 };
            peak = peak.max(sample.abs());
        }
        peak
    }

    fn step(&mut self) -> f32 {
        self.position += self.speed;
        while self.position >= 1.0 {
            let Ok(sample) = self.queue.pop() else {
                // 途切れた。余裕を増やして溜め直す
                self.playing = false;
                self.margin = (self.margin + BLOCK).min(CAPACITY / 4);
                self.position = 0.0;
                (self.previous, self.next) = (0.0, 0.0);
                return 0.0;
            };
            self.position -= 1.0;
            self.previous = self.next;
            self.next = if sample.is_finite() {
                sample.clamp(-1.0, 1.0)
            } else {
                0.0
            };
        }
        self.previous + (self.next - self.previous) * self.position
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// マイクが `ratio` 倍の速さで動くときの、`seconds` 秒分の出力と途切れた回数。
    fn simulate(ratio: f64, out_block: usize, seconds: usize) -> (Vec<f32>, usize) {
        let (mut mic, queue) = RingBuffer::new(CAPACITY);
        let mut reader = Reader::new(queue);
        let mut heard = Vec::new();
        let (mut sent, mut gaps) = (0usize, 0);
        while heard.len() < seconds * 48_000 {
            let due = (heard.len() + out_block) as f64 * ratio;
            while ((sent + BLOCK) as f64) <= due {
                for i in sent..sent + BLOCK {
                    let phase = i as f64 / 48_000.0 * 440.0;
                    let _ = mic.push((phase * std::f64::consts::TAU).sin() as f32 * 0.5);
                }
                sent += BLOCK;
            }
            let mut block = vec![0.0; out_block];
            let was_playing = reader.playing;
            reader.begin(out_block);
            reader.read(&mut block);
            gaps += (was_playing && !reader.playing) as usize;
            heard.extend(block);
        }
        (heard, gaps)
    }

    #[test]
    fn clocks_that_differ_do_not_break_the_sound() {
        for ratio in [0.999, 0.9999, 1.0, 1.0001, 1.001] {
            for out_block in [64, 256, 1024] {
                let (heard, gaps) = simulate(ratio, out_block, 60);
                assert_eq!(gaps, 0, "ratio {ratio}, block {out_block}");
                // 440Hz、振幅0.5の正弦波なら、隣との差は0.03を超えない
                let start = heard.iter().position(|&s| s != 0.0).unwrap();
                let jump = heard[start..]
                    .windows(2)
                    .map(|w| (w[1] - w[0]).abs())
                    .fold(0.0, f32::max);
                assert!(jump < 0.03, "jump {jump}, ratio {ratio}, block {out_block}");
            }
        }
    }

    #[test]
    fn an_empty_queue_is_silent_and_a_gap_adds_margin() {
        let (mut mic, queue) = RingBuffer::new(CAPACITY);
        let mut reader = Reader::new(queue);
        let mut out = [1.0; 256];
        reader.begin(256);
        assert_eq!(reader.read(&mut out), 0.0);
        assert_eq!(out, [0.0; 256]);

        for _ in 0..2 * BLOCK + BLOCK / 2 {
            mic.push(f32::NAN).unwrap();
        }
        for _ in 0..3 {
            reader.begin(256);
            assert_eq!(reader.read(&mut out), 0.0);
        }
        assert!(!reader.playing);
        assert_eq!(reader.margin, 2 * BLOCK);
    }
}
