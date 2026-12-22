//! Desktop Duplication of one monitor on the encoder's own D3D11 device (ARCHITECTURE section
//! 5.2, ADR-0004), converted on the GPU into the encoder's NV12 surface (section 5.3).
//!
//! Per picture: the duplicated BGRA texture goes through the D3D11 video processor into an NV12
//! render target of ours (BT.709, limited range), which is then copied into the encoder's
//! pool slice. The encoder's array is decoder-bound only, so the video processor cannot write
//! into it directly. Nothing is read back to the CPU, and steady state allocates nothing: the
//! input view is made once per duplicated texture, which DXGI reuses.
//!
//! A still screen gives no picture at all: a wait that only saw the pointer move, or no dirty
//! region, is [`Tick::Idle`]. The secure desktop (UAC, the PIN or password prompt; the Win+L
//! lock screen before it is on the normal desktop and captured) takes the duplication
//! away (`DXGI_ERROR_ACCESS_LOST`) and refuses a new one (`E_ACCESSDENIED`) until it goes:
//! that is [`Tick::Unavailable`], retried every [`RETRY`].

use crate::cursor::{self, ShapeInfo};
use crate::d3d11::Device;
use crate::ffmpeg::Surface;
use crate::{Capture, Error, Pointer, Tick};
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::E_ACCESSDENIED;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_INVALID_CALL,
    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, IDXGIFactory1, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::core::Interface;

/// How often a refused duplication (the secure desktop) is tried again.
pub const RETRY: Duration = Duration::from_millis(100);

/// Largest pointer shape buffer read: 256 × 256 × 4 bytes, the protocol's largest cursor.
const SHAPE_BUFFER: usize = 256 * 256 * 4;

fn win(what: &'static str) -> impl FnOnce(windows::core::Error) -> Error {
    move |e| Error(format!("{what}: {e}"))
}

/// Duplication of one monitor, feeding one encoder.
pub struct Dda {
    dev: Device,
    /// The monitor's DXGI output name (`\\.\DISPLAY5`).
    name: String,
    width: u32,
    height: u32,
    dup: Option<IDXGIOutputDuplication>,
    /// `dup` has given no frame yet.
    fresh: bool,
    /// When to try again after a refused duplication.
    retry_at: Instant,
    /// The picture of the last [`Tick::Frame`], held until [`Capture::fill`] converts it.
    held: Option<ID3D11Texture2D>,
    vctx: ID3D11VideoContext1,
    vdev: ID3D11VideoDevice,
    vp_enum: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    /// The newest picture in NV12: what [`Capture::fill`] copies.
    nv12: ID3D11Texture2D,
    out_view: ID3D11VideoProcessorOutputView,
    /// The duplicated texture last seen and its input view.
    input: Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    shape_buf: Vec<u8>,
}

// SAFETY: every interface here belongs to `dev`, whose immediate context is multithread
// protected (`Device::open`); a `Dda` is used by one thread at a time.
unsafe impl Send for Dda {}

