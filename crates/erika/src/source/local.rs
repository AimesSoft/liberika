//! Positional reads keep a stable file identity for a demuxer and leave the
//! seek cursor alone when an Android host shares a descriptor with a player.

use std::{
    borrow::Cow,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use super::{ByteRange, MediaSource, Result, SourceError};

fn io_error(error: io::Error) -> SourceError {
    SourceError::Io(error.to_string())
}

/// Open lazily to preserve the URI constructor's behavior. Subsequent metadata
/// queries and reads refer to the same file, even if its pathname is replaced.
#[derive(Debug)]
pub struct LocalFileSource {
    uri: String,
    path: PathBuf,
    file: Option<BufferedFile>,
    cancelled: Option<Arc<AtomicBool>>,
}

impl LocalFileSource {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let uri = format!("file://{}", path.display());
        Ok(Self {
            uri,
            path,
            file: None,
            cancelled: None,
        })
    }

    pub(crate) fn for_scan(uri: &str, cancelled: Arc<AtomicBool>) -> Result<Self> {
        let mut source = Self::open(super::local_path_from_uri(uri))?;
        if !source.path.is_file() {
            return Err(SourceError::Unsupported(uri.to_owned()));
        }
        source.cancelled = Some(cancelled);
        Ok(source)
    }

    fn file(&mut self) -> Result<&mut BufferedFile> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            return Err(SourceError::Cancelled);
        }
        match &mut self.file {
            Some(file) => Ok(file),
            slot @ None => {
                let file = File::open(&self.path).map_err(io_error)?;
                Ok(slot.insert(BufferedFile::new(file)))
            }
        }
    }
}

impl MediaSource for LocalFileSource {
    fn uri(&self) -> &str {
        &self.uri
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(Some(
            self.file()?.handle.metadata().map_err(io_error)?.len(),
        ))
    }

    fn read_range(&mut self, range: ByteRange) -> Result<Vec<u8>> {
        read_range(&mut self.file()?.handle, range)
    }

    fn read_chunk(&mut self, start: u64, limit: usize) -> Result<Cow<'_, [u8]>> {
        self.file()?.read_chunk(start, limit)
    }

    fn release_buffer(&mut self) {
        if let Some(file) = &mut self.file {
            file.scratch = Vec::new();
        }
    }
}

#[derive(Debug)]
struct BufferedFile {
    handle: File,
    scratch: Vec<u8>,
}

impl BufferedFile {
    fn new(handle: File) -> Self {
        Self {
            handle,
            scratch: Vec::new(),
        }
    }

    fn read_chunk(&mut self, start: u64, limit: usize) -> Result<Cow<'_, [u8]>> {
        // Large direct AVIO requests may cover a whole packet. Bound the
        // per-source allocation and let libavformat request the remainder.
        let limit = limit.min(1 << 20);
        if limit == 0 {
            return Ok(Cow::Borrowed(&[]));
        }
        if self.scratch.len() < limit {
            self.scratch.resize(limit, 0);
        }
        let n = read_at(&mut self.handle, start, &mut self.scratch[..limit]).map_err(io_error)?;
        Ok(Cow::Borrowed(&self.scratch[..n]))
    }
}

fn read_at(file: &mut File, start: u64, dst: &mut [u8]) -> io::Result<usize> {
    loop {
        #[cfg(unix)]
        let result = std::os::unix::fs::FileExt::read_at(file, dst, start);
        #[cfg(windows)]
        let result = std::os::windows::fs::FileExt::seek_read(file, dst, start);
        #[cfg(not(any(unix, windows)))]
        let result = {
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::Start(start))?;
            file.read(dst)
        };
        match result {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            other => return other,
        }
    }
}

fn read_range(file: &mut File, range: ByteRange) -> Result<Vec<u8>> {
    struct Reader<'a> {
        file: &'a mut File,
        pos: u64,
    }
    impl Read for Reader<'_> {
        fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
            let n = read_at(self.file, self.pos, dst)?;
            self.pos = self.pos.saturating_add(n as u64);
            Ok(n)
        }
    }
    let mut bytes = Vec::new();
    Reader {
        file,
        pos: range.start,
    }
    .take(range.length.unwrap_or(u64::MAX))
    .read_to_end(&mut bytes)
    .map_err(io_error)?;
    Ok(bytes)
}

