//! `render`: 音声デバイスを使わず「ド」をWAVに書き出す。動作確認にも使う。

use crate::audio::{Meter, Processor};
use crate::discovery::FoundPlugin;
use crate::session::{MIDDLE_C, describe_peak};
use crate::state::{Mode, StateFile};
use crate::{Result, host, midi};
use rtrb::RingBuffer;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;

const SAMPLE_RATE: u32 = 48_000;
const BLOCK: usize = 256;

pub fn render(found: FoundPlugin, mode: Mode, out: &Path) -> Result<()> {
    let mut plugin = host::instantiate(&found)?;
    StateFile::open(&mut plugin, &found, mode)?;

    let meter = Arc::new(Meter::default());
    let (mut keys, queue) = RingBuffer::new(midi::QUEUE_LEN);
    let mut processor = Processor::activate(&mut plugin, SAMPLE_RATE, vec![queue], meter.clone())?;

    // 1秒鳴らして、1秒余韻を録る
    let worker = std::thread::spawn(move || {
        let blocks_per_second = SAMPLE_RATE as usize / BLOCK;
        let mut samples = vec![0.0f32; 2 * blocks_per_second * BLOCK * 2];
        for (i, block) in samples.chunks_mut(BLOCK * 2).enumerate() {
            if i == 0 {
                let _ = keys.push(midi::note_on(MIDDLE_C));
            } else if i == blocks_per_second {
                let _ = keys.push(midi::note_off(MIDDLE_C));
            }
            processor.process(block, 2);
        }
        samples
    });
    while !worker.is_finished() {
        host::pump(&mut plugin, None, Duration::from_millis(5));
    }
    let samples = worker.join().map_err(|_| "音の処理中に異常終了しました")?;
    plugin.try_deactivate()?;
    if meter.failed.load(Relaxed) {
        return Err("プラグインの音声処理が失敗しました".into());
    }

    let spec = hound::WavSpec {
        channels: 2,
        sample_rate: SAMPLE_RATE,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut wav = hound::WavWriter::create(out, spec)?;
    for sample in samples {
        wav.write_sample(sample)?;
    }
    wav.finalize()?;
    println!(
        "{} の「ド」: {}",
        found.name,
        describe_peak(meter.take_peak())
    );
    println!("書き出しました: {}", out.display());
    Ok(())
}
