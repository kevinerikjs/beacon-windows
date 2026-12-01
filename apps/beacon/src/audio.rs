//! System sound with WASAPI loopback on the default output device, sent as interleaved
//! Float32 PCM in 10 ms chunks. When nothing plays, Windows delivers no packets; silence is
//! sent instead so the client's playback clock keeps running.

use beacon_host_core::phoros_wire::message::ControlMessage;
use beacon_host_core::phoros_wire::packet::AudioCodec;
use beacon_host_core::Host;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};

pub struct AudioFormat {
    pub sample_rate: u32,
    pub channels: u32,
}

/// Runs until `running` goes false. Returns early if there is no output device.
pub fn run(host: Arc<Host>, running: Arc<AtomicBool>, format_out: Arc<std::sync::Mutex<Option<AudioFormat>>>) {
    if let Err(e) = capture_loop(&host, &running, &format_out) {
        log::warn!("system audio unavailable: {e}");
    }
}

fn capture_loop(host: &Host, running: &AtomicBool, format_out: &std::sync::Mutex<Option<AudioFormat>>) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let fmt = client.GetMixFormat()?;
        let rate = (*fmt).nSamplesPerSec;
        let channels = (*fmt).nChannels as usize;
        let bits = (*fmt).wBitsPerSample;
        if bits != 32 {
            log::warn!("mix format is {bits}-bit; only 32-bit float is handled");
            return Ok(());
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, fmt, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        log::info!("system audio: {rate} Hz, {channels} channels (sending stereo)");
        *format_out.lock().unwrap() = Some(AudioFormat { sample_rate: rate, channels: 2 });
        host.send_control(None, &ControlMessage::audio_format_changed(rate as f64, 2));

        let chunk_frames = (rate / 100) as usize;
        // AAC for clients that asked for it (Beam does), created on first need.
        let mut aac: Option<crate::aac::AacEncoder> = None;
        let mut aac_sequence = 0u32;
        let mut pending: Vec<f32> = Vec::with_capacity(chunk_frames * 4);
        let mut sequence = 0u32;
        let mut clock = Instant::now();
        let chunk = Duration::from_secs_f64(chunk_frames as f64 / rate as f64);
        while running.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            loop {
                let n = capture.GetNextPacketSize()?;
                if n == 0 {
                    break;
                }
                let mut data = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                let samples = std::slice::from_raw_parts(data as *const f32, frames as usize * channels);
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                for f in 0..frames as usize {
                    let (l, r) = if silent { (0.0, 0.0) } else { (samples[f * channels], samples[f * channels + channels.min(2) - 1]) };
                    pending.push(l);
                    pending.push(r);
                }
                capture.ReleaseBuffer(frames)?;
            }
            // Nothing playing: keep the timeline going with silence at real-time pace.
            if pending.len() < chunk_frames * 2 && clock.elapsed() >= chunk * 2 {
                pending.resize(chunk_frames * 2, 0.0);
            }
            while pending.len() >= chunk_frames * 2 {
                let chunk: Vec<f32> = pending.drain(..chunk_frames * 2).collect();
                let now = host.now_micros();
                if host.wants_audio_codec(AudioCodec::PcmF32le) {
                    let bytes: Vec<u8> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                    host.broadcast_audio(AudioCodec::PcmF32le, sequence, now, &bytes);
                    sequence = sequence.wrapping_add(1);
                }
                if host.wants_audio_codec(AudioCodec::AacLc) {
                    if aac.is_none() {
                        aac = crate::aac::AacEncoder::new(rate, 128).map_err(|e| log::warn!("AAC encoder: {e}")).ok();
                    }
                    if let Some(enc) = aac.as_mut() {
                        for unit in enc.encode(&chunk).unwrap_or_default() {
                            host.broadcast_audio(AudioCodec::AacLc, aac_sequence, now, &unit);
                            aac_sequence = aac_sequence.wrapping_add(1);
                        }
                    }
                } else if aac.is_some() {
                    aac = None; // nobody wants it: start fresh next time
                }
                clock = Instant::now();
            }
        }
        let _ = client.Stop();
    }
    Ok(())
}
