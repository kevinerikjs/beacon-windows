//! Draws decoded pictures into the stream window with Direct3D 11 (BEAM-155): a flip-model
//! DXGI swap chain, the NV12 picture uploaded as two textures (luma R8, chroma R8G8), and a
//! pixel shader that turns BT.709 limited-range YUV into RGB. The picture keeps the host's
//! aspect ratio inside the window (black bars). A hardware device when there is one, else WARP.

use super::decode::Picture;
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

const SHADER: &str = r#"
cbuffer Crop : register(b0) { float2 scale; float2 pad; };
struct VO { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
VO vs(uint id : SV_VertexID) {
    VO o;
    float2 t = float2((id << 1) & 2, id & 2);
    o.pos = float4(t * float2(2, -2) + float2(-1, 1), 0, 1);
    o.uv = t * scale;
    return o;
}
Texture2D<float> Y : register(t0);
Texture2D<float2> UV : register(t1);
SamplerState S : register(s0);
float4 ps(VO i) : SV_Target {
    float y = (Y.Sample(S, i.uv) - 16.0 / 255.0) * (255.0 / 219.0);
    float2 c = (UV.Sample(S, i.uv) - 128.0 / 255.0) * (255.0 / 224.0);
    float3 rgb = float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x);
    return float4(saturate(rgb), 1);
}
"#;

struct Planes {
    width: u32,
    height: u32,
    y: ID3D11Texture2D,
    uv: ID3D11Texture2D,
    y_view: ID3D11ShaderResourceView,
    uv_view: ID3D11ShaderResourceView,
}

pub struct Renderer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    swap: IDXGISwapChain1,
    target: Option<ID3D11RenderTargetView>,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    crop: ID3D11Buffer,
    planes: Option<Planes>,
    /// The picture's shown size (for the aspect ratio).
    pub visible: (u32, u32),
    pub hardware: bool,
    pub presents: u64,
    size: (u32, u32),
}

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<Vec<u8>> {
    unsafe {
        let mut code = None;
        let mut errors = None;
        let r = D3DCompile(SHADER.as_ptr() as *const _, SHADER.len(), None, None, None, entry, target, 0, 0, &mut code, Some(&mut errors));
        if let Err(e) = r {
            if let Some(b) = errors {
                let msg = std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize());
                log::error!("viewer: shader: {}", String::from_utf8_lossy(msg));
            }
            return Err(e);
        }
        let code = code.unwrap();
        Ok(std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize()).to_vec())
    }
}

fn create_device(kind: D3D_DRIVER_TYPE) -> Option<(ID3D11Device, ID3D11DeviceContext)> {
    unsafe {
        let mut device = None;
        let mut context = None;
        D3D11CreateDevice(None, kind, HMODULE::default(), D3D11_CREATE_DEVICE_BGRA_SUPPORT, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut context)).ok()?;
        Some((device?, context?))
    }
}

/// The largest rect of `aspect` (w / h) centred in `w` x `h`.
pub fn letterbox(w: u32, h: u32, aspect: f64) -> (f32, f32, f32, f32) {
    let (w, h) = (w as f64, h as f64);
    if w <= 0.0 || h <= 0.0 || aspect <= 0.0 {
        return (0.0, 0.0, w as f32, h as f32);
    }
    if w / h > aspect {
        let cw = (h * aspect).round();
        (((w - cw) / 2.0).floor() as f32, 0.0, cw as f32, h as f32)
    } else {
        let ch = (w / aspect).round();
        (0.0, ((h - ch) / 2.0).floor() as f32, w as f32, ch as f32)
    }
}

