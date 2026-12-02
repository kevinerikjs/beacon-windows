//! H.264 and HEVC decoding through Media Foundation (BEAM-155). Windows' own decoder MFT,
//! given a Direct3D 11 device manager so it decodes on the GPU (DXVA) where the PC can; when
//! the decoder refuses the device (no GPU decoding, a VM), it decodes in software. Low-latency
//! mode, so a frame comes out as soon as it goes in.
//!
//! Output is NV12 in system memory either way: locking a GPU sample's buffer copies it out,
//! which keeps the renderer on its own device and thread. Parameter sets are put in front of
//! every keyframe, since the decoder reads them in-band.

use beacon_host_core::phoros_wire::packet::VideoCodec;
use std::mem::ManuallyDrop;
use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

/// One decoded picture: NV12, `pitch` bytes per row, `height` rows of luma then `height / 2`
/// rows of interleaved chroma. `width` x `height` is the decoder's surface; the picture to show
/// is the top-left `visible_width` x `visible_height`.
pub struct Picture {
    pub data: Vec<u8>,
    pub pitch: usize,
    pub width: u32,
    pub height: u32,
    pub visible_width: u32,
    pub visible_height: u32,
}

fn startup() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let _ = MFStartup(MF_VERSION, MFSTARTUP_FULL);
    });
}

fn subtype(codec: VideoCodec) -> windows::core::GUID {
    match codec {
        VideoCodec::Hevc => MFVideoFormat_HEVC,
        VideoCodec::H264 => MFVideoFormat_H264,
    }
}

fn find(codec: VideoCodec) -> Option<(IMFTransform, String)> {
    startup();
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype(codec) };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), Some(&output), &mut list, &mut count).ok()?;
        if count == 0 || list.is_null() {
            return None;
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
        found
    }
}

/// Whether this PC has a decoder for `codec` (HEVC needs Windows' HEVC Video Extensions).
pub fn available(codec: VideoCodec) -> bool {
    static H264: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static HEVC: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let cell = if codec == VideoCodec::Hevc { &HEVC } else { &H264 };
    *cell.get_or_init(|| find(codec).is_some())
}

pub struct Decoder {
    transform: IMFTransform,
    pub codec: VideoCodec,
    pub name: String,
    /// The decoder took the Direct3D device: decoding on the GPU.
    pub hardware: bool,
    provides_samples: bool,
    output_size: u32,
    width: u32,
    height: u32,
    visible: (u32, u32),
    time: i64,
    _device: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
}

unsafe impl Send for Decoder {}

