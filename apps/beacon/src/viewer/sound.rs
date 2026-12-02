//! The host's sound on this PC (BEAM-155): WASAPI shared mode on the default output device,
//! fed from a small jitter buffer. PCM arrives as interleaved Float32; AAC-LC access units are
//! decoded with Media Foundation's AAC decoder (it ships with Windows). Windows converts the
//! host's rate to the device's (AUTOCONVERTPCM), so nothing here resamples.

use beacon_host_core::phoros_wire::packet::AudioCodec;
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::KernelStreaming::{SPEAKER_FRONT_LEFT, SPEAKER_FRONT_RIGHT, WAVE_FORMAT_EXTENSIBLE};
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED};

pub enum Feed {
    Format { rate: u32, channels: u32 },
    Chunk { codec: AudioCodec, data: Vec<u8> },
    Stop,
}

/// Plays what it is fed on its own thread.
pub struct Player {
    tx: Sender<Feed>,
    pub muted: Arc<AtomicBool>,
    /// Frames handed to the device, and frames the jitter buffer dropped, for the test hook.
    pub frames_played: Arc<AtomicU64>,
    pub frames_dropped: Arc<AtomicU64>,
}

impl Player {
    pub fn start() -> Player {
        let (tx, rx) = channel();
        let muted = Arc::new(AtomicBool::new(false));
        let frames_played = Arc::new(AtomicU64::new(0));
        let frames_dropped = Arc::new(AtomicU64::new(0));
        let (m, f, d) = (muted.clone(), frames_played.clone(), frames_dropped.clone());
        std::thread::Builder::new()
            .name("viewer-sound".into())
            .spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                run(rx, m, f, d);
            })
            .ok();
        Player { tx, muted, frames_played, frames_dropped }
    }

    pub fn feed(&self, f: Feed) {
        let _ = self.tx.send(f);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Feed::Stop);
    }
}

/// The default output device's mix rate (sent as `preferredAudioSampleRate`).
pub fn device_rate() -> Option<u32> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let d = e.GetDefaultAudioEndpoint(eRender, eConsole).ok()?;
        let c: IAudioClient = d.Activate(CLSCTX_ALL, None).ok()?;
        let f = c.GetMixFormat().ok()?;
        let rate = (*f).nSamplesPerSec;
        CoTaskMemFree(Some(f as *const _));
        Some(rate)
    }
}

/// Whether Windows' AAC decoder is there.
pub fn aac_available() -> bool {
    static CELL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *CELL.get_or_init(|| AacDecoder::new(48000, 2).is_ok())
}

struct Output {
    client: IAudioClient,
    render: IAudioRenderClient,
    buffer_frames: u32,
    channels: usize,
    rate: u32,
}

impl Output {
    fn open(rate: u32, channels: u32) -> windows::core::Result<Output> {
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let d = e.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = d.Activate(CLSCTX_ALL, None)?;
            let ch = channels.clamp(1, 8) as u16;
            let fmt = WAVEFORMATEXTENSIBLE {
                Format: WAVEFORMATEX {
                    wFormatTag: WAVE_FORMAT_EXTENSIBLE as u16,
                    nChannels: ch,
                    nSamplesPerSec: rate,
                    nAvgBytesPerSec: rate * 4 * ch as u32,
                    nBlockAlign: 4 * ch,
                    wBitsPerSample: 32,
                    cbSize: 22,
                },
                Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
                dwChannelMask: if ch == 2 { SPEAKER_FRONT_LEFT | SPEAKER_FRONT_RIGHT } else { 0 },
                SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
            };
            // 100 ms device buffer; Windows converts the rate and channel layout.
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                1_000_000,
                0,
                &fmt as *const _ as *const WAVEFORMATEX,
                None,
            )?;
            let render: IAudioRenderClient = client.GetService()?;
            let buffer_frames = client.GetBufferSize()?;
            client.Start()?;
            Ok(Output { client, render, buffer_frames, channels: ch as usize, rate })
        }
    }

    /// Room in the device buffer, in frames, keeping at most `target` frames queued there.
    fn room(&self, target: u32) -> u32 {
        let padding = unsafe { self.client.GetCurrentPadding().unwrap_or(self.buffer_frames) };
        target.min(self.buffer_frames).saturating_sub(padding)
    }

    fn write(&self, samples: &[f32]) -> bool {
        let frames = (samples.len() / self.channels) as u32;
        if frames == 0 {
            return true;
        }
        unsafe {
            let Ok(ptr) = self.render.GetBuffer(frames) else { return false };
            std::ptr::copy_nonoverlapping(samples.as_ptr(), ptr as *mut f32, frames as usize * self.channels);
            self.render.ReleaseBuffer(frames, 0).is_ok()
        }
    }
}

