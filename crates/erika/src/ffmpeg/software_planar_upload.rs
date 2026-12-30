//! Validated views of FFmpeg's software 4:2:0 planes. Each row may have a
//! different pitch from its visible width. Never expose padding as Rust bytes.
use super::{Frame, PhantomData, PlanarFrame, PlanarPixelFormat, slice, sys};

pub(crate) struct StridedPlane<'a> {
    ptr: *const u8,
    stride: usize,
    row_bytes: usize,
    rows: usize,
    span: usize,
    _frame: PhantomData<&'a Frame>,
}

impl<'a> StridedPlane<'a> {
    fn from_frame(frame: &'a Frame, plane: usize, row_bytes: usize, rows: usize) -> Option<Self> {
        let raw = unsafe { &*frame.ptr };
        let ptr = raw.data[plane] as *const u8;
        let stride = usize::try_from(raw.linesize[plane]).ok()?;
        let span = rows
            .checked_sub(1)?
            .checked_mul(stride)?
            .checked_add(row_bytes)?;
        if ptr.is_null() || row_bytes == 0 || stride < row_bytes || span > isize::MAX as usize {
            return None;
        }
        (ptr as usize).checked_add(span)?;
        Some(Self {
            ptr,
            stride,
            row_bytes,
            rows,
            span,
            _frame: PhantomData,
        })
    }

    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    pub(crate) fn as_ptr(&self) -> *const u8 {
        self.ptr
    }
    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    pub(crate) fn stride(&self) -> usize {
        self.stride
    }

    fn packed<'b>(&self, target: &'b mut Vec<u8>, borrow: bool) -> Option<&'b [u8]>
    where
        'a: 'b,
    {
        if borrow && self.stride == self.row_bytes {
            // SAFETY: the AVFrame owns this contiguous span for 'a. There
            // are no gaps or trailing padding in the returned view.
            *target = Vec::new();
            return Some(unsafe { slice::from_raw_parts(self.ptr, self.span) });
        }
        let len = self.row_bytes.checked_mul(self.rows)?;
        if target.len() != len {
            target.clear();
            target.try_reserve_exact(len).ok()?;
            for row in 0..self.rows {
                target.extend_from_slice(self.visible_row(row)?);
            }
        } else {
            for (row, dst) in target.chunks_exact_mut(self.row_bytes).enumerate() {
                dst.copy_from_slice(self.visible_row(row)?);
            }
        }
        Some(target)
    }

    pub(crate) fn visible_row(&self, row: usize) -> Option<&[u8]> {
        let offset = row.checked_mul(self.stride)?;
        if row >= self.rows || offset.checked_add(self.row_bytes)? > self.span {
            return None;
        }
        // Only visible bytes form a Rust slice. Decoder row padding need
        // not be initialized and is never covered by a &[u8].
        Some(unsafe { slice::from_raw_parts(self.ptr.add(offset), self.row_bytes) })
    }
}

pub(crate) struct SoftwareYuv420pUpload<'a> {
    width: usize,
    height: usize,
    y: StridedPlane<'a>,
    u: StridedPlane<'a>,
    v: StridedPlane<'a>,
}

impl SoftwareYuv420pUpload<'_> {
    #[cfg(any(
        target_os = "windows",
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    pub(crate) fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    #[cfg(any(
        target_os = "windows",
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    pub(crate) fn luma(&self) -> &StridedPlane<'_> {
        &self.y
    }

    pub(crate) fn write_chroma_into(&self, uv: &mut [u8], uv_pitch: usize) -> Option<()> {
        let cw = self.width.div_ceil(2);
        let uv_row_bytes = cw.checked_mul(2)?;
        if uv_pitch < uv_row_bytes || uv_pitch.checked_mul(self.height.div_ceil(2))? != uv.len() {
            return None;
        }
        for (row, dst) in uv.chunks_exact_mut(uv_pitch).enumerate() {
            let (u, v) = (self.u.visible_row(row)?, self.v.visible_row(row)?);
            // Equal-length iterators avoid two dynamic bounds checks per
            // sample and let LLVM vectorize the interleaved stores.
            for ((&cb, &cr), pair) in u.iter().zip(v).zip(dst[..uv_row_bytes].chunks_exact_mut(2)) {
                pair.copy_from_slice(&[cb, cr]);
            }
        }
        Some(())
    }
}

