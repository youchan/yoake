//! 音を作るスレッドの処理と、音声デバイスへの出力。
//!
//! `Processor::process` は音のスレッドで動く。ここではメモリ確保・ロック・
//! ファイル読み書きをしない。

use crate::Result;
use crate::host::{DawHost, Plugin, mark_audio_thread};
use crate::mic::{self, Mic};
use crate::midi::{self, Message, QUEUE_LEN};
use clack_extensions::audio_ports::{AudioPortFlags, AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::note_ports::{NoteDialects, NotePortInfoBuffer, PluginNotePorts};
use clack_host::events::event_types::{MidiEvent, NoteOffEvent, NoteOnEvent};
use clack_host::events::{EventFlags, Match};
use clack_host::prelude::*;
use clack_host::process::PluginAudioProcessor;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, FromSample, HostId, SampleFormat, SizedSample, StreamConfig};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

/// プラグインに一度に渡す最大サンプル数。デバイスの要求がこれより大きければ分割する。
pub const MAX_BLOCK: usize = 1024;
const WANTED_DEVICE_BLOCK: u32 = 256;
/// 音のスレッドがまだ受け取っていないマイクの切り替えを、いくつまで溜めるか。
const MIC_CHANGES: usize = 8;

/// 音のスレッドからメインスレッドへ見せる情報。
#[derive(Default)]
pub struct Meter {
    peak: AtomicU32,
    mic_peak: AtomicU32,
    pub failed: AtomicBool,
}

impl Meter {
    /// 前回呼んでからの最大音量 (1.0が上限)。
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Relaxed))
    }

    /// 前回呼んでからのマイクの最大音量。
    pub fn take_mic_peak(&self) -> f32 {
        f32::from_bits(self.mic_peak.swap(0, Relaxed))
    }
}

/// プラグインの入出力の形。
struct Layout {
    inputs: Vec<usize>,
    outputs: Vec<usize>,
    main_output: usize,
    note_port: Option<NotePort>,
}

#[derive(Clone, Copy)]
struct NotePort {
    index: u16,
    clap: bool,
    midi: bool,
}

impl Layout {
    fn read(plugin: &mut Plugin) -> Result<Self> {
        let handle = plugin.plugin_handle();
        let mut main_output = 0;
        let mut channels = [Vec::new(), Vec::new()];
        if let Some(ext) = handle.get_extension::<PluginAudioPorts>() {
            let mut buffer = AudioPortInfoBuffer::new();
            for (list, is_input) in channels.iter_mut().zip([true, false]) {
                for i in 0..ext.count(&handle, is_input) {
                    let info = ext
                        .get(&handle, i, is_input, &mut buffer)
                        .ok_or("音声ポートの情報を取得できません")?;
                    if !is_input && info.flags.contains(AudioPortFlags::IS_MAIN) {
                        main_output = i as usize;
                    }
                    list.push(info.channel_count as usize);
                }
            }
        }
        let [inputs, outputs] = channels;
        if outputs.get(main_output).is_none_or(|&c| c == 0) {
            return Err("このプラグインには音声出力がありません".into());
        }

        let mut note_port = None;
        if let Some(ext) = handle.get_extension::<PluginNotePorts>() {
            let mut buffer = NotePortInfoBuffer::new();
            for i in 0..ext.count(&handle, true) {
                let Some(info) = ext.get(&handle, i, true, &mut buffer) else {
                    continue;
                };
                let clap = info.supported_dialects.contains(NoteDialects::CLAP);
                let midi = info.supported_dialects.contains(NoteDialects::MIDI);
                if clap || midi {
                    note_port = Some(NotePort {
                        index: i as u16,
                        clap,
                        midi,
                    });
                    break;
                }
            }
        }
        if note_port.is_none() {
            eprintln!("注意: このプラグインはMIDIを受け取りません (エフェクトの可能性があります)");
        }
        Ok(Self {
            inputs,
            outputs,
            main_output,
            note_port,
        })
    }
}

