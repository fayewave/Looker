//! The command palette's glass (2026-12-21, picked from mockups: brand/mockups/palette-glass): what's behind the
//! card, copied off the frame, bent along its edges and frosted by a pixel shader (lens.hlsl), with light on its rim.
//! While the palette springs open or melts away its content is a picture on the glass; at rest it's drawn over it, sharp.
//!
//! The glass goes straight onto the swap chain's buffer. Under scRGB that's the photo layer, so what's drawn so far is
//! settled there first (`Gfx::settle`) and the content goes on the UI layer after.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGISurface;
use windows::core::{Error, Interface, Result};

use crate::gfx::Gfx;

/// The shaders, compiled by build.rs.
const VS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lens.vs"));
const PS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lens.ps"));
const TO_SRGB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/lens.to_srgb"));

/// The shader's constants: 8 float4s.
type Constants = [[f32; 4]; 8];

/// The glass as it's drawn this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    /// Its size, as a share of the card's.
    pub w: f32,
    pub h: f32,
    /// The content's size as a share of the glass's: over 1, the glass cuts its edges off.
    pub inner: f32,
    /// How far its sides, and its top and bottom, bow out (DIPs).
    pub bow: (f32, f32),
    /// From clear glass to the frosted, tinted card.
    pub solid: f32,
    /// How far the content shows, and how blurred it is.
    pub content: f32,
    pub soft: f32,
    pub opacity: f32,
    /// The welcome wave's distortion: how far what's behind and the content are pulled in towards the
    /// middle (a share, more towards the edges; less than 0 swells them out), and how far their colours split (DIPs).
    pub warp: f32,
    pub split: f32,
    /// How blurred what's behind it is, 0 to 1 (its own, over the whole opening; it came with the
    /// frost and the content, done in a fifth of a second).
    pub blur: f32,
    /// How strongly its rim bends what's behind, 0 to 1 (at full from the first frame, what was under the
    /// palette jumped as it appeared).
    pub bend: f32,
}

impl Pose {
    pub const REST: Pose = Pose { w: 1.0, h: 1.0, inner: 1.0, bow: (0.0, 0.0), solid: 1.0, content: 1.0, soft: 0.0, opacity: 1.0, warp: 0.0, split: 0.0, blur: 1.0, bend: 1.0 };

    pub fn mix(a: &Pose, b: &Pose, t: f32) -> Pose {
        let m = |a: f32, b: f32| a + (b - a) * t;
        Pose {
            w: m(a.w, b.w),
            h: m(a.h, b.h),
            inner: m(a.inner, b.inner),
            bow: (m(a.bow.0, b.bow.0), m(a.bow.1, b.bow.1)),
            solid: m(a.solid, b.solid),
            content: m(a.content, b.content),
            soft: m(a.soft, b.soft),
            opacity: m(a.opacity, b.opacity),
            warp: m(a.warp, b.warp),
            split: m(a.split, b.split),
            blur: m(a.blur, b.blur),
            bend: m(a.bend, b.bend),
        }
    }

    /// The card at this pose.
    pub fn place(&self, card: D2D_RECT_F) -> D2D_RECT_F {
        let (cx, cy) = ((card.left + card.right) / 2.0, (card.top + card.bottom) / 2.0);
        let (hw, hh) = ((card.right - card.left) / 2.0 * self.w, (card.bottom - card.top) / 2.0 * self.h);
        D2D_RECT_F { left: cx - hw, top: cy - hh, right: cx + hw, bottom: cy + hh }
    }
}

/// The card's colours (0xRRGGBB) and what the dim round it leaves of the window (1: no dim).
#[derive(Clone, Copy)]
pub struct Look {
    pub panel: u32,
    pub edge: u32,
    pub dark: bool,
    pub undimmed: f32,
}

struct Tex {
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    rtv: Option<ID3D11RenderTargetView>,
    size: (u32, u32),
    format: DXGI_FORMAT,
}

pub struct Lens {
    device: usize,
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    to_srgb: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    raster: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    /// What's behind the card, with mips; under scRGB made from `raw`, the frame as it is (and then, in `draw`, the
    /// frame the glass goes on).
    behind: Option<Tex>,
    raw: Option<Tex>,
    /// The content as Direct2D draws it, and its copy with mips.
    page: Option<(Tex, ID2D1Bitmap1)>,
    content: Option<Tex>,
    /// `behind` is this frame's.
    fresh: bool,
}

