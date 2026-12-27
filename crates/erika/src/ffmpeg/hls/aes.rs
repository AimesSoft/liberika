//! FFmpeg passes AES-128 segments to io_open as crypto+https://…,
//! with the key and per-segment IV in the options. Its crypto URLProtocol
//! would reopen the inner URL outside Erika. Use libavutil on the bytes
//! returned by the same scoped HTTP source as clear segments instead.
use super::*;

pub(super) struct Segment {
    pub source: Box<dyn MediaSource>,
    pub base: u64,
    pub key: [u8; 16],
    pub iv: [u8; 16],
}

fn invalid() -> SourceError {
    SourceError::Io("invalid HLS AES-128 segment".into())
}

impl MediaSource for Segment {
    fn uri(&self) -> &str {
        self.source.uri()
    }

    fn release_buffer(&mut self) {
        self.source.release_buffer();
    }

    fn len(&mut self) -> crate::source::Result<Option<u64>> {
        // The ciphertext size includes padding, not known until the last block.
        Ok(None)
    }

    fn read_range(&mut self, range: ByteRange) -> crate::source::Result<Vec<u8>> {
        let count = range
            .length
            .unwrap_or(u64::MAX)
            .min(CustomAvio::BUFFER_SIZE as u64) as usize;
        let skip = (range.start % 16) as usize;
        let block = range.start - skip as u64;
        // A random access CBC read uses the preceding ciphertext block as
        // its IV. One byte of lookahead distinguishes EOF from a short read.
        let prefix = if block == 0 { 0 } else { 16 };
        let start = self.base.checked_add(block - prefix).ok_or_else(invalid)?;
        let wanted = prefix as usize + (skip + count).next_multiple_of(16) + 1;
        let mut buf = Vec::new();
        while buf.len() < wanted {
            let bytes = self.source.read_range(ByteRange {
                start: start.checked_add(buf.len() as u64).ok_or_else(invalid)?,
                length: Some((wanted - buf.len()) as u64),
            })?;
            if bytes.is_empty() {
                break;
            }
            buf.extend_from_slice(&bytes);
        }
        let eof = buf.len() < wanted;
        if !eof {
            buf.pop();
        }
        if !buf.len().is_multiple_of(16) || buf.len() < prefix as usize {
            return Err(invalid());
        }
        let (previous, data) = buf.split_at_mut(prefix as usize);
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let mut iv = self.iv;
        if !previous.is_empty() {
            iv.copy_from_slice(previous);
        }
        // av_aes_crypt supports in-place CBC. data contains complete blocks
        // bounded by the AVIO buffer size plus one alignment block.
        unsafe {
            let aes = sys::av_aes_alloc();
            if aes.is_null() {
                return Err(SourceError::Io("av_aes_alloc failed".into()));
            }
            if sys::av_aes_init(aes, self.key.as_ptr(), 128, 1) < 0 {
                sys::av_free(aes.cast());
                return Err(invalid());
            }
            let ptr = data.as_mut_ptr();
            sys::av_aes_crypt(
                aes,
                ptr,
                ptr,
                (data.len() / 16) as c_int,
                iv.as_mut_ptr(),
                1,
            );
            sys::av_free(aes.cast());
        }
        let mut end = data.len();
        if eof {
            let padding = data[end - 1] as usize;
            if !(1..=16).contains(&padding)
                || !data[end - padding..].iter().all(|&b| b as usize == padding)
            {
                return Err(invalid());
            }
            end -= padding;
        }
        Ok(data[skip.min(end)..end.min(skip + count)].to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // OpenSSL AES-128-CBC ciphertext of "0123456789abcdef0123456789abcdefhello".
    const CIPHER: [u8; 48] = [
        0xeb, 0x9e, 0x5b, 0xa4, 0x1b, 0x90, 0x2d, 0xb8, 0x25, 0x29, 0x82, 0xaa, 0x1a, 0x23, 0xf4,
        0xbe, 0x91, 0x67, 0x65, 0xb2, 0x9c, 0xa3, 0xa2, 0xe2, 0x72, 0x8e, 0x43, 0x2e, 0x67, 0x0f,
        0x49, 0x6d, 0x23, 0xe8, 0x67, 0x97, 0x1c, 0x32, 0x56, 0xa1, 0x14, 0x77, 0x35, 0xb9, 0xf3,
        0x6a, 0x56, 0xa9,
    ];

    struct ShortReads(Vec<u8>);
    impl MediaSource for ShortReads {
        fn uri(&self) -> &str {
            "https://example.invalid/part.ts"
        }
        fn len(&mut self) -> crate::source::Result<Option<u64>> {
            Ok(None)
        }
        fn read_range(&mut self, range: ByteRange) -> crate::source::Result<Vec<u8>> {
            let bytes = self.0.get(range.start as usize..).unwrap_or_default();
            Ok(bytes[..bytes.len().min(range.length.unwrap().min(7) as usize)].to_vec())
        }
    }

    fn segment(cipher: &[u8]) -> Segment {
        let mut bytes = vec![0; 13];
        bytes.extend_from_slice(cipher);
        Segment {
            source: Box::new(ShortReads(bytes)),
            base: 13,
            key: std::array::from_fn(|i| i as u8),
            iv: std::array::from_fn(|i| 16 + i as u8),
        }
    }

    #[test]
    fn hls_aes_reads_unaligned_ranges_and_removes_only_final_padding() {
        let mut input = segment(&CIPHER);
        let data = b"0123456789abcdef0123456789abcdefhello";
        for start in 0..=data.len() {
            for length in [1, 15, 16, 17, 128] {
                let bytes = input
                    .read_range(ByteRange {
                        start: start as u64,
                        length: Some(length as u64),
                    })
                    .unwrap();
                assert_eq!(bytes, &data[start..data.len().min(start + length)]);
            }
        }
    }

    #[test]
    fn hls_aes_rejects_truncation_and_invalid_padding() {
        let mut bad = CIPHER;
        bad[31] ^= 11;
        for invalid in [&CIPHER[..47], &bad[..]] {
            assert!(
                segment(invalid)
                    .read_range(ByteRange::suffix_from(0))
                    .is_err()
            );
        }
    }
}
