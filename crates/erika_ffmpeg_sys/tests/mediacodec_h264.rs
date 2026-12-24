//! Exercise the bundled bitstream filter without requiring an Android codec.
//! A three-byte IDR prefix after the parameter sets stalls some MediaCodec
//! implementations even though the same decoder accepts a four-byte prefix.
#![cfg(erika_xtask_ffmpeg)]

use erika_ffmpeg_sys::*;
use std::ffi::CStr;

const DEFAULT: &CStr = c"h264_mp4toannexb";
const MEDIACODEC: &CStr = c"h264_mp4toannexb=long_start_codes=1";

struct Filter {
    context: *mut AVBSFContext,
    packet: *mut AVPacket,
}

impl Drop for Filter {
    fn drop(&mut self) {
        // SAFETY: the FFmpeg frees accept null and release the buffers owned by
        // the context and packet, including any packet held by the filter.
        unsafe {
            av_packet_free(&mut self.packet);
            av_bsf_free(&mut self.context);
        }
    }
}

fn convert(name: &CStr, config: &[u8], input: &[u8]) -> Vec<u8> {
    // SAFETY: the fresh context and packet are owned by Filter. FFmpeg
    // requires padded, av_malloc-compatible extradata. A successful send
    // clears the packet for reuse by receive. Copy the result before Drop.
    unsafe {
        let mut filter = Filter {
            context: std::ptr::null_mut(),
            packet: av_packet_alloc(),
        };
        assert!(!filter.packet.is_null());
        assert_eq!(av_bsf_list_parse_str(name.as_ptr(), &mut filter.context), 0);
        let params = &mut *(*filter.context).par_in;
        params.codec_type = AVMediaType_AVMEDIA_TYPE_VIDEO;
        params.codec_id = AVCodecID_AV_CODEC_ID_H264;
        if !config.is_empty() {
            let capacity = config.len() + AV_INPUT_BUFFER_PADDING_SIZE as usize;
            params.extradata = av_mallocz(capacity).cast();
            assert!(!params.extradata.is_null());
            params.extradata_size = config.len().try_into().unwrap();
            std::ptr::copy_nonoverlapping(config.as_ptr(), params.extradata, config.len());
        }
        assert_eq!(av_bsf_init(filter.context), 0);
        let packet = filter.packet;
        assert_eq!(av_new_packet(packet, input.len().try_into().unwrap()), 0);
        std::ptr::copy_nonoverlapping(input.as_ptr(), (*packet).data, input.len());
        (*packet).pts = 42000;
        assert_eq!(av_bsf_send_packet(filter.context, packet), 0);
        assert_eq!(av_bsf_receive_packet(filter.context, packet), 0);
        assert_eq!((*packet).pts, 42000);
        assert!((*packet).size > 0);
        std::slice::from_raw_parts((*packet).data, (*packet).size as usize).to_vec()
    }
}

#[test]
fn converted_access_units_use_long_prefixes_only_for_mediacodec() {
    // Minimal avcC with an SPS and a PPS. The BSF only needs NAL boundaries.
    let mut config = [1, 66, 0, 30, 255, 225, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2];
    let sets = [0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
    for length in [1usize, 2, 4] {
        config[4] = 0xfc | (length as u8 - 1);
        let mut input = Vec::new();
        for nal in [[0x65, 0x80], [0x65, 0x40]] {
            input.extend_from_slice(&2u32.to_be_bytes()[4 - length..]);
            input.extend(nal);
        }
        let mut mobile = sets.to_vec();
        mobile.extend([0, 0, 0, 1, 0x65, 0x80, 0, 0, 0, 1, 0x65, 0x40]);
        let mut standard = sets.to_vec();
        standard.extend([0, 0, 1, 0x65, 0x80, 0, 0, 1, 0x65, 0x40]);
        assert_eq!(convert(MEDIACODEC, &config, &input), mobile);
        assert_eq!(convert(DEFAULT, &config, &input), standard);
    }
}

#[test]
fn existing_annex_b_packets_are_forwarded_unchanged() {
    let annex_b = [0, 0, 0, 1, 0x67, 1, 0, 0, 1, 0x68, 2, 0, 0, 1, 0x65, 0x80];
    assert_eq!(convert(MEDIACODEC, &[], &annex_b), annex_b);
}
