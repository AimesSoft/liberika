//! Native ownership for the TS index shared with the browser demuxer.
use super::{FormatContext, Packet, sys};
use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::time::Duration;

unsafe extern "C" {
    fn erika_transport_create(format: *mut sys::AVFormatContext, require_idr: c_int)
    -> *mut c_void;
    fn erika_transport_free(index: *mut c_void);
    fn erika_transport_observe(index: *mut c_void, packet: *const sys::AVPacket);
    fn erika_transport_seek(index: *mut c_void, video: c_int, position_us: i64) -> c_int;
    fn erika_transport_keyframe(index: *const c_void, video: c_int, position_us: i64) -> i64;
}

pub(super) struct Index(NonNull<c_void>);

impl FormatContext {
    pub(super) fn init_transport(&mut self) {
        // The input lives at a stable address. FormatContext drops the index
        // before closing that input. Other containers allocate nothing.
        self.transport = NonNull::new(unsafe { erika_transport_create(self.ptr, 0) }).map(Index);
    }

    pub(super) fn observe_transport_packet(&mut self, packet: &Packet) {
        if let Some(index) = &self.transport
            && packet.is_key()
        {
            // Observe the original timestamps before Packet normalizes them.
            unsafe { erika_transport_observe(index.0.as_ptr(), packet.ptr) };
        }
    }

    pub(super) fn transport_seek(&mut self, stream: i32, target: i64) -> i32 {
        self.transport.as_mut().map_or(0, |index| unsafe {
            erika_transport_seek(index.0.as_ptr(), stream, target)
        })
    }

    pub(super) fn transport_keyframe(&self, stream: i32, target: i64) -> Option<Duration> {
        let index = self.transport.as_ref()?;
        let time = unsafe { erika_transport_keyframe(index.0.as_ptr(), stream, target) };
        (time != i64::MIN).then(|| Duration::from_micros(time.max(0) as u64))
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        unsafe { erika_transport_free(self.0.as_ptr()) };
    }
}
