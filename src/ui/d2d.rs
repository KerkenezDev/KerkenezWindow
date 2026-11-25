use std::rc::Rc;
use windows::core::{Interface, PCWSTR, Result};
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DASH_STYLE_DASH,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES1,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::DwmExtendFrameIntoClientArea;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN,
    DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::UI::Controls::MARGINS;

#[derive(Clone)]
pub struct DCompContext {
    pub _d3d_device: ID3D11Device,
    pub dxgi_device: IDXGIDevice,
    pub dxgi_factory: IDXGIFactory2,
    pub d2d_factory: ID2D1Factory1,
    pub d2d_device: ID2D1Device,
    pub dwrite_factory: IDWriteFactory,
    pub dcomp_device: IDCompositionDevice,
}

impl DCompContext {
    fn create_with_driver(driver_type: D3D_DRIVER_TYPE) -> Result<Rc<Self>> {
        unsafe {
            let mut d3d_dev: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                driver_type,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                None,
                None,
            )?;
            let d3d_device = d3d_dev.ok_or_else(windows::core::Error::from_thread)?;
            let dxgi_device: IDXGIDevice = d3d_device.cast()?;
            let adapter: IDXGIAdapter = dxgi_device.GetAdapter()?;
            let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device: ID2D1Device = d2d_factory.CreateDevice(&dxgi_device)?;
            let dwrite_factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let dcomp_device: IDCompositionDevice = DCompositionCreateDevice(&dxgi_device)?;

            Ok(Rc::new(Self {
                _d3d_device: d3d_device,
                dxgi_device,
                dxgi_factory,
                d2d_factory,
                d2d_device,
                dwrite_factory,
                dcomp_device,
            }))
        }
    }

    pub fn new() -> Result<Rc<Self>> {
        // Use WARP software adapter first to avoid loading large hardware GPU shader compiler
        // DLLs (~200 MB virtual / ~50 MB private heap + ~73 MB GPU VRAM) for lightweight 2D UI,
        // falling back to hardware across the entire D2D/DComp init chain if any step fails.
        Self::create_with_driver(D3D_DRIVER_TYPE_WARP)
            .or_else(|_| Self::create_with_driver(D3D_DRIVER_TYPE_HARDWARE))
    }

    pub fn trim(&self) {
        unsafe {
            if let Ok(dev3) = self.dxgi_device.cast::<IDXGIDevice3>() {
                dev3.Trim();
            }
        }
    }

    pub fn create_text_format(
        &self,
        font_family: &str,
        size_dip: f32,
        semibold: bool,
        centered: bool,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let family_w: Vec<u16> = font_family.encode_utf16().chain(Some(0)).collect();
            let locale_w: Vec<u16> = "en-US".encode_utf16().chain(Some(0)).collect();
            let weight: DWRITE_FONT_WEIGHT = if semibold {
                DWRITE_FONT_WEIGHT_SEMI_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            };
            let fmt = self.dwrite_factory.CreateTextFormat(
                PCWSTR(family_w.as_ptr()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size_dip,
                PCWSTR(locale_w.as_ptr()),
            )?;
            let _ = fmt.SetTextAlignment(if centered {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            });
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(fmt)
        }
    }

    pub fn create_dashed_stroke(&self) -> Result<ID2D1StrokeStyle> {
        unsafe {
            let props = D2D1_STROKE_STYLE_PROPERTIES1 {
                dashStyle: D2D1_DASH_STYLE_DASH,
                ..Default::default()
            };
            let s = self.d2d_factory.CreateStrokeStyle(&props, None)?;
            s.cast()
        }
    }
}

pub struct DCompSurface {
    ctx: Rc<DCompContext>,
    swapchain: IDXGISwapChain1,
    _target: IDCompositionTarget,
    _visual: IDCompositionVisual,
    d2d_dc: ID2D1DeviceContext,
    width: u32,
    height: u32,
}

impl DCompSurface {
    pub fn new(ctx: Rc<DCompContext>, hwnd: HWND, width: u32, height: u32) -> Result<Self> {
        unsafe {
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

            let w = width.max(1);
            let h = height.max(1);
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: windows::Win32::Graphics::Dxgi::DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };

            let swapchain = ctx
                .dxgi_factory
                .CreateSwapChainForComposition(&ctx.dxgi_device, &desc, None)?;
            let target = ctx.dcomp_device.CreateTargetForHwnd(hwnd, true)?;
            let visual = ctx.dcomp_device.CreateVisual()?;
            visual.SetContent(&swapchain)?;
            target.SetRoot(&visual)?;
            ctx.dcomp_device.Commit()?;

            let d2d_dc = ctx
                .d2d_device
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;

            Ok(Self {
                ctx,
                swapchain,
                _target: target,
                _visual: visual,
                d2d_dc,
                width: w,
                height: h,
            })
        }
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<()> {
        let w = width.max(1);
        let h = height.max(1);
        if w == self.width && h == self.height {
            return Ok(());
        }
        unsafe {
            self.d2d_dc.SetTarget(None);
            self.swapchain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, Default::default())?;
            self.width = w;
            self.height = h;
        }
        Ok(())
    }

    pub fn draw<F>(&self, dpi: f32, clear_color: D2D1_COLOR_F, paint: F) -> Result<()>
    where
        F: FnOnce(&ID2D1DeviceContext, f32, f32),
    {
        unsafe {
            let surface: IDXGISurface = self.swapchain.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let target_bmp: ID2D1Bitmap1 =
                self.d2d_dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            self.d2d_dc.SetTarget(&target_bmp);
            self.d2d_dc.SetDpi(dpi, dpi);
            self.d2d_dc.BeginDraw();
            self.d2d_dc.Clear(Some(&clear_color));

            let scale = (dpi / 96.0).max(0.5);
            let dip_w = self.width as f32 / scale;
            let dip_h = self.height as f32 / scale;
            paint(&self.d2d_dc, dip_w, dip_h);

            self.d2d_dc.EndDraw(None, None)?;
            self.d2d_dc.SetTarget(None);
            drop(target_bmp);
            drop(surface);

            let _ = self.swapchain.Present(0, DXGI_PRESENT::default());
            self.ctx.dcomp_device.Commit()?;
        }
        Ok(())
    }
}

pub fn make_brush(dc: &ID2D1DeviceContext, color: D2D1_COLOR_F) -> Result<ID2D1SolidColorBrush> {
    unsafe { dc.CreateSolidColorBrush(&color, None) }
}

pub fn d2d_rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

pub fn d2d_rrect(l: f32, t: f32, r: f32, b: f32, rad: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: d2d_rect(l, t, r, b),
        radiusX: rad,
        radiusY: rad,
    }
}

pub fn draw_text_str(
    dc: &ID2D1DeviceContext,
    text: &str,
    fmt: &IDWriteTextFormat,
    rect: D2D_RECT_F,
    brush: &ID2D1SolidColorBrush,
) {
    unsafe {
        let wide: Vec<u16> = text.encode_utf16().collect();
        dc.DrawText(
            &wide,
            fmt,
            &rect,
            brush,
            windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_CLIP,
            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
        );
    }
}
