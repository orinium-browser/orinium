//! 音声データの管理と再生を行う

use crate::engine::bridge::audio::{AudioError, AudioSink, AudioSinkFactory};
use crate::platform::io as platform_io;
use anyhow::{Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::io::Cursor;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use symphonia::core::audio::sample::Sample;
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error;
use symphonia::core::formats::FormatOptions;
use symphonia::core::formats::TrackType;
use symphonia::core::formats::probe::Hint;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::default::{get_codecs, get_probe};

/// Largest audio payload accepted for decoding, guarding against memory
/// exhaustion from an oversized media source.
const MAX_AUDIO_INPUT_BYTES: usize = 64 * 1024 * 1024;
/// Largest total number of decoded interleaved `f32` samples. A small
/// compressed file can decode to billions of samples (a decompression bomb);
/// this caps the decoded buffer at roughly 200 MiB.
const MAX_DECODED_SAMPLES: usize = 50_000_000;

/// Attempts to open the default output stream. The audio server can report
/// the device as temporarily busy while another client changes state.
const STREAM_OPEN_ATTEMPTS: u32 = 3;
/// Wait between attempts to open a busy output device.
const STREAM_OPEN_RETRY_DELAY: Duration = Duration::from_millis(50);

/// 音声の管理を行う構造体
pub struct SoundManager {
    /// f32のインタリーブドサンプルバッファ
    samples: Arc<Mutex<Vec<f32>>>,
    /// 現在の再生位置（フレーム単位）
    play_pos: Arc<Mutex<usize>>,
    /// ソースのチャンネル数
    src_channels: usize,
    /// ソースのサンプルレート
    // TODO: Hzを考慮したコンバーターを実装する
    src_sample_rate: u32,
    /// cpalのストリーム
    stream: Option<cpal::Stream>,
}

impl SoundManager {
    /// 初期化
    pub fn init() -> Result<Arc<Mutex<Self>>> {
        Ok(Arc::new(Mutex::new(Self::new())))
    }

    /// .Device を開かずに、遊休状態のマネージャを構築する。
    ///
    /// 実際の出力ストリームは最初の再生時に [`Self::ensure_stream`] で
    /// 確保される。
    pub fn new() -> Self {
        SoundManager {
            samples: Arc::new(Mutex::new(Vec::new())),
            play_pos: Arc::new(Mutex::new(0)),
            src_channels: 0,
            src_sample_rate: 0,
            stream: None,
        }
    }

    /// cpalストリームを確保する
    fn ensure_stream(&mut self) -> Result<()> {
        if self.stream.is_some() {
            return Ok(());
        }

        let host = cpal::default_host();
        let samples = Arc::clone(&self.samples);
        let play_pos = Arc::clone(&self.play_pos);
        let src_channels = self.src_channels;

        let mut last_error = None;
        for device in output_devices(&host) {
            for attempt in 1..=STREAM_OPEN_ATTEMPTS {
                match open_output_stream(&device, &samples, &play_pos, src_channels) {
                    Ok(stream) => {
                        self.stream = Some(stream);
                        return Ok(());
                    }
                    Err(error)
                        if error.kind() == cpal::ErrorKind::DeviceBusy
                            && attempt < STREAM_OPEN_ATTEMPTS =>
                    {
                        log::warn!(
                            "Audio output is busy, retrying ({attempt}/{STREAM_OPEN_ATTEMPTS}): {error}"
                        );
                        std::thread::sleep(STREAM_OPEN_RETRY_DELAY);
                    }
                    Err(error) => {
                        log::debug!("Failed to open audio output device: {error}");
                        last_error = Some(error);
                        break;
                    }
                }
            }
        }
        let error = last_error.unwrap_or_else(|| {
            cpal::Error::with_message(
                cpal::ErrorKind::DeviceNotAvailable,
                "No output device available",
            )
        });
        Err(anyhow::Error::new(error).context("Failed to open default audio output"))
    }

    /// Decodes audio bytes and resets playback to the beginning.
    pub fn load_from_bytes(&mut self, data: &[u8]) -> Result<()> {
        let (samples, channels, sample_rate) = decode(data)?;
        // replace buffer
        {
            let mut buf = self.samples.lock().unwrap_or_else(|e| e.into_inner());
            *buf = samples;
        }
        // reset position
        {
            let mut pos = self.play_pos.lock().unwrap_or_else(|e| e.into_inner());
            *pos = 0;
        }
        self.src_channels = channels;
        self.src_sample_rate = sample_rate;

        Ok(())
    }

    /// バイト列から音声を再生する
    pub fn play_from_bytes(&mut self, data: &[u8]) -> Result<()> {
        self.load_from_bytes(data)?;

        self.ensure_stream()?;

        Ok(())
    }

    /// ローカルファイルから音声を再生する
    pub fn play_from_file(&mut self, path: &str) -> Result<()> {
        let data = platform_io::load_local_file(path)
            .with_context(|| format!("Failed to read local file: {}", path))?;
        self.play_from_bytes(&data)
    }

    /// URIから音声を再生する（resourceまたはfileスキームに対応）
    ///
    /// 通常の再生には `play_from_bytes` を使用してください。
    /// これはテスト用メソッドです
    pub fn play_from_local_uri(&mut self, uri: &str) -> Result<()> {
        if uri.starts_with("resource:") {
            let rel = uri
                .trim_start_matches("resource:///")
                .trim_start_matches("resource://")
                .trim_start_matches("resource:/")
                .trim_start_matches("resource:");
            let rel = rel.trim_start_matches('/');
            let data = platform_io::load_resource(rel)
                .with_context(|| format!("Failed to load resource: {}", rel))?;
            return self.play_from_bytes(&data);
        }
        if uri.starts_with("file://") {
            let p = uri.trim_start_matches("file://");
            let data = platform_io::load_local_file(p)
                .with_context(|| format!("Failed to read local file from URI: {}", p))?;
            return self.play_from_bytes(&data);
        }
        let data = platform_io::load_local_file(uri)
            .with_context(|| format!("Failed to read local file: {}", uri))?;
        self.play_from_bytes(&data)
    }

    /// Pauses playback while preserving the current position.
    pub fn pause(&mut self) -> Result<()> {
        if let Some(stream) = &self.stream {
            stream.pause()?;
        }
        Ok(())
    }

    /// Resumes playback from the current position.
    pub fn resume(&mut self) -> Result<()> {
        if self.src_channels == 0 {
            anyhow::bail!("Cannot resume before audio is loaded");
        }
        self.ensure_stream()?;
        if let Some(stream) = &self.stream {
            stream.play()?;
        }
        Ok(())
    }

    /// Moves the playback position to `seconds`, clamped to the decoded length.
    pub fn seek(&mut self, seconds: f32) -> Result<()> {
        if self.src_channels == 0 || self.src_sample_rate == 0 {
            anyhow::bail!("Cannot seek before audio is loaded");
        }
        let total_frames =
            self.samples.lock().unwrap_or_else(|e| e.into_inner()).len() / self.src_channels;
        let frame = (seconds.max(0.0) * self.src_sample_rate as f32).round() as usize;
        *self.play_pos.lock().unwrap_or_else(|e| e.into_inner()) = frame.min(total_frames);
        Ok(())
    }

    /// Returns the current playback position in seconds.
    pub fn current_seconds(&self) -> f32 {
        if self.src_sample_rate == 0 {
            return 0.0;
        }
        let frame = *self.play_pos.lock().unwrap_or_else(|e| e.into_inner());
        frame as f32 / self.src_sample_rate as f32
    }

    /// Returns the decoded audio duration in seconds.
    pub fn duration_seconds(&self) -> f32 {
        if self.src_channels == 0 || self.src_sample_rate == 0 {
            return 0.0;
        }
        let samples = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        let frames = samples.len() / self.src_channels;
        frames as f32 / self.src_sample_rate as f32
    }

    /// Returns whether the decoded audio reached its end.
    pub fn is_finished(&self) -> bool {
        let frame = *self.play_pos.lock().unwrap_or_else(|e| e.into_inner());
        let samples = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        self.src_channels > 0 && frame >= samples.len() / self.src_channels
    }
}

impl Default for SoundManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Lists output devices to try in order.
///
/// On Linux, the raw ALSA default can route to `dmix`, which fails while the
/// sound server holds the hardware. Prefer the PipeWire and PulseAudio ALSA
/// plugins, then fall back to the ALSA default.
fn output_devices(host: &cpal::Host) -> Vec<cpal::Device> {
    let mut devices = Vec::new();
    #[cfg(target_os = "linux")]
    for name in ["pipewire", "pulse"] {
        devices.extend(host.device_by_id(&cpal::DeviceId::new(host.id(), name)));
    }
    devices.extend(host.default_output_device());
    devices
}

/// Builds and starts a cpal output stream for one device.
fn open_output_stream(
    device: &cpal::Device,
    samples: &Arc<Mutex<Vec<f32>>>,
    play_pos: &Arc<Mutex<usize>>,
    src_channels: usize,
) -> std::result::Result<cpal::Stream, cpal::Error> {
    let supported_cfg = device.default_output_config()?;
    let config: StreamConfig = supported_cfg.into();
    let sample_format = supported_cfg.sample_format();
    let output_channels = config.channels as usize;
    let latency = Some(Duration::from_millis(100));

    let err_fn = |err| log::error!("cpal stream error: {}", err);
    let samples = Arc::clone(samples);
    let play_pos = Arc::clone(play_pos);

    let stream = match sample_format {
        SampleFormat::F32 => device.build_output_stream(
            config,
            move |data: &mut [f32], _| {
                write_output_f32(data, src_channels, output_channels, &samples, &play_pos)
            },
            err_fn,
            latency,
        ),
        SampleFormat::I16 => device.build_output_stream(
            config,
            move |data: &mut [i16], _| {
                write_output_i16(data, src_channels, output_channels, &samples, &play_pos)
            },
            err_fn,
            latency,
        ),
        SampleFormat::U16 => device.build_output_stream(
            config,
            move |data: &mut [u16], _| {
                write_output_u16(data, src_channels, output_channels, &samples, &play_pos)
            },
            err_fn,
            latency,
        ),
        _ => {
            return Err(cpal::Error::with_message(
                cpal::ErrorKind::UnsupportedConfig,
                "Unsupported sample format from output device",
            ));
        }
    }?;
    stream.play()?;
    Ok(stream)
}

/* ============================
 * Engine bridge
 * ============================ */

/// [`SoundManager`] を engine の [`AudioSink`] インターフェースへ適合させる。
///
/// engine 側の `<audio>` ウィジェットはこの型を知る必要がなく、
/// `cpal` の出力デバイスも engine には露出しなくなる。
pub struct PlatformAudioSink {
    manager: Mutex<SoundManager>,
}

impl PlatformAudioSink {
    /// 遊休状態の sink を作る。出力ストリームは最初の再生時に確保される。
    pub fn new() -> Self {
        Self {
            manager: Mutex::new(SoundManager::new()),
        }
    }

    /// ポイズンされたロックを握り潰して取り出す。
    fn lock(&self) -> MutexGuard<'_, SoundManager> {
        self.manager.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Default for PlatformAudioSink {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioSink for PlatformAudioSink {
    fn preload(&self, data: &[u8]) -> Result<(), AudioError> {
        self.lock()
            .load_from_bytes(data)
            .map_err(|e| AudioError::Decode(format!("{e:#}")))
    }

    fn play(&self, source: &str, data: Option<&[u8]>) -> Result<(), AudioError> {
        let mut manager = self.lock();
        let result = match data {
            Some(bytes) => manager.play_from_bytes(bytes),
            // 取得済みバイトが無い場合は、platform 側で URI を解決する。
            None => manager.play_from_local_uri(source),
        };
        result.map_err(|e| AudioError::Device(format!("{e:#}")))
    }

    fn pause(&self) -> Result<(), AudioError> {
        self.lock()
            .pause()
            .map_err(|e| AudioError::Device(format!("{e:#}")))
    }

    fn resume(&self) -> Result<(), AudioError> {
        self.lock()
            .resume()
            .map_err(|e| AudioError::Device(format!("{e:#}")))
    }

    fn seek(&self, seconds: f32) -> Result<(), AudioError> {
        self.lock()
            .seek(seconds)
            .map_err(|e| AudioError::Device(format!("{e:#}")))
    }

    fn current_seconds(&self) -> f32 {
        self.lock().current_seconds()
    }

    fn duration_seconds(&self) -> f32 {
        self.lock().duration_seconds()
    }

    fn is_finished(&self) -> bool {
        self.lock().is_finished()
    }
}

/// engine へ注入する [`AudioSinkFactory`]。
///
/// `<audio>` 要素ごとに独立した sink（= 独立した再生位置と cpal
/// ストリーム）を作る。
#[derive(Debug, Clone, Copy, Default)]
pub struct PlatformAudioSinkFactory;

impl AudioSinkFactory for PlatformAudioSinkFactory {
    fn create(&self) -> Arc<dyn AudioSink> {
        Arc::new(PlatformAudioSink::new())
    }
}

/// engine へ注入する既定の [`AudioSinkFactory`] を返す。
pub fn default_audio_sink_factory() -> Arc<dyn AudioSinkFactory> {
    Arc::new(PlatformAudioSinkFactory)
}

/// 音声をデコードする
fn decode(data: &[u8]) -> Result<(Vec<f32>, usize, u32)> {
    if data.len() > MAX_AUDIO_INPUT_BYTES {
        anyhow::bail!(
            "audio payload of {} bytes exceeds the {MAX_AUDIO_INPUT_BYTES}-byte limit",
            data.len()
        );
    }
    let cursor = Cursor::new(data.to_vec());
    let mss = MediaSourceStream::new(Box::new(cursor), Default::default());

    let hint = Hint::new();
    let fmt_opts: FormatOptions = Default::default();
    let meta_opts: MetadataOptions = Default::default();
    let dec_opts: AudioDecoderOptions = Default::default();

    let mut format = get_probe()
        .probe(&hint, mss, fmt_opts, meta_opts)
        .context("Failed to probe media format")?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow::anyhow!("No default audio track found"))?;

    let track_id = track.id;

    let audio_params = track
        .codec_params
        .as_ref()
        .and_then(|p| p.audio())
        .ok_or_else(|| anyhow::anyhow!("Default track has no audio codec parameters"))?;

    let mut decoder = get_codecs()
        .make_audio_decoder(audio_params, &dec_opts)
        .context("Failed to create audio decoder")?;

    let mut samples = Vec::<f32>::new();
    let mut channels = audio_params.channels.as_ref().map_or(1, |c| c.count());

    let mut sample_rate = audio_params.sample_rate.unwrap_or(44100);

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(err) => return Err(err).context("Failed to read media packet"),
        };

        if packet.track_id != track_id {
            continue;
        }

        match decoder.decode(&packet) {
            Ok(audio_buf) => {
                channels = audio_buf.spec().channels().count();
                sample_rate = audio_buf.spec().rate();

                let decoded_len = audio_buf.samples_interleaved();
                if samples.len().saturating_add(decoded_len) > MAX_DECODED_SAMPLES {
                    anyhow::bail!("decoded audio exceeds the {MAX_DECODED_SAMPLES}-sample limit");
                }
                let mut decoded = vec![f32::MID; decoded_len];
                audio_buf.copy_to_slice_interleaved(&mut decoded);
                samples.extend_from_slice(&decoded);
            }
            Err(Error::DecodeError(_)) => {
                continue;
            }
            Err(err) => {
                return Err(err).context("Failed to decode audio packet");
            }
        }
    }

    Ok((samples, channels, sample_rate))
}