impl Frame {
    pub(crate) fn software_yuv420p_upload(&self) -> Option<SoftwareYuv420pUpload<'_>> {
        if self.raw_pixel_format() != sys::AVPixelFormat_AV_PIX_FMT_YUV420P {
            return None;
        }
        let (width, height) = (self.width() as usize, self.height() as usize);
        if width == 0 || height == 0 {
            return None;
        }
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let y = StridedPlane::from_frame(self, 0, width, height)?;
        let u = StridedPlane::from_frame(self, 1, cw, ch)?;
        let v = StridedPlane::from_frame(self, 2, cw, ch)?;
        Some(SoftwareYuv420pUpload {
            width,
            height,
            y,
            u,
            v,
        })
    }
}

pub(crate) struct SoftwareP010Upload<'a> {
    width: usize,
    height: usize,
    y: StridedPlane<'a>,
    u: StridedPlane<'a>,
    v: StridedPlane<'a>,
}

impl SoftwareP010Upload<'_> {
    #[cfg(any(
        target_os = "windows",
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    pub(crate) fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn luma(&self) -> &StridedPlane<'_> {
        &self.y
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn write_d3d11_chroma(&self, output: &mut Vec<u8>) -> Option<()> {
        let pitch = self.width.div_ceil(2).checked_mul(4)?;
        let len = pitch.checked_mul(self.height.div_ceil(2))?;
        self.write_chroma(resize(output, len)?, pitch)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn write_mapped_d3d11_chroma(
        &self,
        output: &mut [std::mem::MaybeUninit<u8>],
        pitch: usize,
    ) -> Option<()> {
        let row_bytes = self.width.div_ceil(2).checked_mul(4)?;
        let rows = self.height.div_ceil(2);
        let span = rows
            .checked_sub(1)?
            .checked_mul(pitch)?
            .checked_add(row_bytes)?;
        if pitch < row_bytes || span != output.len() {
            return None;
        }
        for (row, dst) in output.chunks_mut(pitch).enumerate() {
            super::p010::chroma_row_write_only(
                self.u.visible_row(row)?,
                self.v.visible_row(row)?,
                &mut dst[..row_bytes],
            );
        }
        Some(())
    }

    pub(crate) fn write_into(
        &self,
        y: &mut [u8],
        y_pitch: usize,
        uv: &mut [u8],
        uv_pitch: usize,
    ) -> Option<()> {
        let y_row_bytes = self.width.checked_mul(2)?;
        let uv_row_bytes = self.width.div_ceil(2).checked_mul(4)?;
        let ch = self.height.div_ceil(2);
        // Check the entire destination before writing either plane. The
        // caller initializes the backing memory before creating these slices.
        if y_pitch < y_row_bytes
            || uv_pitch < uv_row_bytes
            || y_pitch.checked_mul(self.height)? != y.len()
            || uv_pitch.checked_mul(ch)? != uv.len()
        {
            return None;
        }
        for (row, dst) in y.chunks_exact_mut(y_pitch).enumerate() {
            super::p010::luma_row(self.y.visible_row(row)?, &mut dst[..y_row_bytes]);
        }
        self.write_chroma(uv, uv_pitch)
    }

    fn write_chroma(&self, uv: &mut [u8], uv_pitch: usize) -> Option<()> {
        let uv_row_bytes = self.width.div_ceil(2).checked_mul(4)?;
        for (row, dst) in uv.chunks_exact_mut(uv_pitch).enumerate() {
            super::p010::chroma_row(
                self.u.visible_row(row)?,
                self.v.visible_row(row)?,
                &mut dst[..uv_row_bytes],
            );
        }
        Some(())
    }
}