/// 音のスレッドに置く一式。
pub struct Processor {
    plugin: PluginAudioProcessor<DawHost>,
    note_port: Option<NotePort>,
    queues: Vec<Consumer<Message>>,
    events: EventBuffer,
    input_ports: AudioPorts,
    output_ports: AudioPorts,
    /// ポートごとに、全チャンネルを `MAX_BLOCK` 間隔で並べたもの。
    inputs: Vec<Vec<f32>>,
    outputs: Vec<Vec<f32>>,
    main_output: usize,
    steady_time: u64,
    meter: Arc<Meter>,
    mic: Option<mic::Reader>,
    mic_slot: Option<MicSlot>,
}

/// マイクの差し替えの、音のスレッド側。
struct MicSlot {
    new: Consumer<Option<mic::Reader>>,
    /// 使い終わったものは、メモリの解放のためにメインスレッドへ返す。
    old: Producer<Option<mic::Reader>>,
}

impl Processor {
    /// プラグインを有効化して、音のスレッドへ渡せる形にする。
    pub fn activate(
        plugin: &mut Plugin,
        sample_rate: u32,
        queues: Vec<Consumer<Message>>,
        meter: Arc<Meter>,
    ) -> Result<Self> {
        let layout = Layout::read(plugin)?;
        let config = PluginAudioConfiguration {
            sample_rate: sample_rate as f64,
            min_frames_count: 1,
            max_frames_count: MAX_BLOCK as u32,
        };
        let buffers = |ports: &[usize]| ports.iter().map(|&c| vec![0.0; c * MAX_BLOCK]).collect();
        let ports = |p: &[usize]| AudioPorts::with_capacity(p.iter().sum(), p.len());
        Ok(Self {
            input_ports: ports(&layout.inputs),
            output_ports: ports(&layout.outputs),
            inputs: buffers(&layout.inputs),
            outputs: buffers(&layout.outputs),
            main_output: layout.main_output,
            note_port: layout.note_port,
            events: EventBuffer::with_capacity(QUEUE_LEN),
            queues,
            steady_time: 0,
            meter,
            mic: None,
            mic_slot: None,
            plugin: plugin.activate(|_, _| (), config)?.into(),
        })
    }

    /// `data` (チャンネルが交互に並んだ形) を音で埋める。
    pub fn process<S: FromSample<f32> + Copy>(&mut self, data: &mut [S], channels: usize) {
        mark_audio_thread();
        self.collect_events();
        self.change_mic();
        if let Some(mic) = &mut self.mic {
            mic.begin(data.len() / channels);
        }
        for chunk in data.chunks_mut(MAX_BLOCK * channels) {
            let frames = chunk.len() / channels;
            let ok = self.run_plugin(frames);
            self.events.clear();
            if !ok {
                self.meter.failed.store(true, Relaxed);
                self.outputs[self.main_output].fill(0.0);
            }
            self.write_output(chunk, channels);
        }
    }

    /// 届いているMIDIを、このブロックの先頭の出来事としてまとめる。
    fn collect_events(&mut self) {
        let Some(port) = self.note_port else { return };
        let mut room = QUEUE_LEN;
        for queue in &mut self.queues {
            while room > 0
                && let Ok(message) = queue.pop()
            {
                push_event(&mut self.events, port, message);
                room -= 1;
            }
        }
    }

    fn change_mic(&mut self) {
        let Some(slot) = &mut self.mic_slot else {
            return;
        };
        while !slot.old.is_full()
            && let Ok(new) = slot.new.pop()
        {
            let _ = slot.old.push(std::mem::replace(&mut self.mic, new));
        }
    }

    /// マイクの音を、最初の入力ポートの左だけに入れる。残りは無音。
    ///
    /// VIBE FM VSTでは左が IN 1 (声)、右が IN 2 (外からのキャリア) になる。
    fn fill_inputs(&mut self, frames: usize) {
        for buffer in &mut self.inputs {
            buffer.fill(0.0);
        }
        if let Some(mic) = &mut self.mic
            && let Some(left) = self.inputs.first_mut().and_then(|p| p.get_mut(..frames))
        {
            let peak = mic.read(left);
            // 0以上のf32は、ビット列のままでも大小が保たれる
            self.meter.mic_peak.fetch_max(peak.to_bits(), Relaxed);
        }
    }