impl Dda {
    /// Duplicates the output named `name` (it must be on `dev`'s adapter) at `width`×`height`.
    pub fn open(dev: &Device, name: &str, width: u32, height: u32) -> Result<Self, Error> {
        let vdev: ID3D11VideoDevice = dev.device.cast().map_err(win("ID3D11VideoDevice"))?;
        let vctx: ID3D11VideoContext1 = dev.context.cast().map_err(win("ID3D11VideoContext1"))?;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: width,
            InputHeight: height,
            OutputFrameRate: rate,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut nv12 = None;
        let mut out_view = None;
        // SAFETY: plain object creation on a live device; out-pointers to locals.
        let (vp_enum, vp) = unsafe {
            let vp_enum = vdev
                .CreateVideoProcessorEnumerator(&content)
                .map_err(win("video processor enumerator"))?;
            let vp = vdev
                .CreateVideoProcessor(&vp_enum, 0)
                .map_err(win("video processor"))?;
            dev.device
                .CreateTexture2D(&desc, None, Some(&mut nv12))
                .map_err(win("NV12 target"))?;
            let nv12_ref = nv12.as_ref().ok_or(Error("no NV12 target".into()))?;
            let view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            vdev.CreateVideoProcessorOutputView(nv12_ref, &vp_enum, &view, Some(&mut out_view))
                .map_err(win("video processor output view"))?;
            // The desktop is full-range RGB; the encoder signals BT.709 limited range.
            vctx.VideoProcessorSetStreamColorSpace1(
                &vp,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            vctx.VideoProcessorSetOutputColorSpace1(
                &vp,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
            (vp_enum, vp)
        };
        let mut dda = Self {
            dev: dev.clone(),
            name: name.to_owned(),
            width,
            height,
            dup: None,
            fresh: true,
            retry_at: Instant::now(),
            held: None,
            vctx,
            vdev,
            vp_enum,
            vp,
            nv12: nv12.ok_or(Error("no NV12 target".into()))?,
            out_view: out_view.ok_or(Error("no output view".into()))?,
            input: None,
            shape_buf: vec![0; SHAPE_BUFFER],
        };
        // A refusal now (the PC is locked) is retried by `next` like any later one.
        dda.duplicate()?;
        Ok(dda)
    }

    /// A new duplication of the output, found again by name: a display change can leave the old
    /// output object stale. `Ok(false)`: refused for now (the secure desktop).
    fn duplicate(&mut self) -> Result<bool, Error> {
        // SAFETY: plain DXGI enumeration; the loops end at the first missing index.
        let output = unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(win("DXGI"))?;
            let mut found = None;
            'adapters: for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters1(a) else {
                    break;
                };
                let luid = adapter.GetDesc1().map_err(win("adapter"))?.AdapterLuid;
                if (luid.HighPart, luid.LowPart) != (self.dev.luid.HighPart, self.dev.luid.LowPart)
                {
                    continue;
                }
                for o in 0.. {
                    let Ok(out) = adapter.EnumOutputs(o) else {
                        break;
                    };
                    let n = out.GetDesc().map_err(win("output"))?.DeviceName;
                    if String::from_utf16_lossy(&n).trim_end_matches('\0') == self.name {
                        found = Some(out);
                        break 'adapters;
                    }
                }
            }
            found.ok_or_else(|| Error(format!("{} is not on the encoder's GPU", self.name)))?
        };
        // SAFETY: a live output and the encoder's device, on the same adapter.
        let dup = unsafe {
            // `DuplicateOutput1` needs a per-monitor DPI aware process (DXGI_ERROR_UNSUPPORTED
            // otherwise); the older call gives BGRA8 too.
            let first = match output.cast::<IDXGIOutput5>() {
                Ok(o5) => o5.DuplicateOutput1(&self.dev.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM]),
                Err(e) => Err(e),
            };
            match first {
                Err(e) if !refused_for_now(e.code()) => output
                    .cast::<IDXGIOutput1>()
                    .map_err(win("IDXGIOutput1"))?
                    .DuplicateOutput(&self.dev.device),
                r => r,
            }
        };
        let dup = match dup {
            Ok(d) => d,
            Err(e) if refused_for_now(e.code()) => return Ok(false),
            Err(e) => return Err(Error(format!("duplicating {}: {e}", self.name))),
        };
        // SAFETY: a live duplication.
        let mode = unsafe { dup.GetDesc() }.ModeDesc;
        // shortcut: a monitor turned to portrait is refused like any other size change; rotation
        // support waits until a tablet asks for portrait.
        if (mode.Width, mode.Height) != (self.width, self.height) {
            return Err(Error(format!(
                "{} is {}x{}, the stream {}x{}",
                self.name, mode.Width, mode.Height, self.width, self.height
            )));
        }
        (self.dup, self.fresh) = (Some(dup), true);
        Ok(true)
    }

    /// Drops the duplication and takes a new one (the old goes first: DXGI allows one per
    /// output and device). `Unavailable` while refused.
    fn duplicate_again(&mut self) -> Result<Tick, Error> {
        (self.dup, self.input) = (None, None);
        if self.duplicate()? {
            return Ok(Tick::Idle);
        }
        self.retry_at = Instant::now() + RETRY;
        Ok(Tick::Unavailable)
    }

    /// Lets DXGI have the picture back.
    fn release(&mut self) {
        if self.held.take().is_some() {
            self.release_frame();
        }
    }

    /// Releases the frame acquired on `dup`. If that fails (access is being lost), DXGI may
    /// still count the frame as held and refuse the next acquire with INVALID_CALL (#130); a
    /// new duplication, taken by the next [`Capture::next`], holds nothing.
    fn release_frame(&mut self) {
        let Some(dup) = &self.dup else { return };
        // SAFETY: a frame acquired on this duplication and not released yet.
        if unsafe { dup.ReleaseFrame() }.is_err() {
            (self.dup, self.input) = (None, None);
        }
    }

    /// Test only: forgets the held picture without releasing it, as a lost `ReleaseFrame` does.
    #[cfg(test)]
    pub(crate) fn forget_frame(&mut self) {
        self.held = None;
    }

    /// Updates `pointer` from one acquired frame's information.
    fn pointer(
        &mut self,
        dup: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        p: &mut Pointer,
    ) {
        if info.PointerShapeBufferSize > 0 {
            let (mut needed, mut shape) = (0, DXGI_OUTDUPL_POINTER_SHAPE_INFO::default());
            // SAFETY: the buffer is SHAPE_BUFFER bytes long and that size is passed; a larger
            // shape fails the call and is skipped.
            let got = unsafe {
                dup.GetFramePointerShape(
                    SHAPE_BUFFER as u32,
                    self.shape_buf.as_mut_ptr().cast(),
                    &mut needed,
                    &mut shape,
                )
            };
            let info = ShapeInfo {
                kind: shape.Type,
                width: shape.Width,
                height: shape.Height,
                pitch: shape.Pitch,
                hotspot_x: shape.HotSpot.x.max(0) as u32,
                hotspot_y: shape.HotSpot.y.max(0) as u32,
            };
            let len = (needed as usize).min(SHAPE_BUFFER);
            if got.is_ok() && cursor::to_rgba(&info, &self.shape_buf[..len], &mut p.shape) {
                p.shape_changed = true;
            }
        }
        // 0: the pointer did not change in this frame.
        if info.LastMouseUpdateTime != 0 {
            let pos = info.PointerPosition;
            // DXGI gives the shape's top-left corner; the protocol wants the hotspot.
            let x = pos.Position.x.saturating_add(i32::from(p.shape.hotspot_x));
            let y = pos.Position.y.saturating_add(i32::from(p.shape.hotspot_y));
            let visible = pos.Visible.as_bool();
            if (x, y, visible) != (p.x, p.y, p.visible) {
                (p.x, p.y, p.visible, p.moved) = (x, y, visible, true);
            }
        }
    }

    /// Converts `texture`, the held picture, into our NV12 target, on the GPU.
    fn convert(&mut self, texture: &ID3D11Texture2D) -> Result<(), Error> {
        let same = matches!(&self.input, Some((t, _)) if t.as_raw() == texture.as_raw());
        if !same {
            let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPIV {
                        MipSlice: 0,
                        ArraySlice: 0,
                    },
                },
            };
            let mut view = None;
            // SAFETY: a live texture of this device; out-pointer to a local.
            unsafe {
                self.vdev.CreateVideoProcessorInputView(
                    texture,
                    &self.vp_enum,
                    &desc,
                    Some(&mut view),
                )
            }
            .map_err(win("video processor input view"))?;
            self.input = Some((texture.clone(), view.ok_or(Error("no input view".into()))?));
        }
        let view = &self.input.as_ref().expect("set above").1;
        let stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(view.clone())),
            ..Default::default()
        };
        let streams = [stream];
        // SAFETY: live views of this device; one progressive stream, no past or future frames.
        let res = unsafe {
            self.vctx
                .VideoProcessorBlt(&self.vp, &self.out_view, 0, &streams)
        };
        let [mut stream] = streams;
        // SAFETY: the reference taken by `view.clone()` above, released once.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        res.map_err(win("BGRA to NV12"))
    }
}

