//! The four native software layouts go straight to the upload kernels.
//! Other CPU formats use FFmpeg's frame API. A renderer owns one conversion
//! graph and one aligned destination. Neither object holds a decoder frame.
use super::{Frame, MatrixCoefficients, sys};
use std::ptr::NonNull;

/// A dynamic swscale context, also used for the two frame export paths.
pub(crate) struct SwsContext(NonNull<sys::SwsContext>);

// SAFETY: swscale has no thread affinity. We own the context, use it only
// through &mut self, and the frame API completes all slices before returning.
unsafe impl Send for SwsContext {}

impl SwsContext {
    pub(crate) fn new(flags: sys::SwsFlags, threads: i32) -> Option<Self> {
        let mut context = NonNull::new(unsafe { sys::sws_alloc_context() })?;
        // SAFETY: fresh, exclusive context. Do not initialize it in legacy
        // mode: the graph must track per-frame changes to the colour tags.
        unsafe {
            context.as_mut().flags = flags as _;
            context.as_mut().threads = threads;
        }
        Some(Self(context))
    }

    /// # Safety
    /// Both frames must be valid video frames with distinct backing storage.
    /// The caller owns all buffers until this call completes.
    pub(crate) unsafe fn scale(&mut self, dst: *mut sys::AVFrame, src: *const sys::AVFrame) -> i32 {
        unsafe { sys::sws_scale_frame(self.0.as_ptr(), dst, src) }
    }
}

impl Drop for SwsContext {
    fn drop(&mut self) {
        unsafe { sys::sws_free_context(&mut self.0.as_ptr()) };
    }
}

struct Conversion {
    context: SwsContext,
    output: Frame,
}

#[derive(Default)]
pub(crate) struct SoftwareScaler {
    conversion: Option<Conversion>,
}

impl SoftwareScaler {
    pub(crate) fn clear(&mut self) {
        self.conversion = None;
    }

    #[cfg(any(feature = "wgpu", target_vendor = "apple", target_os = "windows", test))]
    pub(crate) fn buffer_bytes(&self) -> u64 {
        self.conversion.as_ref().map_or(0, |state| {
            // av_frame_get_buffer allocated the destination. Count each of
            // its AVBufferRefs, including padding, once.
            let frame = unsafe { &*state.output.ptr };
            frame
                .buf
                .iter()
                .filter_map(|p| unsafe { p.as_ref() })
                .map(|buffer| buffer.size as u64)
                .sum()
        })
    }

    pub(crate) fn prepare<'a>(&'a mut self, input: &'a Frame) -> Option<&'a Frame> {
        if input.native_planar_format().is_some() {
            if self.conversion.is_some() {
                self.clear();
            }
            return Some(input);
        }
        let src = unsafe { &*input.ptr };
        let descriptor = checked_descriptor(src)?;
        let rgb = descriptor.flags
            & (sys::AV_PIX_FMT_FLAG_RGB | sys::AV_PIX_FMT_FLAG_PAL | sys::AV_PIX_FMT_FLAG_BAYER)
                as u64
            != 0;
        let space = if rgb {
            // Match the matrix used by the shader when it reconstructs RGB.
            match input.matrix_coefficients().resolve(input.color_primaries()) {
                MatrixCoefficients::Bt601 => sys::AVColorSpace_AVCOL_SPC_SMPTE170M,
                MatrixCoefficients::Bt2020NonConstantLuminance => {
                    sys::AVColorSpace_AVCOL_SPC_BT2020_NCL
                }
                _ => sys::AVColorSpace_AVCOL_SPC_BT709,
            }
        } else {
            src.colorspace
        };
        let high_depth = descriptor.comp[..descriptor.nb_components as usize]
            .iter()
            .any(|c| c.depth > 8);
        if high_depth {
            // FFmpeg 8's unscaled planarToP01xWrapper visits width/2
            // chroma pairs (missing the last one at odd widths). Above
            // 10 bits it also shifts source precision into P010 padding.
            // Request three 10-bit planes for these layouts and let our
            // normal upload kernels pack all ceil(width/2) pairs.
            let planar_420 = descriptor.log2_chroma_w == 1
                && descriptor.log2_chroma_h == 1
                && descriptor.comp[1].plane != descriptor.comp[2].plane;
            let target = if planar_420 {
                sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE
            } else {
                sys::AVPixelFormat_AV_PIX_FMT_P010LE
            };
            if self.convert(input, target, space).is_some() {
                return Some(&self.conversion.as_ref()?.output);
            }
        }
        // Preserve the 8-bit fallback when 10-bit output is unsupported.
        self.convert(input, sys::AVPixelFormat_AV_PIX_FMT_NV12, space)?;
        Some(&self.conversion.as_ref()?.output)
    }

