//! AAC-LC through Media Foundation's AAC encoder (it ships with Windows). In: 16-bit PCM,
//! stereo, 44.1 or 48 kHz. Out: raw access units of 1024 frames, no ADTS, which is what
//! Phoros carries (wire-format.md, Audio). Bitrate is one of the encoder's four steps.

use std::mem::ManuallyDrop;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub struct AacEncoder {
    transform: IMFTransform,
    rate: u32,
    time: i64,
    output_size: u32,
    provides_samples: bool,
}

unsafe impl Send for AacEncoder {}

impl AacEncoder {
    /// `kbps` is rounded to 96, 128, 160 or 192 (the encoder's allowed rates).
    pub fn new(rate: u32, kbps: u32) -> windows::core::Result<Self> {
        unsafe {
            let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_PCM };
            let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            MFTEnumEx(MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &mut list, &mut count)?;
            if count == 0 || list.is_null() {
                return Err(windows::core::Error::new(MF_E_TOPO_CODEC_NOT_FOUND, "no AAC encoder"));
            }
            let activates = std::slice::from_raw_parts(list, count as usize);
            let transform: IMFTransform = activates[0].as_ref().unwrap().ActivateObject()?;
            for a in activates.iter() {
                drop(a.clone());
            }
            CoTaskMemFree(Some(list as *const _));

            let bytes_per_sec = match kbps {
                0..=111 => 12000,
                112..=143 => 16000,
                144..=175 => 20000,
                _ => 24000,
            };
            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_sec)?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // raw access units
            transform.SetOutputType(0, &out, 0)?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            inp.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            inp.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            inp.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            inp.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            inp.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * 4)?;
            transform.SetInputType(0, &inp, 0)?;

            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { transform, rate, time: 0, output_size: info.cbSize.max(2048), provides_samples })
        }
    }

    /// Feeds interleaved stereo Float32 samples; returns the access units now ready.
    pub fn encode(&mut self, stereo: &[f32]) -> windows::core::Result<Vec<Vec<u8>>> {
        let pcm: Vec<u8> = stereo.iter().flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes()).collect();
        let frames = (stereo.len() / 2) as i64;
        let mut units = vec![];
        unsafe {
            let buffer = MFCreateMemoryBuffer(pcm.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr(), ptr, pcm.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(pcm.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            let duration = frames * 10_000_000 / self.rate as i64;
            sample.SetSampleDuration(duration)?;
            self.time += duration;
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
                let unit = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock()?;
                if !unit.is_empty() && unit.len() <= 1536 {
                    units.push(unit);
                }
            }
        }
        Ok(units)
    }
}