fn pack_size(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// A Direct3D 11 device for decoding, with multithread protection (Media Foundation uses its
/// immediate context from its own threads), wrapped in a DXGI device manager.
fn video_device() -> Option<(ID3D11Device, IMFDXGIDeviceManager)> {
    unsafe {
        let mut device = None;
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .ok()?;
        let device: ID3D11Device = device?;
        if let Ok(mt) = device.cast::<windows::Win32::Graphics::Direct3D10::ID3D10Multithread>() {
            let _ = mt.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager).ok()?;
        let manager = manager?;
        manager.ResetDevice(&device, token).ok()?;
        Some((device, manager))
    }
}

impl Decoder {
    pub fn new(codec: VideoCodec) -> windows::core::Result<Self> {
        let (transform, name) = find(codec).ok_or_else(|| windows::core::Error::new(MF_E_TOPO_CODEC_NOT_FOUND, "no decoder"))?;
        unsafe {
            if let Ok(attrs) = transform.GetAttributes() {
                let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            if let Ok(api) = transform.cast::<ICodecAPI>() {
                use windows::Win32::System::Variant::*;
                let v = VARIANT {
                    Anonymous: VARIANT_0 {
                        Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                            vt: VT_BOOL,
                            wReserved1: 0,
                            wReserved2: 0,
                            wReserved3: 0,
                            Anonymous: VARIANT_0_0_0 { boolVal: windows::Win32::Foundation::VARIANT_BOOL(-1) },
                        }),
                    },
                };
                let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &v);
            }
            // GPU decoding when the decoder is Direct3D 11 aware and accepts the device.
            let mut hardware = false;
            let mut device = None;
            let d3d_aware = transform.GetAttributes().ok().and_then(|a| a.GetUINT32(&MF_SA_D3D11_AWARE).ok()).unwrap_or(0) != 0;
            if d3d_aware && std::env::var_os("BEACON_VIEWER_SOFTWARE_DECODE").is_none() {
                if let Some((dev, manager)) = video_device() {
                    match transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize) {
                        Ok(()) => {
                            hardware = true;
                            device = Some((dev, manager));
                        }
                        Err(e) => log::info!("viewer: the decoder can't use the GPU here ({e}), decoding in software"),
                    }
                }
            }
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype(codec))?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            transform.SetInputType(0, &input, 0)?;
            let mut d = Self {
                transform,
                codec,
                name,
                hardware,
                provides_samples: false,
                output_size: 0,
                width: 0,
                height: 0,
                visible: (0, 0),
                time: 0,
                _device: device,
            };
            d.choose_output()?;
            d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            d.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            log::info!("viewer: decoding {:?} with {} ({})", codec, d.name, if d.hardware { "GPU" } else { "software" });
            Ok(d)
        }
    }

    /// Picks NV12 output and reads the picture size (again after a stream change).
    fn choose_output(&mut self) -> windows::core::Result<()> {
        unsafe {
            let mut i = 0;
            loop {
                let t = self.transform.GetOutputAvailableType(0, i)?;
                if t.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.transform.SetOutputType(0, &t, 0)?;
                    let (w, h) = t.GetUINT64(&MF_MT_FRAME_SIZE).map(pack_size).unwrap_or((0, 0));
                    self.width = w;
                    self.height = h;
                    self.visible = (w, h);
                    let mut area = MFVideoArea::default();
                    let bytes = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, std::mem::size_of::<MFVideoArea>());
                    if t.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok() && area.Area.cx > 0 && area.Area.cy > 0 {
                        self.visible = (area.Area.cx as u32, area.Area.cy as u32);
                    }
                    let info = self.transform.GetOutputStreamInfo(0)?;
                    self.provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32) != 0;
                    self.output_size = info.cbSize.max(w * h * 3 / 2);
                    return Ok(());
                }
                i += 1;
            }
        }
    }

    /// Feeds one access unit (with parameter sets in front of a keyframe) and returns the
    /// pictures that came out.
    pub fn decode(&mut self, annex_b: &[u8]) -> windows::core::Result<Vec<Picture>> {
        let mut out = vec![];
        unsafe {
            let buffer = MFCreateMemoryBuffer(annex_b.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(annex_b.as_ptr(), ptr, annex_b.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(annex_b.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(self.time)?;
            sample.SetSampleDuration(166_666)?;
            self.time += 166_666;
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    // Output waiting: drain it, then feed again.
                    self.drain(&mut out)?;
                    self.transform.ProcessInput(0, &sample, 0)?;
                }
                Err(e) => return Err(e),
            }
            self.drain(&mut out)?;
        }
        Ok(out)
    }

    fn drain(&mut self, out: &mut Vec<Picture>) -> windows::core::Result<()> {
        loop {
            match self.pull()? {
                Pull::NeedInput => return Ok(()),
                Pull::Changed => continue,
                Pull::Picture(p) => out.push(p),
            }
        }
    }

    fn pull(&mut self) -> windows::core::Result<Pull> {
        unsafe {
            let own = if self.provides_samples {
                None
            } else {
                let s = MFCreateSample()?;
                s.AddBuffer(&MFCreateMemoryBuffer(self.output_size)?)?;
                Some(s)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: ManuallyDrop::new(own), dwStatus: 0, pEvents: ManuallyDrop::new(None) }];
            let mut status = 0u32;
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = ManuallyDrop::take(&mut buffers[0].pSample);
            let _ = ManuallyDrop::take(&mut buffers[0].pEvents);
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(Pull::NeedInput),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    self.choose_output()?;
                    log::info!("viewer: decoder output {}x{} (showing {}x{})", self.width, self.height, self.visible.0, self.visible.1);
                    return Ok(Pull::Changed);
                }
                Err(e) => return Err(e),
            }
            let Some(sample) = sample else { return Ok(Pull::Changed) };
            let buffer = sample.GetBufferByIndex(0)?;
            let (w, h) = (self.width as usize, self.height as usize);
            let rows = h + h / 2;
            // A 2D buffer knows its pitch (and copies a GPU surface out); else rows are packed.
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let mut scan = std::ptr::null_mut();
                let mut pitch = 0i32;
                b2.Lock2D(&mut scan, &mut pitch)?;
                let pitch_abs = pitch.unsigned_abs() as usize;
                let mut data = vec![0u8; pitch_abs * rows];
                if pitch > 0 {
                    std::ptr::copy_nonoverlapping(scan, data.as_mut_ptr(), data.len());
                } else {
                    for r in 0..rows {
                        std::ptr::copy_nonoverlapping(scan.offset(pitch as isize * r as isize), data.as_mut_ptr().add(r * pitch_abs), pitch_abs);
                    }
                }
                b2.Unlock2D()?;
                return Ok(Pull::Picture(self.picture(data, pitch_abs)));
            }
            let contiguous = sample.ConvertToContiguousBuffer()?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            contiguous.Lock(&mut ptr, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(ptr, (len as usize).min(w * rows)).to_vec();
            contiguous.Unlock()?;
            if data.len() < w * rows {
                return Ok(Pull::Changed);
            }
            Ok(Pull::Picture(self.picture(data, w)))
        }
    }

    fn picture(&self, data: Vec<u8>, pitch: usize) -> Picture {
        Picture { data, pitch, width: self.width, height: self.height, visible_width: self.visible.0.min(self.width), visible_height: self.visible.1.min(self.height) }
    }
}

enum Pull {
    NeedInput,
    Changed,
    Picture(Picture),
}

impl Drop for Decoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
        }
    }
}