#[cfg(any(target_os = "android", test))]
fn file_slice(offset: u64, length: Option<u64>, range: ByteRange) -> Result<Option<ByteRange>> {
    let length = match length {
        Some(total) if range.start >= total => return Ok(None),
        Some(total) => {
            let remaining = total - range.start;
            Some(range.length.unwrap_or(remaining).min(remaining))
        }
        None => range.length,
    };
    let start = offset.checked_add(range.start).ok_or_else(|| {
        SourceError::Io("owned descriptor seek offset overflowed u64".to_string())
    })?;
    Ok(Some(ByteRange { start, length }))
}

#[cfg(target_os = "android")]
use std::{
    collections::HashMap,
    os::fd::{AsRawFd, FromRawFd, RawFd},
    sync::{Mutex, OnceLock},
};

/// A seekable Android content descriptor owned by the media source.
///
/// The descriptor is closed automatically when this value is dropped. `offset`
/// and `length` expose an `AssetFileDescriptor` slice as a zero-based media file.
#[cfg(target_os = "android")]
#[derive(Debug)]
pub struct OwnedFileDescriptorSource {
    uri: String,
    file: BufferedFile,
    offset: u64,
    length: Option<u64>,
}

/// Keeps an Android-owned descriptor registered until a synchronous native
/// source call either adopts it or returns an error.
///
/// Dropping the registration closes the descriptor when no `MediaSource`
/// consumed it. This closes the ownership gap between JNI validation and the
/// point where playback constructs `OwnedFileDescriptorSource`.
#[cfg(target_os = "android")]
#[derive(Debug)]
pub struct AndroidOwnedFdRegistration {
    fd: RawFd,
}

#[cfg(target_os = "android")]
impl Drop for AndroidOwnedFdRegistration {
    fn drop(&mut self) {
        if let Ok(mut registry) = android_owned_fd_registry().lock() {
            let _ = registry.remove(&self.fd);
        }
    }
}

/// Registers a descriptor transferred by the Android host for one synchronous
/// native invocation. `source_from_uri` consumes the registered `File`; if the
/// invocation fails before that boundary, the returned guard closes it.
#[cfg(target_os = "android")]
pub fn register_android_owned_fd(file: File) -> Result<AndroidOwnedFdRegistration> {
    let fd = file.as_raw_fd();
    if fd < 0 {
        return Err(SourceError::InvalidFileDescriptorUri(format!(
            "negative descriptor {fd}"
        )));
    }
    let mut registry = android_owned_fd_registry()
        .lock()
        .map_err(|_| SourceError::Io("Android owned-fd registry mutex poisoned".to_string()))?;
    if registry.contains_key(&fd) {
        // The existing entry already owns this raw descriptor. Closing a second
        // File wrapper here would invalidate that entry, so discard only the
        // duplicate wrapper and preserve the original ownership.
        std::mem::forget(file);
        return Err(SourceError::InvalidFileDescriptorUri(format!(
            "descriptor {fd} is already awaiting source adoption"
        )));
    }
    registry.insert(fd, file);
    Ok(AndroidOwnedFdRegistration { fd })
}

#[cfg(target_os = "android")]
fn android_owned_fd_registry() -> &'static Mutex<HashMap<RawFd, File>> {
    static REGISTRY: OnceLock<Mutex<HashMap<RawFd, File>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(target_os = "android")]
fn take_registered_android_owned_fd(fd: RawFd) -> Option<File> {
    android_owned_fd_registry().lock().ok()?.remove(&fd)
}

#[cfg(target_os = "android")]
impl OwnedFileDescriptorSource {
    /// Takes ownership of `fd`; callers must not close or reuse it afterwards.
    ///
    /// # Safety
    ///
    /// `fd` must be a valid, uniquely-owned, seekable descriptor.
    pub unsafe fn from_owned_fd(
        fd: RawFd,
        offset: u64,
        length: Option<u64>,
        uri: impl Into<String>,
    ) -> Result<Self> {
        if fd < 0 {
            return Err(SourceError::InvalidFileDescriptorUri(format!(
                "negative descriptor {fd}"
            )));
        }
        // SAFETY: ownership is transferred by the function contract.
        let file = unsafe { File::from_raw_fd(fd) };
        Self::from_owned_file(file, offset, length, uri.into())
    }