/// Whether a failed `AcquireNextFrame` calls for a new duplication (else capture fails).
/// ACCESS_LOST: a desktop switch (the secure desktop) or a mode change. INVALID_CALL: DXGI
/// counts a frame as held that we released, after a `ReleaseFrame` that failed as access went
/// (#130). A new duplication holds nothing, so INVALID_CALL on one that gave no frame yet is a
/// real fault, not that.
fn duplicate_again_on(code: windows::core::HRESULT, fresh: bool) -> bool {
    code == DXGI_ERROR_ACCESS_LOST || (code == DXGI_ERROR_INVALID_CALL && !fresh)
}

/// Errors that mean "not now" (the secure desktop, another session on the console, too many
/// duplications), not "never".
fn refused_for_now(code: windows::core::HRESULT) -> bool {
    [
        E_ACCESSDENIED,
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
        DXGI_ERROR_SESSION_DISCONNECTED,
    ]
    .contains(&code)
}

impl Capture for Dda {
    type Surface = Surface;

    fn next(&mut self, timeout: Duration, pointer: &mut Pointer) -> Result<Tick, Error> {
        // A picture the encoder never took (it failed first) is still converted: its retry
        // encodes the newest picture.
        if let Some(texture) = self.held.clone() {
            let converted = self.convert(&texture);
            self.release();
            converted?;
        }
        if self.dup.is_none() {
            let wait = self.retry_at.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait.min(timeout));
                return Ok(Tick::Unavailable);
            }
            if !self.duplicate()? {
                self.retry_at = Instant::now() + RETRY;
                return Ok(Tick::Unavailable);
            }
        }
        let dup = self.dup.clone().expect("duplicated above");
        let (mut info, mut res) = (DXGI_OUTDUPL_FRAME_INFO::default(), None::<IDXGIResource>);
        let ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: out-pointers to locals; the previous frame was released above.
        match unsafe { dup.AcquireNextFrame(ms, &mut info, &mut res) } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(Tick::Idle),
            Err(e) if duplicate_again_on(e.code(), self.fresh) => {
                drop(dup);
                return self.duplicate_again();
            }
            Err(e) => return Err(Error(format!("AcquireNextFrame: {e}"))),
        }
        self.fresh = false;
        self.pointer(&dup, &info, pointer);
        let picture = info.LastPresentTime != 0 && info.TotalMetadataBufferSize != 0;
        match res.map(|r| r.cast::<ID3D11Texture2D>()) {
            // A new picture with something dirty in it: held until `fill` converts it.
            Some(Ok(texture)) if picture => {
                self.held = Some(texture);
                Ok(Tick::Frame)
            }
            // Only the pointer changed, or nothing is dirty.
            _ => {
                self.release_frame();
                Ok(Tick::Idle)
            }
        }
    }

    fn fill(&mut self, s: &Surface) -> Result<(), Error> {
        // A new picture is converted once; a keyframe on a still screen reuses the last one.
        if let Some(texture) = self.held.clone() {
            let converted = self.convert(&texture);
            self.release();
            converted?;
        }
        // SAFETY: both NV12, the same size, on this device; `s.index` is a slice of the
        // encoder's pool array with one mip level.
        unsafe {
            self.dev
                .context
                .CopySubresourceRegion(&s.texture, s.index, 0, 0, 0, &self.nv12, 0, None)
        };
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_UNSUPPORTED};

    #[test]
    fn only_a_lost_or_out_of_step_duplication_is_taken_again() {
        for fresh in [false, true] {
            assert!(duplicate_again_on(DXGI_ERROR_ACCESS_LOST, fresh));
        }
        assert!(duplicate_again_on(DXGI_ERROR_INVALID_CALL, false));
        assert!(
            !duplicate_again_on(DXGI_ERROR_INVALID_CALL, true),
            "a new duplication holds no frame: INVALID_CALL there is a real fault"
        );
        assert!(!duplicate_again_on(E_ACCESSDENIED, false));
    }

    /// "Not now" pauses the picture until the UAC or PIN prompt goes; anything else ends the
    /// stream, and the client reconnects.
    #[test]
    fn the_secure_desktop_is_waited_out_and_a_lost_gpu_is_not() {
        for wait in [
            E_ACCESSDENIED,
            DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
            DXGI_ERROR_SESSION_DISCONNECTED,
        ] {
            assert!(refused_for_now(wait), "{wait:?}");
        }
        for fail in [DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_UNSUPPORTED] {
            assert!(!refused_for_now(fail), "{fail:?}");
        }
    }
}