fn fail() -> Error {
    windows::Win32::Foundation::E_FAIL.into()
}

fn make(g: &Gfx, size: (u32, u32), format: DXGI_FORMAT, mips: bool, target: bool) -> Result<Tex> {
    let d3d = g.d3d();
    let bind = D3D11_BIND_SHADER_RESOURCE.0 | if mips || target { D3D11_BIND_RENDER_TARGET.0 } else { 0 };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.0.max(1),
        Height: size.1.max(1),
        MipLevels: if mips { 0 } else { 1 },
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind as u32,
        CPUAccessFlags: 0,
        MiscFlags: if mips { D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32 } else { 0 },
    };
    unsafe {
        let (mut tex, mut srv, mut rtv) = (None, None, None);
        d3d.CreateTexture2D(&desc, None, Some(&mut tex))?;
        let tex = tex.ok_or_else(fail)?;
        d3d.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        if mips || target {
            d3d.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
        }
        Ok(Tex { tex, srv: srv.ok_or_else(fail)?, rtv, size, format })
    }
}

fn fits(t: &Option<Tex>, size: (u32, u32), format: DXGI_FORMAT) -> bool {
    t.as_ref().is_some_and(|t| t.size == size && t.format == format)
}

/// The blur behind the card (as the mockup's: about 12 DIPs a texel at rest) as a mip at `s` pixels a DIP.
fn mip(blur: f32, s: f32) -> f32 {
    (blur * (3.6 + s.log2())).max(0.0)
}

