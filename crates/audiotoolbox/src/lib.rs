#![allow(clippy::missing_safety_doc, non_snake_case)]

pub mod augraph;
pub mod queue;
pub mod sound;

use std::ffi::c_void;

/// A component must be discoverable and instantiable through CoreAudio.
/// Its built-in registry cannot yet service guest factories.
pub unsafe extern "C" fn AudioComponentRegister(
    _description: *const coreaudio::ComponentDescription,
    _name: *const c_void,
    _version: u32,
    _factory: *const c_void,
) -> *mut c_void {
    std::ptr::null_mut()
}

exports::exports! {
    functions {
        "AudioComponentRegister" => AudioComponentRegister,
    }
    groups { augraph, queue, sound, file }
}

pub mod file {
    use super::queue::Format;
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::sync::{Arc, Mutex};

    const SUCCESS: i32 = 0;
    const PARAM_ERR: i32 = -50;
    const NOT_OPEN: i32 = -38;
    const EOF: i32 = -39;
    const BUSY: i32 = -47;
    const UNSUPPORTED_TYPE: i32 = i32::from_be_bytes(*b"typ?");
    const UNSUPPORTED_DATA: i32 = i32::from_be_bytes(*b"fmt?");
    const INVALID_FILE: i32 = i32::from_be_bytes(*b"dta?");
    const UNSUPPORTED_PROPERTY: i32 = i32::from_be_bytes(*b"pty?");
    const BAD_PROPERTY_SIZE: i32 = i32::from_be_bytes(*b"!siz");
    const WAVE: u32 = u32::from_be_bytes(*b"WAVE");
    const LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const FLOAT: u32 = 1;
    const SIGNED_INTEGER: u32 = 1 << 2;
    const PACKED: u32 = 1 << 3;
    const WAVE_PCM: u16 = 1;
    const WAVE_FLOAT: u16 = 3;

    pub type Read = unsafe extern "C" fn(*mut c_void, i64, u32, *mut c_void, *mut u32) -> i32;
    pub type GetSize = unsafe extern "C" fn(*mut c_void) -> i64;

    struct Source {
        cookie: usize,
        read: Read,
    }

    impl Source {
        fn read_exact(&self, pos: i64, bytes: &mut [u8]) -> Result<(), i32> {
            unsafe { self.read_into(pos, bytes.as_mut_ptr(), bytes.len() as u32) }
        }

        unsafe fn read_into(
            &self,
            mut pos: i64,
            mut dest: *mut u8,
            mut remaining: u32,
        ) -> Result<(), i32> {
            while remaining != 0 {
                let mut actual = 0;
                // SAFETY: the client keeps its cookie live through AudioFileClose.
                let status = unsafe {
                    darwin::call_as_darwin!((self.read)(
                        self.cookie as *mut c_void,
                        pos,
                        remaining,
                        dest.cast(),
                        &mut actual
                    ))
                };
                if status != SUCCESS && status != EOF {
                    return Err(status);
                }
                if actual == 0 || actual > remaining {
                    return Err(INVALID_FILE);
                }
                remaining -= actual;
                dest = unsafe { dest.add(actual as usize) };
                pos += i64::from(actual);
                if status == EOF && remaining != 0 {
                    return Err(INVALID_FILE);
                }
            }
            Ok(())
        }
    }

    struct File {
        source: Source,
        format: Format,
        data_offset: i64,
        data_size: u64,
    }

    fn wave_format(bytes: &[u8; 16]) -> Result<Format, i32> {
        let tag = u16::from_le_bytes([bytes[0], bytes[1]]);
        let channels = u32::from(u16::from_le_bytes([bytes[2], bytes[3]]));
        let rate = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
        let byte_rate = u32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let frame = u32::from(u16::from_le_bytes([bytes[12], bytes[13]]));
        let bits = u32::from(u16::from_le_bytes([bytes[14], bytes[15]]));
        let flags = match (tag, bits) {
            (WAVE_PCM, 8) => PACKED,
            (WAVE_PCM, 16 | 24 | 32) => PACKED | SIGNED_INTEGER,
            (WAVE_FLOAT, 32 | 64) => PACKED | FLOAT,
            _ => return Err(UNSUPPORTED_DATA),
        };
        if rate == 0
            || channels == 0
            || frame != channels * (bits / 8)
            || frame.checked_mul(rate) != Some(byte_rate)
        {
            return Err(INVALID_FILE);
        }
        Ok(Format {
            sample_rate: f64::from(rate),
            format_id: LINEAR_PCM,
            format_flags: flags,
            bytes_per_packet: frame,
            frames_per_packet: 1,
            bytes_per_frame: frame,
            channels_per_frame: channels,
            bits_per_channel: bits,
            reserved: 0,
        })
    }