    fn run_plugin(&mut self, frames: usize) -> bool {
        self.fill_inputs(frames);
        let silent = self.mic.is_none();
        let inputs = self
            .input_ports
            .with_input_buffers(self.inputs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_input_only(
                    port.chunks_exact_mut(MAX_BLOCK).map(|c| InputChannel {
                        buffer: &mut c[..frames],
                        is_constant: silent,
                    }),
                ),
            }));
        let mut outputs = self
            .output_ports
            .with_output_buffers(self.outputs.iter_mut().map(|port| AudioPortBuffer {
                latency: 0,
                channels: AudioPortBufferType::f32_output_only(
                    port.chunks_exact_mut(MAX_BLOCK).map(|c| &mut c[..frames]),
                ),
            }));
        let Ok(started) = self.plugin.ensure_processing_started() else {
            return false;
        };
        let result = started.process(
            &inputs,
            &mut outputs,
            &self.events.as_input(),
            &mut OutputEvents::void(),
            Some(self.steady_time),
            None,
        );
        self.steady_time += frames as u64;
        result.is_ok()
    }

    fn write_output<S: FromSample<f32> + Copy>(&mut self, out: &mut [S], channels: usize) {
        let main = &self.outputs[self.main_output];
        let left = &main[..MAX_BLOCK];
        let right = main.get(MAX_BLOCK..2 * MAX_BLOCK).unwrap_or(left);
        let mut peak = f32::from_bits(self.meter.peak.load(Relaxed));
        for (i, frame) in out.chunks_exact_mut(channels).enumerate() {
            // 壊れた値や大きすぎる値で耳やスピーカーを傷めないよう、必ず範囲内に収める
            let (l, r) = (safe(left[i]), safe(right[i]));
            peak = peak.max(l.abs()).max(r.abs());
            match frame {
                [mono] => *mono = S::from_sample_((l + r) * 0.5),
                [fl, fr, rest @ ..] => {
                    *fl = S::from_sample_(l);
                    *fr = S::from_sample_(r);
                    rest.fill(S::from_sample_(0.0));
                }
                [] => {}
            }
        }
        self.meter.peak.store(peak.to_bits(), Relaxed);
    }
}

impl Drop for Processor {
    fn drop(&mut self) {
        // CLAPの決まりで、停止は音のスレッド側から行う
        self.plugin.ensure_processing_stopped();
    }
}