    fn from_owned_file(file: File, offset: u64, length: Option<u64>, uri: String) -> Result<Self> {
        let metadata = file
            .metadata()
            .map_err(|error| SourceError::Io(error.to_string()))?;
        let length = length.or_else(|| metadata.len().checked_sub(offset));
        Ok(Self {
            uri,
            file: BufferedFile::new(file),
            offset,
            length,
        })
    }

    pub(super) unsafe fn open_uri(uri: &str) -> Result<Self> {
        let fd = parse_owned_fd(uri)?;
        // Safe URI dispatch may only consume descriptors registered by the JNI
        // transferred-fd contract. Never adopt a registry miss by raw number:
        // that could seize or double-close an unrelated process descriptor.
        // Direct native callers with unique ownership must use `from_owned_fd`.
        let file = take_registered_android_owned_fd(fd).ok_or_else(|| {
            SourceError::InvalidFileDescriptorUri(format!(
                "{uri} (descriptor was not explicitly transferred)"
            ))
        })?;
        let spec = parse_fd_uri(uri)?;
        Self::from_owned_file(file, spec.offset, spec.length, uri.to_string())
    }
}

#[cfg(target_os = "android")]
impl MediaSource for OwnedFileDescriptorSource {
    fn uri(&self) -> &str {
        &self.uri
    }

    fn len(&mut self) -> Result<Option<u64>> {
        Ok(self.length)
    }

    fn read_range(&mut self, range: ByteRange) -> Result<Vec<u8>> {
        let Some(range) = file_slice(self.offset, self.length, range)? else {
            return Ok(Vec::new());
        };
        read_range(&mut self.file.handle, range)
    }

    fn read_chunk(&mut self, start: u64, limit: usize) -> Result<Cow<'_, [u8]>> {
        let range = ByteRange {
            start,
            length: Some(limit as u64),
        };
        let Some(range) = file_slice(self.offset, self.length, range)? else {
            return Ok(Cow::Borrowed(&[]));
        };
        self.file
            .read_chunk(range.start, range.length.unwrap_or(limit as u64) as usize)
    }

    fn release_buffer(&mut self) {
        self.file.scratch = Vec::new();
    }
}

#[cfg(any(target_os = "android", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OwnedFdUri {
    fd: i32,
    offset: u64,
    length: Option<u64>,
}

#[cfg(any(target_os = "android", test))]
fn parse_fd_uri(uri: &str) -> Result<OwnedFdUri> {
    let body = uri
        .strip_prefix("fd://")
        .ok_or_else(|| SourceError::InvalidFileDescriptorUri(uri.to_string()))?;
    let (fd, query) = body.split_once('?').unwrap_or((body, ""));
    let fd = parse_owned_fd_value(fd, uri)?;
    let mut offset = None;
    let mut length = None;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| SourceError::InvalidFileDescriptorUri(uri.to_string()))?;
        match key {
            "offset" => {
                if offset.is_some() {
                    return Err(SourceError::InvalidFileDescriptorUri(uri.to_string()));
                }
                offset = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| SourceError::InvalidFileDescriptorUri(uri.to_string()))?,
                );
            }
            "length" => {
                if length.is_some() {
                    return Err(SourceError::InvalidFileDescriptorUri(uri.to_string()));
                }
                length = Some(if value.is_empty() || value == "-1" {
                    None
                } else {
                    Some(
                        value
                            .parse::<u64>()
                            .map_err(|_| SourceError::InvalidFileDescriptorUri(uri.to_string()))?,
                    )
                });
            }
            // Display names/URIs may be appended by the Android host for diagnostics.
            "name" | "display_uri" => {}
            _ => return Err(SourceError::InvalidFileDescriptorUri(uri.to_string())),
        }
    }
    Ok(OwnedFdUri {
        fd,
        offset: offset.unwrap_or(0),
        length: length.flatten(),
    })
}

#[cfg(target_os = "android")]
fn parse_owned_fd(uri: &str) -> Result<i32> {
    let body = uri
        .strip_prefix("fd://")
        .ok_or_else(|| SourceError::InvalidFileDescriptorUri(uri.to_string()))?;
    let fd = body.split_once(['?', '/', '#']).map_or(body, |(fd, _)| fd);
    parse_owned_fd_value(fd, uri)
}