impl Frame {
    pub(crate) fn software_p010_upload(&self) -> Option<SoftwareP010Upload<'_>> {
        if self.raw_pixel_format() != sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE {
            return None;
        }
        let (width, height) = (self.width() as usize, self.height() as usize);
        if width == 0 || height == 0 {
            return None;
        }
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        // All three source planes are checked before any GPU allocation
        // or destination write; each slice later covers visible bytes only.
        let y = StridedPlane::from_frame(self, 0, width.checked_mul(2)?, height)?;
        let u = StridedPlane::from_frame(self, 1, cw.checked_mul(2)?, ch)?;
        let v = StridedPlane::from_frame(self, 2, cw.checked_mul(2)?, ch)?;
        Some(SoftwareP010Upload {
            width,
            height,
            y,
            u,
            v,
        })
    }
}

#[cfg(target_vendor = "apple")]
enum Chroma<'a> {
    Borrowed(StridedPlane<'a>),
    Packed(Vec<u8>),
}

#[cfg(target_vendor = "apple")]
pub(crate) struct SoftwareBiplanarUpload<'a> {
    pub(crate) format: PlanarPixelFormat,
    width: usize,
    height: usize,
    luma: StridedPlane<'a>,
    chroma: Chroma<'a>,
}

#[cfg(target_vendor = "apple")]
impl SoftwareBiplanarUpload<'_> {
    pub(crate) fn dimensions(&self) -> (usize, usize) {
        (self.width, self.height)
    }
    pub(crate) fn luma(&self) -> &StridedPlane<'_> {
        &self.luma
    }
    pub(crate) fn chroma_parts(&self) -> (*const u8, usize) {
        match &self.chroma {
            Chroma::Borrowed(plane) => (plane.as_ptr(), plane.stride()),
            Chroma::Packed(bytes) => (bytes.as_ptr(), bytes.len() / self.height.div_ceil(2)),
        }
    }
}

impl Frame {
    pub(crate) fn is_8bit_420_software(&self) -> bool {
        matches!(
            self.raw_pixel_format(),
            sys::AVPixelFormat_AV_PIX_FMT_YUV420P | sys::AVPixelFormat_AV_PIX_FMT_NV12
        )
    }

    #[cfg(target_vendor = "apple")]
    pub(crate) fn software_biplanar_upload(&self) -> Option<SoftwareBiplanarUpload<'_>> {
        let format = self.native_planar_format()?;
        let sample = match self.raw_pixel_format() {
            sys::AVPixelFormat_AV_PIX_FMT_NV12 | sys::AVPixelFormat_AV_PIX_FMT_YUV420P => 1,
            sys::AVPixelFormat_AV_PIX_FMT_P010LE => 2,
            _ => return None,
        };
        let (width, height) = (self.width() as usize, self.height() as usize);
        let (cw, ch) = (width.div_ceil(2), height.div_ceil(2));
        let uv_row_bytes = cw.checked_mul(2 * sample)?;
        let uv_len = uv_row_bytes.checked_mul(ch)?;
        let luma = StridedPlane::from_frame(self, 0, width.checked_mul(sample)?, height)?;
        if !luma.stride().is_multiple_of(sample) {
            // Metal's pitch must be a whole number of texels. The packed
            // conversion still handles valid pixel data with an odd pitch.
            return None;
        }
        let chroma = if self.raw_pixel_format() == sys::AVPixelFormat_AV_PIX_FMT_YUV420P {
            let upload = self.software_yuv420p_upload()?;
            let mut bytes = vec![0; uv_len];
            upload.write_chroma_into(&mut bytes, uv_row_bytes)?;
            Chroma::Packed(bytes)
        } else {
            let uv = StridedPlane::from_frame(self, 1, uv_row_bytes, ch)?;
            if uv.stride().is_multiple_of(2 * sample) {
                Chroma::Borrowed(uv)
            } else {
                let mut bytes = Vec::with_capacity(uv_len);
                for row in 0..ch {
                    bytes.extend_from_slice(uv.visible_row(row)?);
                }
                Chroma::Packed(bytes)
            }
        };
        Some(SoftwareBiplanarUpload {
            format,
            width,
            height,
            luma,
            chroma,
        })
    }
}