fn safe(x: f32) -> f32 {
    if x.is_finite() {
        x.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn push_event(events: &mut EventBuffer, port: NotePort, message: Message) {
    let [status, key, value] = message;
    let note = || Pckn::new(port.index, (status & 0x0F) as u16, key as u16, Match::All);
    let velocity = value as f64 / 127.0;
    match status & 0xF0 {
        0x90 if port.clap && value > 0 => {
            events.push(&NoteOnEvent::new(0, note(), velocity).with_flags(EventFlags::IS_LIVE));
        }
        0x80 | 0x90 if port.clap => {
            events.push(&NoteOffEvent::new(0, note(), velocity).with_flags(EventFlags::IS_LIVE));
        }
        _ if port.midi => {
            events.push(&MidiEvent::new(0, port.index, message).with_flags(EventFlags::IS_LIVE));
        }
        _ => {}
    }
}

/// 音声デバイスとMIDI入力を動かし続けるもの。
pub struct Engine {
    stream: cpal::Stream,
    midi: midi::Inputs,
    keys: Producer<Message>,
    mic: Option<Mic>,
    new_mic: Producer<Option<mic::Reader>>,
    old_mic: Consumer<Option<mic::Reader>>,
    sample_rate: u32,
    /// プラグインが音声入力を持つか。
    pub has_input: bool,
    pub meter: Arc<Meter>,
    /// 音声出力の説明。
    pub output: String,
}

impl Engine {
    pub fn start(plugin: &mut Plugin) -> Result<Self> {
        let device = cpal::host_from_id(HostId::Alsa)?
            .default_output_device()
            .ok_or("音声出力デバイスが見つかりません")?;
        let default = device.default_output_config()?;
        let format = default.sample_format();
        let mut config: StreamConfig = default.into();
        config.buffer_size = BufferSize::Fixed(WANTED_DEVICE_BLOCK);

        let mut result = Self::open(plugin, &device, config, format);
        if let Err(e) = &result {
            eprintln!("注意: 低遅延の設定で開けないため、標準の設定で開きます ({e})");
            let _ = plugin.try_deactivate();
            config.buffer_size = BufferSize::Default;
            result = Self::open(plugin, &device, config, format);
        }
        let engine = result.inspect_err(|_| {
            let _ = plugin.try_deactivate();
        })?;
        println!("音声出力: {}", engine.output);
        Ok(engine)
    }

    fn open(
        plugin: &mut Plugin,
        device: &cpal::Device,
        config: StreamConfig,
        format: SampleFormat,
    ) -> Result<Self> {
        let meter = Arc::new(Meter::default());
        let (keys, own_queue) = RingBuffer::new(QUEUE_LEN);
        let (midi, mut queues) = midi::open_all();
        queues.push(own_queue);
        let mut processor = Processor::activate(plugin, config.sample_rate, queues, meter.clone())?;
        let (new_mic, new) = RingBuffer::new(MIC_CHANGES);
        let (old, old_mic) = RingBuffer::new(MIC_CHANGES);
        processor.mic_slot = Some(MicSlot { new, old });
        let has_input = processor.inputs.first().is_some_and(|p| !p.is_empty());
        let stream = match format {
            SampleFormat::F32 => build::<f32>(device, config, processor),
            SampleFormat::F64 => build::<f64>(device, config, processor),
            SampleFormat::I16 => build::<i16>(device, config, processor),
            SampleFormat::I24 => build::<cpal::I24>(device, config, processor),
            SampleFormat::I32 => build::<i32>(device, config, processor),
            SampleFormat::U8 => build::<u8>(device, config, processor),
            other => Err(format!("未対応の音声形式です: {other}").into()),
        }?;
        stream.play()?;
        Ok(Self {
            stream,
            midi,
            keys,
            mic: None,
            new_mic,
            old_mic,
            sample_rate: config.sample_rate,
            has_input,
            meter,
            output: format!(
                "{device} ({} Hz, {} ch)",
                config.sample_rate, config.channels
            ),
        })
    }

    pub fn midi_names(&self) -> &[String] {
        &self.midi.names
    }

    pub fn send(&mut self, message: Message) {
        let _ = self.keys.push(message);
    }

    /// 使うマイクを変える。`None` なら使わない。開けなければマイクなしになる。
    pub fn set_mic(&mut self, input: Option<&mic::Input>) -> Result<()> {
        while self.old_mic.pop().is_ok() {}
        self.mic = None;
        let opened = input.map(|i| Mic::open(i, self.sample_rate)).transpose();
        let (mic, reader, result) = match opened {
            Ok(Some((mic, reader))) => (Some(mic), Some(reader), Ok(())),
            Ok(None) => (None, None, Ok(())),
            Err(e) => (None, None, Err(e)),
        };
        if self.new_mic.push(reader).is_err() {
            return Err("音声出力が止まっているため、マイクを切り替えられません".into());
        }
        self.mic = mic;
        result
    }

    pub fn mic(&self) -> Option<&Mic> {
        self.mic.as_ref()
    }

    /// 音を止め、プラグインを無効化する。
    pub fn stop(self, plugin: &mut Plugin) {
        drop(self.stream); // 音のスレッドの終了を待つ
        if let Err(e) = plugin.try_deactivate() {
            eprintln!("注意: プラグインを停止できません: {e}");
        }
    }
}

fn build<S>(
    device: &cpal::Device,
    config: StreamConfig,
    mut processor: Processor,
) -> Result<cpal::Stream>
where
    S: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let mut last_error = String::new();
    Ok(device.build_output_stream(
        config,
        move |data: &mut [S], _| processor.process(data, channels),
        // 起動直後などに同じエラーが何百回も届くことがあるので、変わったときだけ表示する
        move |e| {
            let message = e.to_string();
            if message != last_error {
                eprintln!("音声デバイス: {message}");
                last_error = message;
            }
        },
        None,
    )?)
}