/// 出力バッファに音声データを書き込む（f32）
fn write_output_f32(
    output: &mut [f32],
    src_channels: usize,
    out_channels: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
    pos: &Arc<Mutex<usize>>,
) {
    let mut p = pos.lock().unwrap();
    let buf = samples.lock().unwrap();
    let total_frames = buf.len().checked_div(src_channels).unwrap_or(0);

    if out_channels == 0 {
        return;
    }
    let frames_to_write = output.len() / out_channels;

    for frame in 0..frames_to_write {
        if total_frames == 0 || *p >= total_frames {
            // zero out remaining
            for ch in 0..out_channels {
                output[frame * out_channels + ch] = 0.0;
            }
            continue;
        }
        for ch in 0..out_channels {
            let src_index = (*p * src_channels) + (ch % src_channels);
            if src_index < buf.len() {
                output[frame * out_channels + ch] = buf[src_index];
            } else {
                output[frame * out_channels + ch] = 0.0;
            }
        }
        *p += 1;
    }
}

/// 出力バッファに音声データを書き込む（i16）
fn write_output_i16(
    output: &mut [i16],
    src_channels: usize,
    out_channels: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
    pos: &Arc<Mutex<usize>>,
) {
    let mut p = pos.lock().unwrap();
    let buf = samples.lock().unwrap();
    let total_frames = buf.len().checked_div(src_channels).unwrap_or(0);

    if out_channels == 0 {
        return;
    }
    let frames_to_write = output.len() / out_channels;

    for frame in 0..frames_to_write {
        if total_frames == 0 || *p >= total_frames {
            for ch in 0..out_channels {
                output[frame * out_channels + ch] = 0;
            }
            continue;
        }
        for ch in 0..out_channels {
            let src_index = (*p * src_channels) + (ch % src_channels);
            if src_index < buf.len() {
                let v = buf[src_index].clamp(-1.0, 1.0);
                output[frame * out_channels + ch] = (v * i16::MAX as f32) as i16;
            } else {
                output[frame * out_channels + ch] = 0;
            }
        }
        *p += 1;
    }
}