fn constants(card: D2D_RECT_F, radius: f32, pose: &Pose, look: &Look, frame: (u32, u32), s: f32, white: Option<f32>, alpha: bool, content: bool) -> Constants {
    let r = pose.place(card);
    let m = |a: f32, b: f32| a + (b - a) * pose.solid;
    let rgb = |c: u32| [16, 8, 0].map(|b| (c >> b & 0xFF) as f32 / 255.0);
    let (p, e) = (rgb(look.panel), rgb(look.edge));
    let tint = if look.dark { m(0.10, 0.74) } else { m(0.16, 0.80) };
    [
        [frame.0 as f32, frame.1 as f32, s, white.unwrap_or(0.0)],
        [(r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0, (r.right - r.left) / 2.0, (r.bottom - r.top) / 2.0],
        [pose.bow.0, pose.bow.1, radius, pose.opacity],
        [m(1.0, 0.75) * pose.bend, tint, pose.content, mip(pose.blur, s)],
        [(pose.soft * (2.5 + s.log2())).max(0.0), look.undimmed, pose.solid, alpha as u8 as f32],
        [p[0], p[1], p[2], content as u8 as f32],
        [e[0], e[1], e[2], 0.0],
        [pose.warp, pose.split, pose.inner, 0.0],
    ]
}

impl Lens {
    pub fn new(g: &Gfx) -> Result<Lens> {
        let d3d = g.d3d();
        unsafe {
            let (mut vs, mut ps, mut to_srgb, mut cb, mut sampler, mut raster, mut blend) = (None, None, None, None, None, None, None);
            d3d.CreateVertexShader(VS, None, Some(&mut vs))?;
            d3d.CreatePixelShader(PS, None, Some(&mut ps))?;
            d3d.CreatePixelShader(TO_SRGB, None, Some(&mut to_srgb))?;
            let desc = D3D11_BUFFER_DESC { ByteWidth: size_of::<Constants>() as u32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            d3d.CreateBuffer(&desc, None, Some(&mut cb))?;
            let clamp = D3D11_TEXTURE_ADDRESS_CLAMP;
            let desc = D3D11_SAMPLER_DESC { Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR, AddressU: clamp, AddressV: clamp, AddressW: clamp, MaxLOD: f32::MAX, ..Default::default() };
            d3d.CreateSamplerState(&desc, Some(&mut sampler))?;
            let desc = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ..Default::default() };
            d3d.CreateRasterizerState(&desc, Some(&mut raster))?;
            // The glass replaces what's there, alpha and all, by how much of the pixel it covers (its second output).
            let mut desc = D3D11_BLEND_DESC::default();
            desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC1_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC1_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            d3d.CreateBlendState(&desc, Some(&mut blend))?;
            Ok(Lens {
                device: d3d.as_raw() as usize,
                vs: vs.ok_or_else(fail)?,
                ps: ps.ok_or_else(fail)?,
                to_srgb: to_srgb.ok_or_else(fail)?,
                cb: cb.ok_or_else(fail)?,
                sampler: sampler.ok_or_else(fail)?,
                raster: raster.ok_or_else(fail)?,
                blend: blend.ok_or_else(fail)?,
                behind: None,
                raw: None,
                page: None,
                content: None,
                fresh: false,
            })
        }
    }

    /// Made on `g`'s device (not one since lost).
    pub fn owned_by(&self, g: &Gfx) -> bool {
        self.device == g.d3d().as_raw() as usize
    }

    /// The palette is gone: its textures go too.
    pub fn forget(&mut self) {
        (self.behind, self.raw, self.page, self.content, self.fresh) = (None, None, None, None, false);
    }

    /// Whether this frame has been copied (`take`) and not drawn on yet.
    pub fn fresh(&self) -> bool {
        self.fresh
    }

    /// Copies the frame drawn so far (nothing pushed on it), before the dim goes over it.
    pub fn take(&mut self, g: &Gfx) -> Result<()> {
        self.fresh = false;
        g.settle()?;
        unsafe {
            g.dev.dc.Flush(None, None)?;
            let back = g.back_buffer()?;
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            back.GetDesc(&mut desc);
            let size = (desc.Width, desc.Height);
            if !fits(&self.behind, size, desc.Format) {
                self.behind = Some(make(g, size, desc.Format, true, true)?);
            }
            let behind = self.behind.as_ref().ok_or_else(fail)?;
            let ctx = g.d3d().GetImmediateContext()?;
            if g.space().is_scrgb() {
                if !fits(&self.raw, size, desc.Format) {
                    self.raw = Some(make(g, size, desc.Format, false, false)?);
                }
                let raw = self.raw.as_ref().ok_or_else(fail)?;
                ctx.CopyResource(&raw.tex, &back);
                let mut c = Constants::default();
                c[0] = [size.0 as f32, size.1 as f32, 1.0, g.space().white_scale()];
                c[4][3] = g.glass() as u8 as f32;
                self.pass(&ctx, &self.to_srgb, &c, behind.rtv.clone(), None, [0.0, 0.0, size.0 as f32, size.1 as f32], [Some(raw.srv.clone()), None, None]);
            } else {
                self.raw = None;
                ctx.CopySubresourceRegion(&behind.tex, 0, 0, 0, 0, &back, 0, None);
            }
            ctx.GenerateMips(&behind.srv);
        }
        self.fresh = true;
        Ok(())
    }

    /// Draws `card`'s content into its picture: whatever `draw` draws, in window DIPs.
    pub fn picture(&mut self, g: &Gfx, card: D2D_RECT_F, draw: impl FnOnce()) -> Result<()> {
        let s = g.dpi / 96.0;
        let size = (((card.right - card.left) * s).round() as u32, ((card.bottom - card.top) * s).round() as u32);
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        let dc = &g.dev.dc;
        unsafe {
            if self.page.as_ref().is_none_or(|p| p.0.size != size) || self.content.is_none() {
                let t = make(g, size, format, false, true)?;
                let props = D2D1_BITMAP_PROPERTIES1 {
                    pixelFormat: D2D1_PIXEL_FORMAT { format, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    dpiX: g.dpi,
                    dpiY: g.dpi,
                    bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
                    colorContext: std::mem::ManuallyDrop::new(None),
                };
                let bmp = dc.CreateBitmapFromDxgiSurface(&t.tex.cast::<IDXGISurface>()?, Some(&props))?;
                self.content = Some(make(g, size, format, true, false)?);
                self.page = Some((t, bmp));
            }
            let (Some((page, bmp)), Some(content)) = (&self.page, &self.content) else { return Err(fail()) };
            let target = dc.GetTarget()?;
            let mut prev = windows_numerics::Matrix3x2::identity();
            dc.GetTransform(&mut prev);
            dc.SetTarget(bmp);
            dc.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            dc.SetTransform(&windows_numerics::Matrix3x2::translation(-card.left, -card.top));
            draw();
            dc.SetTransform(&prev);
            dc.SetTarget(&target);
            dc.Flush(None, None)?;
            let ctx = g.d3d().GetImmediateContext()?;
            ctx.CopySubresourceRegion(&content.tex, 0, 0, 0, 0, &page.tex, 0, None);
            ctx.GenerateMips(&content.srv);
        }
        Ok(())
    }

    /// The glass over the frame as it stands (dimmed, with its shadow), `picture` on it when `content`.
    pub fn draw(&mut self, g: &Gfx, card: D2D_RECT_F, radius: f32, pose: &Pose, look: &Look, content: bool) -> Result<()> {
        self.fresh = false;
        g.settle()?;
        let behind = self.behind.as_ref().ok_or_else(fail)?;
        let s = g.dpi / 96.0;
        let scrgb = g.space().is_scrgb().then(|| g.space().white_scale());
        let c = constants(card, radius, pose, look, behind.size, s, scrgb, g.glass(), content);
        let r = pose.place(card);
        let bow = pose.bow.0.max(pose.bow.1).max(0.0) + 1.0;
        let (l, t) = (((r.left - bow) * s).floor().max(0.0), ((r.top - bow) * s).floor().max(0.0));
        let (w, h) = (((r.right + bow) * s).ceil().min(behind.size.0 as f32) - l, ((r.bottom + bow) * s).ceil().min(behind.size.1 as f32) - t);
        if w < 1.0 || h < 1.0 {
            return Ok(());
        }
        unsafe {
            g.dev.dc.Flush(None, None)?;
            let back = g.back_buffer()?;
            let mut rtv = None;
            g.d3d().CreateRenderTargetView(&back, None, Some(&mut rtv))?;
            let ctx = g.d3d().GetImmediateContext()?;
            // Under scRGB the shader lays the glass over the frame itself (lens.hlsl), so it reads it: `raw` again.
            let under = self.raw.as_ref().filter(|_| scrgb.is_some());
            if let Some(u) = under {
                let part = D3D11_BOX { left: l as u32, top: t as u32, front: 0, right: (l + w) as u32, bottom: (t + h) as u32, back: 1 };
                ctx.CopySubresourceRegion(&u.tex, 0, part.left, part.top, 0, &back, 0, Some(&part));
            }
            let views = [Some(behind.srv.clone()), self.content.as_ref().filter(|_| content).map(|c| c.srv.clone()), under.map(|u| u.srv.clone())];
            self.pass(&ctx, &self.ps, &c, rtv, Some(&self.blend), [l, t, w, h], views);
        }
        Ok(())
    }

    unsafe fn pass(&self, ctx: &ID3D11DeviceContext, ps: &ID3D11PixelShader, c: &Constants, to: Option<ID3D11RenderTargetView>, blend: Option<&ID3D11BlendState>, [l, t, w, h]: [f32; 4], views: [Option<ID3D11ShaderResourceView>; 3]) {
        unsafe {
            ctx.UpdateSubresource(&self.cb, 0, None, c.as_ptr() as _, 0, 0);
            ctx.OMSetRenderTargets(Some(&[to]), None);
            ctx.OMSetBlendState(blend, None, u32::MAX);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: l, TopLeftY: t, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.RSSetState(&self.raster);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.VSSetShader(&self.vs, None);
            ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.PSSetShaderResources(0, Some(&views));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None, None, None]));
            ctx.OMSetRenderTargets(None, None);
            ctx.OMSetBlendState(None, None, u32::MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_rest_it_is_the_card() {
        let card = D2D_RECT_F { left: 100.0, top: 60.0, right: 740.0, bottom: 462.0 };
        let r = Pose::REST.place(card);
        assert_eq!((r.left, r.top, r.right, r.bottom), (100.0, 60.0, 740.0, 462.0));
        let look = Look { panel: 0x1C1C23, edge: 0x343643, dark: true, undimmed: 0.5 };
        let c = constants(card, 16.0, &Pose::REST, &look, (1200, 700), 1.0, None, false, false);
        assert_eq!(c[1], [420.0, 261.0, 320.0, 201.0]);
        assert!(c.iter().flatten().all(|v| v.is_finite()));
    }

    #[test]
    fn blur_is_the_same_size_at_any_scale() {
        assert!((mip(1.0, 2.0) - mip(1.0, 1.0) - 1.0).abs() < 1e-5);
        assert_eq!(mip(0.0, 1.0), 0.0);
    }

    #[test]
    fn shaders_are_built_in() {
        for code in [VS, PS, TO_SRGB] {
            assert_eq!(&code[..4], b"DXBC");
        }
    }
}
