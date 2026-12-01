//! H.264 through Media Foundation. A hardware encoder (NVIDIA, AMD, Intel, Qualcomm) when the
//! PC has one, else Microsoft's software H.264 encoder, which ships with Windows and is covered
//! by its licence. Low-latency mode, constant bitrate, no B-frames, keyframes on request.
//!
//! Hardware encoders are asynchronous: they ask for input and announce output with events.
//! The software one is synchronous. Both run through `encode`, which returns whatever Annex B
//! output is ready (an async encoder's output may come one call later).

use std::mem::ManuallyDrop;
use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::Foundation::VARIANT_BOOL;
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4};

fn ui4(v: u32) -> VARIANT {
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_UI4, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { ulVal: v } }) } }
}

fn boolean(v: bool) -> VARIANT {
    let b = VARIANT_BOOL(if v { -1 } else { 0 });
    VARIANT { Anonymous: VARIANT_0 { Anonymous: ManuallyDrop::new(VARIANT_0_0 { vt: VT_BOOL, wReserved1: 0, wReserved2: 0, wReserved3: 0, Anonymous: VARIANT_0_0_0 { boolVal: b } }) } }
}

pub struct MfEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec: Option<ICodecAPI>,
    frame_duration: i64,
    time: i64,
    provides_samples: bool,
    output_size: u32,
    pub name: String,
    pub hardware: bool,
}

// The transform is only used from the encoder thread.
unsafe impl Send for MfEncoder {}

fn startup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
}

fn pack(a: u32, b: u32) -> u64 {
    ((a as u64) << 32) | b as u64
}

fn find(hardware: bool, hevc: bool) -> windows::core::Result<Option<(IMFTransform, String)>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 } };
    let flags = if hardware { MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER } else { MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut count)?;
        if count == 0 || list.is_null() {
            return Ok(None);
        }
        let activates = std::slice::from_raw_parts(list, count as usize);
        let mut found = None;
        for a in activates.iter().flatten() {
            if let Ok(t) = a.ActivateObject::<IMFTransform>() {
                let mut name = [0u16; 256];
                let mut len = 0u32;
                let _ = a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut name, Some(&mut len));
                found = Some((t, String::from_utf16_lossy(&name[..len as usize])));
                break;
            }
        }
        for a in activates.iter() {
            drop(a.clone());
        }
        CoTaskMemFree(Some(list as *const _));
        Ok(found)
    }
}

fn set_codec(codec: &ICodecAPI, key: &GUID, value: VARIANT) {
    unsafe {
        let _ = codec.SetValue(key, &value);
    }
}

impl MfEncoder {
    /// Whether this PC has a hardware HEVC encoder (software HEVC is not offered).
    pub fn hevc_available() -> bool {
        startup();
        matches!(find(true, true), Ok(Some(_)))
    }

    pub fn new(width: u32, height: u32, fps: u32, bitrate: u32, hevc: bool) -> windows::core::Result<Self> {
        startup();
        let found = if hevc { find(true, true)? } else { find(true, false)? };
        let (transform, name, hardware) = match found {
            Some((t, n)) => (t, n, true),
            None if hevc => return Err(windows::core::Error::new(MF_E_TOPO_CODEC_NOT_FOUND, "no hardware HEVC encoder")),
            None => match find(false, false)? {
                Some((t, n)) => (t, n, false),
                None => return Err(windows::core::Error::new(MF_E_TOPO_CODEC_NOT_FOUND, "no H.264 encoder")),
            },
        };
        unsafe {
            let mut events = None;
            if hardware {
                if let Ok(attrs) = transform.GetAttributes() {
                    let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
                    let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
                }
                events = transform.cast::<IMFMediaEventGenerator>().ok();
            }
            let codec = transform.cast::<ICodecAPI>().ok();
            if let Some(c) = &codec {
                set_codec(c, &CODECAPI_AVLowLatencyMode, boolean(true));
                set_codec(c, &CODECAPI_AVEncCommonRateControlMode, ui4(eAVEncCommonRateControlMode_CBR.0 as u32));
                set_codec(c, &CODECAPI_AVEncCommonMeanBitRate, ui4(bitrate));
                set_codec(c, &CODECAPI_AVEncMPVGOPSize, ui4(fps * 5));
                set_codec(c, &CODECAPI_AVEncMPVDefaultBPictureCount, ui4(0u32));
            }

            let out = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            out.SetGUID(&MF_MT_SUBTYPE, if hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            out.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, if hevc { eAVEncH265VProfile_Main_420_8.0 as u32 } else { eAVEncH264VProfile_High.0 as u32 })?;
            transform.SetOutputType(0, &out, 0)?;

            let inp = MFCreateMediaType()?;
            inp.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            inp.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            inp.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height))?;
            inp.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            inp.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &inp, 0)?;

            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                transform,
                events,
                codec,
                frame_duration: 10_000_000 / fps.max(1) as i64,
                time: 0,
                provides_samples,
                output_size: info.cbSize.max(width * height),
                name,
                hardware,
            })
        }
    }

    fn input_sample(&mut self, nv12: &[u8]) -> windows::core::Result<IMFSample> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(nv12.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), ptr, nv12.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(nv12.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(self.frame_duration)?;
            self.time += self.frame_duration;
            Ok(sample)
        }
    }

    /// One ProcessOutput call. Ok(None) when the encoder needs more input.
    fn pull(&mut self) -> windows::core::Result<Option<Vec<u8>>> {
        unsafe {
            let own_sample = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(s)
            };
            let mut out = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own_sample), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let result = self.transform.ProcessOutput(0, &mut out, &mut status);
            let sample = ManuallyDrop::take(&mut out[0].pSample);
            let _ = ManuallyDrop::take(&mut out[0].pEvents);
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The encoder settled its output format: take what it offers and retry.
                    let t = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &t, 0)?;
                    return Ok(Some(vec![]));
                }
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else { return Ok(Some(vec![])) };
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            buffer.Unlock()?;
            Ok(Some(bytes))
        }
    }

    /// Encodes one NV12 frame (`width * height * 3 / 2` bytes). Returns Annex B access units.
    pub fn encode(&mut self, nv12: &[u8], keyframe: bool) -> windows::core::Result<Vec<Vec<u8>>> {
        if keyframe {
            if let Some(c) = &self.codec {
                set_codec(c, &CODECAPI_AVEncVideoForceKeyFrame, ui4(1u32));
            }
        }
        let mut outputs = vec![];
        let sample = self.input_sample(nv12)?;
        unsafe {
            match self.events.clone() {
                None => {
                    self.transform.ProcessInput(0, &sample, 0)?;
                    while let Some(o) = self.pull()? {
                        if !o.is_empty() {
                            outputs.push(o);
                        }
                    }
                }
                Some(events) => {
                    // Asynchronous hardware encoder: output that is ready, then wait for its
                    // request for input and feed this frame.
                    loop {
                        let ev = events.GetEvent(MF_EVENT_FLAG_NONE)?;
                        let kind = ev.GetType()?;
                        if kind == METransformHaveOutput.0 as u32 {
                            if let Some(o) = self.pull()? {
                                if !o.is_empty() {
                                    outputs.push(o);
                                }
                            }
                        } else if kind == METransformNeedInput.0 as u32 {
                            self.transform.ProcessInput(0, &sample, 0)?;
                            break;
                        }
                    }
                    // Collect output that is already waiting, without blocking.
                    while let Ok(ev) = events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                        if ev.GetType()? == METransformHaveOutput.0 as u32 {
                            if let Some(o) = self.pull()? {
                                if !o.is_empty() {
                                    outputs.push(o);
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(outputs)
    }

}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}