/// Either tightly packed decoder memory or a slice of renderer-owned scratch.
/// Both borrows last only until the synchronous upload returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PlanarView<'a> {
    pub format: PlanarPixelFormat,
    pub width: u32,
    pub height: u32,
    pub luma: &'a [u8],
    pub chroma: &'a [u8],
}

impl<'a> From<&'a PlanarFrame> for PlanarView<'a> {
    fn from(frame: &'a PlanarFrame) -> Self {
        Self {
            format: frame.format,
            width: frame.width,
            height: frame.height,
            luma: &frame.luma,
            chroma: &frame.chroma,
        }
    }
}

fn resize(storage: &mut Vec<u8>, len: usize) -> Option<&mut [u8]> {
    storage
        .try_reserve_exact(len.saturating_sub(storage.len()))
        .ok()?;
    storage.resize(len, 0);
    Some(storage)
}

impl Frame {
    pub(super) fn native_planar_format(&self) -> Option<PlanarPixelFormat> {
        match self.raw_pixel_format() {
            sys::AVPixelFormat_AV_PIX_FMT_NV12 | sys::AVPixelFormat_AV_PIX_FMT_YUV420P => {
                Some(PlanarPixelFormat::Nv12)
            }
            sys::AVPixelFormat_AV_PIX_FMT_P010LE | sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE => {
                Some(PlanarPixelFormat::P010)
            }
            _ => None,
        }
    }

    /// The public conversion path always owns every visible byte. The same
    /// validation and row kernels serve renderer scratch and owned outputs.
    pub(crate) fn write_planar_frame(&self, output: &mut PlanarFrame) -> Option<()> {
        self.prepare_planes(output, false).map(|_| ())
    }

    #[cfg(feature = "wgpu")]
    pub(crate) fn upload_planes<'a>(
        &'a self,
        scratch: &'a mut PlanarFrame,
    ) -> Option<PlanarView<'a>> {
        if (scratch.width, scratch.height) != (self.width(), self.height()) {
            *scratch = PlanarFrame::empty();
        }
        self.prepare_planes(scratch, true)
    }

    fn prepare_planes<'a>(
        &'a self,
        output: &'a mut PlanarFrame,
        borrow: bool,
    ) -> Option<PlanarView<'a>> {
        let width = self.width() as usize;
        let height = self.height() as usize;
        if width == 0 || height == 0 {
            return None;
        }
        let format = self.raw_pixel_format();
        let packed = self.native_planar_format()?;
        let sample = if packed == PlanarPixelFormat::P010 {
            2
        } else {
            1
        };
        let y_pitch = width.checked_mul(sample)?;
        let uv_pitch = width.div_ceil(2).checked_mul(2 * sample)?;
        let uv_rows = height.div_ceil(2);
        let y_len = y_pitch.checked_mul(height)?;
        let uv_len = uv_pitch.checked_mul(uv_rows)?;

        // Check all pointers and source pitches before modifying either plane.
        let (luma, chroma) = match format {
            sys::AVPixelFormat_AV_PIX_FMT_YUV420P => {
                let upload = self.software_yuv420p_upload()?;
                let uv = resize(&mut output.chroma, uv_len)?;
                upload.write_chroma_into(uv, uv_pitch)?;
                (upload.y.packed(&mut output.luma, borrow)?, &*uv)
            }
            sys::AVPixelFormat_AV_PIX_FMT_YUV420P10LE => {
                let upload = self.software_p010_upload()?;
                let y = resize(&mut output.luma, y_len)?;
                let uv = resize(&mut output.chroma, uv_len)?;
                upload.write_into(y, y_pitch, uv, uv_pitch)?;
                (&*y, &*uv)
            }
            _ => {
                let y = StridedPlane::from_frame(self, 0, y_pitch, height)?;
                let uv = StridedPlane::from_frame(self, 1, uv_pitch, uv_rows)?;
                (
                    y.packed(&mut output.luma, borrow)?,
                    uv.packed(&mut output.chroma, borrow)?,
                )
            }
        };
        output.width = self.width();
        output.height = self.height();
        output.format = packed;
        Some(PlanarView {
            format: packed,
            width: output.width,
            height: output.height,
            luma,
            chroma,
        })
    }
}

#[cfg(test)]
mod tests;