    fn convert(
        &mut self,
        input: &Frame,
        format: sys::AVPixelFormat,
        space: sys::AVColorSpace,
    ) -> Option<()> {
        let src = unsafe { &*input.ptr };
        if self.conversion.as_ref().is_none_or(|state| {
            let dst = unsafe { &*state.output.ptr };
            (dst.width, dst.height, dst.format) != (src.width, src.height, format)
        }) {
            self.clear();
            let output = Frame::alloc(input.time_base).ok()?;
            // SAFETY: private frame with a checked extent. Preallocating
            // prevents swscale from aliasing even a no-op source.
            unsafe {
                (*output.ptr).width = src.width;
                (*output.ptr).height = src.height;
                (*output.ptr).format = format;
                if sys::av_frame_get_buffer(output.ptr, 64) < 0 {
                    return None;
                }
            }
            let context = SwsContext::new(
                sys::SwsFlags_SWS_BILINEAR,
                worker_count(src.width, src.height),
            )?;
            self.conversion = Some(Conversion { context, output });
        }
        let state = self.conversion.as_mut()?;
        let dst = unsafe { &mut *state.output.ptr };
        dst.colorspace = space;
        dst.color_primaries = src.color_primaries;
        dst.color_trc = src.color_trc;
        dst.chroma_location = src.chroma_location;
        dst.flags =
            src.flags & (sys::AV_FRAME_FLAG_INTERLACED | sys::AV_FRAME_FLAG_TOP_FIELD_FIRST) as i32;
        // The renderer resolves unspecified YUV range to limited. swscale
        // treats RGB inputs as full and performs any needed range conversion.
        dst.color_range = if src.color_range == sys::AVColorRange_AVCOL_RANGE_JPEG {
            sys::AVColorRange_AVCOL_RANGE_JPEG
        } else {
            sys::AVColorRange_AVCOL_RANGE_MPEG
        };
        // SAFETY: the source remains borrowed and the private, fully
        // allocated destination cannot alias it or a previous upload.
        (unsafe { state.context.scale(dst, src) } >= 0).then_some(())
    }
}

fn worker_count(width: i32, height: i32) -> i32 {
    // Bound CPU use alongside the decoder. Small frames do not justify
    // slice dispatch; large frames get at most four workers.
    let pixels = i64::from(width) * i64::from(height);
    let desired = (pixels / (960 * 540)).clamp(1, 4) as usize;
    if desired == 1 {
        return 1;
    }
    std::thread::available_parallelism().map_or(1, |n| desired.min(n.get()) as i32)
}

fn checked_descriptor(src: &sys::AVFrame) -> Option<&'static sys::AVPixFmtDescriptor> {
    // SAFETY: FFmpeg returns a static descriptor or null for invalid formats.
    let desc = unsafe { sys::av_pix_fmt_desc_get(src.format).as_ref()? };
    if desc.flags & sys::AV_PIX_FMT_FLAG_HWACCEL as u64 != 0
        || !src.hw_frames_ctx.is_null()
        || src.width <= 0
        || src.height <= 0
        || (src.flags & sys::AV_FRAME_FLAG_INTERLACED as i32 != 0 && src.height < 2)
    {
        return None;
    }
    let mut min_pitch = [0i32; 4];
    // A null luma pointer is a setup-only request to sws_scale_frame, which
    // can succeed without producing an image. Validate every required plane,
    // including the separate zero-stride palette, before reusing output.
    unsafe {
        if sys::av_image_check_size(src.width as u32, src.height as u32, 0, std::ptr::null_mut())
            < 0
            || sys::av_image_fill_linesizes(min_pitch.as_mut_ptr(), src.format, src.width) < 0
        {
            return None;
        }
    }
    for (i, pitch) in min_pitch.into_iter().enumerate() {
        if pitch > 0 && (src.data[i].is_null() || src.linesize[i].checked_abs()? < pitch) {
            return None;
        }
    }
    if desc.flags & sys::AV_PIX_FMT_FLAG_PAL as u64 != 0 && src.data[1].is_null() {
        return None;
    }
    Some(desc)
}