    fn open_wave(source: Source, size: i64) -> Result<File, i32> {
        let mut header = [0; 12];
        if size < header.len() as i64 {
            return Err(UNSUPPORTED_TYPE);
        }
        source.read_exact(0, &mut header)?;
        if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" {
            return Err(UNSUPPORTED_TYPE);
        }
        let end = 8 + i64::from(u32::from_le_bytes(header[4..8].try_into().unwrap()));
        if end > size {
            return Err(INVALID_FILE);
        }
        let mut format = None;
        let mut pos = header.len() as i64;
        let mut chunk = [0; 8];
        while pos + chunk.len() as i64 <= end {
            source.read_exact(pos, &mut chunk)?;
            let len = i64::from(u32::from_le_bytes(chunk[4..].try_into().unwrap()));
            // RIFF chunks start on even byte boundaries, so an odd one owns a
            // pad byte that must also lie inside the file.
            let padded = len + (len & 1);
            pos += chunk.len() as i64;
            if pos + padded > end {
                return Err(INVALID_FILE);
            }
            match &chunk[..4] {
                b"fmt " => {
                    let mut bytes = [0; 16];
                    if len < bytes.len() as i64 || format.is_some() {
                        return Err(INVALID_FILE);
                    }
                    source.read_exact(pos, &mut bytes)?;
                    format = Some(wave_format(&bytes)?);
                }
                b"data" => {
                    let format = format.ok_or(INVALID_FILE)?;
                    if len % i64::from(format.bytes_per_packet) != 0 {
                        return Err(INVALID_FILE);
                    }
                    return Ok(File {
                        source,
                        format,
                        data_offset: pos,
                        data_size: len as u64,
                    });
                }
                _ => {}
            }
            pos += padded;
        }
        Err(INVALID_FILE)
    }

    static FILES: Mutex<BTreeMap<usize, Arc<File>>> = Mutex::new(BTreeMap::new());

    fn file_for(handle: *mut c_void) -> Option<Arc<File>> {
        FILES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(handle as usize))
            .cloned()
    }

    pub unsafe extern "C" fn AudioFileOpenWithCallbacks(
        cookie: *mut c_void,
        read: Option<Read>,
        _write: *const c_void,
        size: Option<GetSize>,
        _set_size: *const c_void,
        _hint: u32,
        out: *mut *mut c_void,
    ) -> i32 {
        if out.is_null() {
            return PARAM_ERR;
        }
        unsafe { *out = std::ptr::null_mut() };
        let (Some(read), Some(size)) = (read, size) else {
            return PARAM_ERR;
        };
        let source = Source {
            cookie: cookie as usize,
            read,
        };
        let length = unsafe { darwin::call_as_darwin!(size(cookie)) };
        let file = match open_wave(source, length) {
            Ok(file) => Arc::new(file),
            Err(status) => return status,
        };
        let handle = Arc::as_ptr(&file) as *mut c_void;
        FILES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(handle as usize, file);
        unsafe { *out = handle };
        SUCCESS
    }

    pub unsafe extern "C" fn AudioFileClose(handle: *mut c_void) -> i32 {
        let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
        let key = handle as usize;
        let Some(file) = files.get(&key) else {
            return NOT_OPEN;
        };
        // A reentrant close must not let the client free a live callback cookie.
        if Arc::strong_count(file) != 1 {
            return BUSY;
        }
        files.remove(&key);
        SUCCESS
    }

    impl File {
        fn packet_count(&self) -> u64 {
            self.data_size / u64::from(self.format.bytes_per_packet)
        }

        // A null destination queries the size without copying a value.
        unsafe fn property(&self, id: u32, capacity: u32, dest: *mut c_void) -> Result<u32, i32> {
            macro_rules! give {
                ($value:expr) => {{
                    let value = $value;
                    let size = std::mem::size_of_val(&value) as u32;
                    if !dest.is_null() {
                        if capacity < size {
                            return Err(BAD_PROPERTY_SIZE);
                        }
                        unsafe { std::ptr::write_unaligned(dest.cast(), value) };
                    }
                    Ok(size)
                }};
            }
            match &id.to_be_bytes() {
                b"ffmt" => give!(WAVE),
                b"dfmt" => give!(self.format),
                b"bcnt" => give!(self.data_size),
                b"pcnt" => give!(self.packet_count()),
                b"psze" | b"pkub" => give!(self.format.bytes_per_packet),
                b"doff" => give!(self.data_offset),
                b"edur" => give!(self.packet_count() as f64 / self.format.sample_rate),
                _ => Err(UNSUPPORTED_PROPERTY),
            }
        }
    }

    pub unsafe extern "C" fn AudioFileGetPropertyInfo(
        handle: *mut c_void,
        id: u32,
        size: *mut u32,
        writable: *mut u32,
    ) -> i32 {
        let Some(file) = file_for(handle) else {
            return NOT_OPEN;
        };
        match unsafe { file.property(id, 0, std::ptr::null_mut()) } {
            Ok(bytes) => {
                unsafe {
                    if !size.is_null() {
                        *size = bytes;
                    }
                    if !writable.is_null() {
                        *writable = 0;
                    }
                }
                SUCCESS
            }
            Err(status) => status,
        }
    }

    pub unsafe extern "C" fn AudioFileGetProperty(
        handle: *mut c_void,
        id: u32,
        size: *mut u32,
        dest: *mut c_void,
    ) -> i32 {
        if size.is_null() || dest.is_null() {
            return PARAM_ERR;
        }
        let Some(file) = file_for(handle) else {
            return NOT_OPEN;
        };
        match unsafe { file.property(id, *size, dest) } {
            Ok(bytes) => {
                unsafe { *size = bytes };
                SUCCESS
            }
            Err(status) => status,
        }
    }

    // Constant-rate PCM does not use packet descriptions.
    pub unsafe extern "C" fn AudioFileReadPacketData(
        handle: *mut c_void,
        _cache: u8,
        bytes: *mut u32,
        _descriptions: *mut c_void,
        start: i64,
        packets: *mut u32,
        dest: *mut c_void,
    ) -> i32 {
        if bytes.is_null() || packets.is_null() || dest.is_null() || start < 0 {
            return PARAM_ERR;
        }
        let Some(file) = file_for(handle) else {
            return NOT_OPEN;
        };
        let frame = file.format.bytes_per_packet;
        let capacity = unsafe { (*packets).min(*bytes / frame) };
        unsafe {
            *packets = 0;
            *bytes = 0;
        }
        if capacity == 0 {
            return SUCCESS;
        }
        let available = file.packet_count().saturating_sub(start as u64);
        let count = u64::from(capacity).min(available) as u32;
        if count == 0 {
            return EOF;
        }
        let pos = file.data_offset + start * i64::from(frame);
        let length = count * frame;
        if let Err(status) = unsafe { file.source.read_into(pos, dest.cast(), length) } {
            return status;
        }
        unsafe {
            *packets = count;
            *bytes = length;
        }
        if count < capacity { EOF } else { SUCCESS }
    }

    exports::exports! {
        functions {
            "AudioFileOpenWithCallbacks" => AudioFileOpenWithCallbacks,
            "AudioFileClose" => AudioFileClose,
            "AudioFileGetPropertyInfo" => AudioFileGetPropertyInfo,
            "AudioFileGetProperty" => AudioFileGetProperty,
            "AudioFileReadPacketData" => AudioFileReadPacketData,
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::ptr::{null, null_mut};

        // Two signed 16-bit frames, mono, 8000 Hz.
        const WAVE_BYTES: &[u8] = b"RIFF\x28\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x04\0\0\0abcd";

        unsafe extern "C" fn size(cookie: *mut c_void) -> i64 {
            unsafe { &*cookie.cast::<Vec<u8>>() }.len() as i64
        }

        unsafe extern "C" fn read(
            cookie: *mut c_void,
            pos: i64,
            count: u32,
            dest: *mut c_void,
            actual: *mut u32,
        ) -> i32 {
            let source = unsafe { &*cookie.cast::<Vec<u8>>() };
            let Some(bytes) = source.get(pos as usize..) else {
                return EOF;
            };
            let n = bytes.len().min(count as usize).min(3);
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), dest.cast(), n);
                *actual = n as u32;
            }
            SUCCESS
        }

        #[test]
        fn short_callback_reads_preserve_packet_offsets_and_capacity() {
            let mut wave = WAVE_BYTES.to_vec();
            let mut file = null_mut();
            unsafe {
                assert_eq!(
                    AudioFileOpenWithCallbacks(
                        std::ptr::from_mut(&mut wave).cast(),
                        Some(read),
                        null(),
                        Some(size),
                        null(),
                        0,
                        &mut file
                    ),
                    SUCCESS
                );
                let mut dest = [0u8; 3];
                let (mut bytes, mut packets) = (3, 2);
                assert_eq!(
                    AudioFileReadPacketData(
                        file,
                        0,
                        &mut bytes,
                        null_mut(),
                        1,
                        &mut packets,
                        dest.as_mut_ptr().cast()
                    ),
                    SUCCESS
                );
                assert_eq!((bytes, packets), (2, 1));
                assert_eq!(&dest, b"cd\0");
                assert_eq!(AudioFileClose(file), SUCCESS);
                assert_eq!(AudioFileClose(file), NOT_OPEN);
            }
        }

        #[test]
        fn wave_properties_report_exact_sizes_and_reject_truncation() {
            let mut wave = WAVE_BYTES.to_vec();
            let mut file = null_mut();
            let id = u32::from_be_bytes(*b"dfmt");
            let mut bytes = 0;
            unsafe {
                assert_eq!(
                    AudioFileOpenWithCallbacks(
                        std::ptr::from_mut(&mut wave).cast(),
                        Some(read),
                        null(),
                        Some(size),
                        null(),
                        0,
                        &mut file
                    ),
                    SUCCESS
                );
                assert_eq!(
                    AudioFileGetPropertyInfo(file, id, &mut bytes, null_mut()),
                    SUCCESS
                );
                assert_eq!(bytes, 40);
                let mut format = std::mem::MaybeUninit::<Format>::uninit();
                let dest = format.as_mut_ptr().cast();
                assert_eq!(
                    AudioFileGetProperty(file, id, &mut (bytes - 1), dest),
                    BAD_PROPERTY_SIZE
                );
                assert_eq!(AudioFileGetProperty(file, id, &mut bytes, dest), SUCCESS);
                assert_eq!(format.assume_init().sample_rate, 8000.0);
                assert_eq!(AudioFileClose(file), SUCCESS);
                wave.pop();
                assert_eq!(
                    AudioFileOpenWithCallbacks(
                        std::ptr::from_mut(&mut wave).cast(),
                        Some(read),
                        null(),
                        Some(size),
                        null(),
                        0,
                        &mut file
                    ),
                    INVALID_FILE
                );
                assert!(file.is_null());
            }
        }

        fn fmt_chunk() -> &'static [u8] {
            &WAVE_BYTES[12..36]
        }
        const DATA_CHUNK: &[u8] = b"data\x04\0\0\0abcd";

        fn riff(body: &[u8]) -> Vec<u8> {
            let mut bytes = b"RIFF".to_vec();
            bytes.extend(((body.len() + 4) as u32).to_le_bytes());
            bytes.extend(b"WAVE");
            bytes.extend(body);
            bytes
        }

        /// Open `wave`, answering the status and the file's data offset.
        fn open(wave: &mut Vec<u8>) -> (i32, Option<u64>) {
            let mut file = null_mut();
            unsafe {
                let status = AudioFileOpenWithCallbacks(
                    std::ptr::from_mut(wave).cast(),
                    Some(read),
                    null(),
                    Some(size),
                    null(),
                    0,
                    &mut file,
                );
                let offset = file_for(file).map(|f| f.data_offset as u64);
                if status == SUCCESS {
                    assert_eq!(AudioFileClose(file), SUCCESS);
                }
                (status, offset)
            }
        }

        #[test]
        fn an_odd_length_chunk_is_skipped_with_its_pad_byte() {
            let body = [fmt_chunk(), b"junk\x03\0\0\0xyz\0", DATA_CHUNK].concat();
            let (status, offset) = open(&mut riff(&body));
            assert_eq!(status, SUCCESS);
            // "WAVE", fmt, the padded junk chunk, then the data header.
            assert_eq!(offset, Some(12 + 24 + 12 + 8));
        }

        #[test]
        fn an_odd_length_chunk_without_its_pad_byte_is_rejected() {
            let body = [fmt_chunk(), b"junk\x03\0\0\0xyz", DATA_CHUNK].concat();
            assert_eq!(open(&mut riff(&body)).0, INVALID_FILE);
        }

        #[test]
        fn a_data_chunk_past_the_end_of_the_file_is_rejected() {
            let mut truncated = riff(&[fmt_chunk(), DATA_CHUNK].concat());
            truncated.truncate(truncated.len() - 2);
            assert_eq!(open(&mut truncated).0, INVALID_FILE);
        }
    }
}