impl Renderer {
    pub fn new(hwnd: HWND) -> windows::core::Result<Renderer> {
        let (device, context, hardware) = match create_device(D3D_DRIVER_TYPE_HARDWARE) {
            Some((d, c)) => (d, c, true),
            None => {
                let (d, c) = create_device(D3D_DRIVER_TYPE_WARP).ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
                (d, c, false)
            }
        };
        unsafe {
            let dxgi: IDXGIDevice = device.cast()?;
            let adapter = dxgi.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let mut rc = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
            let (w, h) = ((rc.right - rc.left).max(1) as u32, (rc.bottom - rc.top).max(1) as u32);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_NONE,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
                ..Default::default()
            };
            let swap = factory.CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)?;
            // Alt+Enter is the host's, not DXGI's.
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES);

            let vs_code = compile(s!("vs"), s!("vs_4_0"))?;
            let ps_code = compile(s!("ps"), s!("ps_4_0"))?;
            let mut vs = None;
            device.CreateVertexShader(&vs_code, None, Some(&mut vs))?;
            let mut ps = None;
            device.CreatePixelShader(&ps_code, None, Some(&mut ps))?;
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sd, Some(&mut sampler))?;
            let bd = D3D11_BUFFER_DESC { ByteWidth: 16, Usage: D3D11_USAGE_DYNAMIC, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, ..Default::default() };
            let mut crop = None;
            device.CreateBuffer(&bd, None, Some(&mut crop))?;
            let mut r = Renderer {
                device,
                context,
                swap,
                target: None,
                vs: vs.unwrap(),
                ps: ps.unwrap(),
                sampler: sampler.unwrap(),
                crop: crop.unwrap(),
                planes: None,
                visible: (16, 9),
                hardware,
                presents: 0,
                size: (w, h),
            };
            r.make_target()?;
            log::info!("viewer: rendering with Direct3D 11 ({})", if hardware { "GPU" } else { "WARP" });
            Ok(r)
        }
    }

    fn make_target(&mut self) -> windows::core::Result<()> {
        unsafe {
            let back: ID3D11Texture2D = self.swap.GetBuffer(0)?;
            let mut rtv = None;
            self.device.CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            self.target = rtv;
        }
        Ok(())
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        let (w, h) = (w.max(1), h.max(1));
        if (w, h) == self.size {
            return;
        }
        self.size = (w, h);
        self.target = None;
        unsafe {
            self.context.OMSetRenderTargets(None, None);
            self.context.Flush();
            if let Err(e) = self.swap.ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0)) {
                log::warn!("viewer: resize failed: {e}");
            }
        }
        let _ = self.make_target();
    }

    fn plane(&self, w: u32, h: u32, format: DXGI_FORMAT) -> windows::core::Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
        };
        unsafe {
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
            let t = t.unwrap();
            let mut v = None;
            self.device.CreateShaderResourceView(&t, None, Some(&mut v))?;
            Ok((t, v.unwrap()))
        }
    }

    fn upload(&self, tex: &ID3D11Texture2D, src: &[u8], pitch: usize, row_bytes: usize, rows: usize) {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self.context.Map(tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).is_err() {
                return;
            }
            let dst = m.pData as *mut u8;
            for r in 0..rows {
                let from = r * pitch;
                if from + row_bytes > src.len() {
                    break;
                }
                std::ptr::copy_nonoverlapping(src.as_ptr().add(from), dst.add(r * m.RowPitch as usize), row_bytes);
            }
            self.context.Unmap(tex, 0);
        }
    }

    /// Takes a new picture.
    pub fn set_picture(&mut self, p: &Picture) -> windows::core::Result<()> {
        let (w, h) = (p.width & !1, p.height & !1);
        if w == 0 || h == 0 {
            return Ok(());
        }
        if self.planes.as_ref().map(|pl| (pl.width, pl.height)) != Some((w, h)) {
            let (y, y_view) = self.plane(w, h, DXGI_FORMAT_R8_UNORM)?;
            let (uv, uv_view) = self.plane(w / 2, h / 2, DXGI_FORMAT_R8G8_UNORM)?;
            self.planes = Some(Planes { width: w, height: h, y, uv, y_view, uv_view });
        }
        self.visible = (p.visible_width.max(2), p.visible_height.max(2));
        let pl = self.planes.as_ref().unwrap();
        self.upload(&pl.y, &p.data, p.pitch, w as usize, h as usize);
        let chroma = &p.data[(p.pitch * p.height as usize).min(p.data.len())..];
        self.upload(&pl.uv, chroma, p.pitch, w as usize, h as usize / 2);
        // Only the visible part of the surface is drawn.
        let scale = [self.visible.0 as f32 / w as f32, self.visible.1 as f32 / h as f32, 0.0, 0.0];
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if self.context.Map(&self.crop, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m)).is_ok() {
                std::ptr::copy_nonoverlapping(scale.as_ptr(), m.pData as *mut f32, 4);
                self.context.Unmap(&self.crop, 0);
            }
        }
        Ok(())
    }

    /// Where the picture sits in the client area: (x, y, w, h) in pixels.
    pub fn content_rect(&self) -> (f32, f32, f32, f32) {
        letterbox(self.size.0, self.size.1, self.visible.0 as f64 / self.visible.1 as f64)
    }

    pub fn draw(&mut self) {
        let Some(target) = self.target.clone() else { return };
        unsafe {
            self.context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            self.context.ClearRenderTargetView(&target, &[0.0, 0.0, 0.0, 1.0]);
            if let Some(pl) = self.planes.as_ref() {
                let (x, y, w, h) = self.content_rect();
                let vp = D3D11_VIEWPORT { TopLeftX: x, TopLeftY: y, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 };
                self.context.RSSetViewports(Some(&[vp]));
                self.context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                self.context.IASetInputLayout(None);
                self.context.VSSetShader(&self.vs, None);
                self.context.VSSetConstantBuffers(0, Some(&[Some(self.crop.clone())]));
                self.context.PSSetShader(&self.ps, None);
                self.context.PSSetShaderResources(0, Some(&[Some(pl.y_view.clone()), Some(pl.uv_view.clone())]));
                self.context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                self.context.Draw(3, 0);
            }
            if self.swap.Present(0, DXGI_PRESENT(0)).is_ok() {
                self.presents += 1;
            }
        }
    }
}