/// 出力バッファに音声データを書き込む（u16）
fn write_output_u16(
    output: &mut [u16],
    src_channels: usize,
    out_channels: usize,
    samples: &Arc<Mutex<Vec<f32>>>,
    pos: &Arc<Mutex<usize>>,
) {
    let mut p = pos.lock().unwrap();
    let buf = samples.lock().unwrap();
    let total_frames = buf.len().checked_div(src_channels).unwrap_or(0);

    if out_channels == 0 {
        return;
    }
    let frames_to_write = output.len() / out_channels;

    for frame in 0..frames_to_write {
        if total_frames == 0 || *p >= total_frames {
            for ch in 0..out_channels {
                output[frame * out_channels + ch] = 0;
            }
            continue;
        }
        for ch in 0..out_channels {
            let src_index = (*p * src_channels) + (ch % src_channels);
            if src_index < buf.len() {
                let v = buf[src_index].clamp(-1.0, 1.0);
                output[frame * out_channels + ch] = ((v * 0.5 + 0.5) * u16::MAX as f32) as u16;
            } else {
                output[frame * out_channels + ch] = 0;
            }
        }
        *p += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal mono 16-bit PCM WAV with `samples` frames.
    fn wav(samples: &[i16]) -> Vec<u8> {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // channels
        bytes.extend_from_slice(&8000u32.to_le_bytes()); // sample rate
        bytes.extend_from_slice(&16000u32.to_le_bytes()); // byte rate
        bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn decodes_a_small_wav() {
        let (samples, channels, sample_rate) =
            decode(&wav(&[0, 1000, -1000, 2000])).expect("decodes wav");
        assert!(!samples.is_empty());
        assert_eq!(channels, 1);
        assert_eq!(sample_rate, 8000);
    }

    #[test]
    fn seek_moves_and_clamps_the_playback_position() {
        let mut manager = SoundManager::new();
        manager
            .load_from_bytes(&wav(&[0; 8000]))
            .expect("loads wav");
        assert!((manager.duration_seconds() - 1.0).abs() < 0.01);
        manager.seek(0.5).expect("seeks inside the audio");
        assert!((manager.current_seconds() - 0.5).abs() < 0.01);
        manager.seek(9.0).expect("seek clamps to the end");
        assert!((manager.current_seconds() - 1.0).abs() < 0.01);
        assert!(manager.is_finished());
        assert!(SoundManager::new().seek(0.5).is_err());
    }

    #[test]
    fn rejects_oversized_input_before_decoding() {
        let oversized = vec![0_u8; MAX_AUDIO_INPUT_BYTES + 1];
        let error = decode(&oversized).expect_err("oversized input must be rejected");
        assert!(error.to_string().contains("exceeds"));
    }
}