impl Drop for Output {
    fn drop(&mut self) {
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

fn run(rx: Receiver<Feed>, muted: Arc<AtomicBool>, played: Arc<AtomicU64>, dropped: Arc<AtomicU64>) {
    let (mut rate, mut channels) = (48000u32, 2u32);
    let mut out: Option<Output> = None;
    let mut aac: Option<AacDecoder> = None;
    let mut queue: VecDeque<f32> = VecDeque::new();
    let mut started = false;
    let mut warned = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(Feed::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Feed::Format { rate: r, channels: c }) => {
                if (r, c) != (rate, channels) || out.is_none() {
                    rate = r.clamp(8000, 192_000);
                    channels = c.clamp(1, 8);
                    out = None;
                    aac = None;
                    queue.clear();
                    started = false;
                }
            }
            Ok(Feed::Chunk { codec, data }) => {
                let samples: Vec<f32> = match codec {
                    AudioCodec::PcmF32le => data.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(),
                    AudioCodec::AacLc => {
                        if aac.is_none() {
                            aac = AacDecoder::new(rate, channels).map_err(|e| log::warn!("viewer: AAC decoder: {e}")).ok();
                        }
                        match aac.as_mut().map(|d| d.decode(&data)) {
                            Some(Ok(s)) => s,
                            Some(Err(e)) => {
                                log::warn!("viewer: AAC decode failed: {e}");
                                aac = None;
                                vec![]
                            }
                            None => vec![],
                        }
                    }
                };
                if muted.load(Ordering::Relaxed) {
                    queue.clear();
                    continue;
                }
                queue.extend(samples);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        if out.is_none() && !queue.is_empty() {
            match Output::open(rate, channels) {
                Ok(o) => {
                    log::info!("viewer: sound out at {} Hz, {} channel(s)", o.rate, o.channels);
                    out = Some(o);
                }
                Err(e) => {
                    if !warned {
                        log::warn!("viewer: no sound output: {e}");
                        warned = true;
                    }
                    queue.clear();
                    continue;
                }
            }
        }
        let Some(o) = out.as_ref() else { continue };
        let ch = o.channels;
        let ms = |n: u32| (o.rate / 1000 * n) as usize * ch;
        // Jitter buffer: start at 40 ms, never let it grow past 200 ms (drop the oldest).
        if queue.len() > ms(200) {
            let drop = queue.len() - ms(60);
            let drop = drop - drop % ch;
            queue.drain(..drop);
            dropped.fetch_add((drop / ch) as u64, Ordering::Relaxed);
        }
        if !started && queue.len() < ms(40) {
            continue;
        }
        started = !queue.is_empty();
        let room = o.room(o.rate / 1000 * 60) as usize;
        let n = (room * ch).min(queue.len());
        let n = n - n % ch;
        if n > 0 {
            let chunk: Vec<f32> = queue.drain(..n).collect();
            if o.write(&chunk) {
                played.fetch_add((n / ch) as u64, Ordering::Relaxed);
            }
        }
    }
}

/// Media Foundation's AAC-LC decoder: raw access units in, interleaved Float32 out.
struct AacDecoder {
    transform: IMFTransform,
    output_size: u32,
    provides_samples: bool,
    float: bool,
}

unsafe impl Send for AacDecoder {}

/// The two-byte AudioSpecificConfig for AAC-LC.
fn audio_specific_config(rate: u32, channels: u32) -> [u8; 2] {
    const RATES: [u32; 12] = [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000];
    let index = RATES.iter().position(|r| *r == rate).unwrap_or(3) as u8;
    let object = 2u8; // AAC LC
    [(object << 3) | (index >> 1), ((index & 1) << 7) | ((channels.min(7) as u8) << 3)]
}

impl AacDecoder {
    fn new(rate: u32, channels: u32) -> windows::core::Result<Self> {
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(MFT_CATEGORY_AUDIO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut count)?;
            if count == 0 || list.is_null() {
                return Err(windows::core::Error::new(MF_E_TOPO_CODEC_NOT_FOUND, "no AAC decoder"));
            }
            let activates = std::slice::from_raw_parts(list, count as usize);
            let transform: IMFTransform = activates[0].as_ref().unwrap().ActivateObject()?;
            for a in activates.iter() {
                drop(a.clone());
            }
            CoTaskMemFree(Some(list as *const _));

            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            // HEAACWAVEINFO's tail (payload type, profile, struct type, reserved) and the config.
            let mut user = vec![0u8, 0, 0xFE, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            user.extend_from_slice(&audio_specific_config(rate, channels));
            t.SetBlob(&MF_MT_USER_DATA, &user)?;
            transform.SetInputType(0, &t, 0)?;

            let mut float = false;
            let mut chosen = None;
            let mut i = 0;
            while let Ok(o) = transform.GetOutputAvailableType(0, i) {
                let sub = o.GetGUID(&MF_MT_SUBTYPE)?;
                if sub == MFAudioFormat_Float {
                    float = true;
                    chosen = Some(o);
                    break;
                }
                if sub == MFAudioFormat_PCM && chosen.is_none() {
                    chosen = Some(o);
                }
                i += 1;
            }
            let o = chosen.ok_or_else(|| windows::core::Error::new(MF_E_INVALIDMEDIATYPE, "no PCM output"))?;
            transform.SetOutputType(0, &o, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { transform, output_size: info.cbSize.max(1024 * 8 * 4), provides_samples, float })
        }
    }

    fn decode(&mut self, unit: &[u8]) -> windows::core::Result<Vec<f32>> {
        let mut pcm = vec![];
        unsafe {
            let buffer = MFCreateMemoryBuffer(unit.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(unit.as_ptr(), ptr, unit.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(unit.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            self.transform.ProcessInput(0, &sample, 0)?;
            loop {
                let own = if self.provides_samples {
                    None
                } else {
                    let s = MFCreateSample()?;
                    s.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                    Some(s)
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, &mut out, &mut status);
                let sample = ManuallyDrop::take(&mut out[0].pSample);
                let _ = ManuallyDrop::take(&mut out[0].pEvents);
                match result {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(e),
                }
                let Some(sample) = sample else { continue };
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut p = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut p, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(p, len as usize);
                if self.float {
                    pcm.extend(bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])));
                } else {
                    pcm.extend(bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0));
                }
                buf.Unlock()?;
            }
        }
        Ok(pcm)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn audio_specific_config_for_48k_stereo() {
        // AAC LC (2), 48 kHz (index 3), 2 channels: 0x11 0x90.
        assert_eq!(super::audio_specific_config(48000, 2), [0x11, 0x90]);
        assert_eq!(super::audio_specific_config(44100, 2), [0x12, 0x10]);
    }
}