#[cfg(any(target_os = "android", test))]
fn parse_owned_fd_value(value: &str, uri: &str) -> Result<i32> {
    value
        .parse::<i32>()
        .ok()
        .filter(|fd| *fd >= 0)
        .ok_or_else(|| SourceError::InvalidFileDescriptorUri(uri.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_fd_uri_parses_asset_slice() {
        assert_eq!(
            parse_fd_uri("fd://42?offset=4096&length=8192").unwrap(),
            OwnedFdUri {
                fd: 42,
                offset: 4096,
                length: Some(8192),
            }
        );
        assert_eq!(
            parse_fd_uri("fd://7?length=-1").unwrap(),
            OwnedFdUri {
                fd: 7,
                offset: 0,
                length: None,
            }
        );
    }

    #[test]
    fn owned_fd_uri_rejects_invalid_or_ambiguous_values() {
        for uri in [
            "fd://-1",
            "fd://not-a-number",
            "fd://3?offset=x",
            "fd://3?offset=1&offset=2",
            "fd://3?unknown=1",
        ] {
            assert!(matches!(
                parse_fd_uri(uri),
                Err(SourceError::InvalidFileDescriptorUri(_))
            ));
        }
    }

    #[cfg(target_os = "android")]
    #[test]
    fn unregistered_owned_fd_uri_cannot_adopt_a_numeric_descriptor() {
        let error = unsafe { OwnedFileDescriptorSource::open_uri("fd://2147483647") }
            .expect_err("an unregistered descriptor must be rejected");
        assert!(matches!(
            error,
            SourceError::InvalidFileDescriptorUri(message)
                if message.contains("not explicitly transferred")
        ));
    }

    #[test]
    fn descriptor_range_respects_offset_end_and_overflow() {
        let wanted = ByteRange {
            start: 3,
            length: Some(64),
        };
        assert_eq!(
            file_slice(21, Some(5), wanted).unwrap(),
            Some(ByteRange {
                start: 24,
                length: Some(2)
            })
        );
        assert_eq!(file_slice(21, Some(3), wanted).unwrap(), None);
        assert_eq!(
            file_slice(21, None, wanted).unwrap(),
            Some(ByteRange {
                start: 24,
                length: Some(64)
            })
        );
        assert!(file_slice(u64::MAX, None, wanted).is_err());
    }

    #[test]
    fn reads_stay_on_the_opened_file_and_reuse_storage() {
        let path = std::env::temp_dir().join(format!("erika-opened-{}.bin", std::process::id()));
        let other = path.with_extension("renamed");
        std::fs::write(&path, b"abcdef").unwrap();
        let mut source = LocalFileSource::open(&path).unwrap();
        assert_eq!(&*source.read_chunk(4, 4).unwrap(), b"ef");
        let first = source.file().unwrap().scratch.as_ptr();
        std::fs::rename(&path, &other).unwrap();
        std::fs::write(&path, b"new").unwrap();
        assert_eq!(source.len().unwrap(), Some(6));
        assert_eq!(&*source.read_chunk(1, 4).unwrap(), b"bcde");
        assert!(source.read_chunk(6, 4).unwrap().is_empty());
        assert_eq!(source.file().unwrap().scratch.as_ptr(), first);
        source.release_buffer();
        assert_eq!(source.file().unwrap().scratch.capacity(), 0);
        assert_eq!(
            source.read_range(ByteRange::suffix_from(2)).unwrap(),
            b"cdef"
        );
        assert_eq!(
            LocalFileSource::open(&path)
                .unwrap()
                .read_range(ByteRange::suffix_from(0))
                .unwrap(),
            b"new"
        );
        drop(source);
        std::fs::remove_file(&other).unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn file_reads_leave_a_shared_descriptor_cursor_unchanged() {
        use std::io::{Seek, SeekFrom};
        let path = crate::test_manifest_dir().join("testdata/playback/playback-fixture.mkv");
        let mut source = LocalFileSource::open(&path).unwrap();
        let mut duplicate = source.file().unwrap().handle.try_clone().unwrap();
        duplicate.seek(SeekFrom::Start(7)).unwrap();
        let buf = source.read_chunk(2, 8).unwrap().into_owned();
        assert_eq!(buf.len(), 8);
        assert_eq!(
            source
                .read_range(ByteRange {
                    start: 2,
                    length: Some(8)
                })
                .unwrap(),
            buf
        );
        assert_eq!(duplicate.stream_position().unwrap(), 7);
    }
}
