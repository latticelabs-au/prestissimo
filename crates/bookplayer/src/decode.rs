//! One track through a Media Foundation source reader: 32-bit float PCM at the track's own
//! sample rate and channel count, with seeking that lands on the exact frame asked for.

use windows::core::{GUID, HSTRING};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantClear, PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Variant::{VT_I8, VT_UI8};

use crate::error::{is_url, source_error, Error, ErrorKind};
use crate::win::ensure_com;
use crate::Format;

const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const HNS: f64 = 10_000_000.0;

/// How the reader's output samples are stored, before they become floats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sample {
    F32,
    F64,
    U8,
    I16,
    I24,
    I32,
}

/// A run of decoded audio.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Track time of the first frame, in seconds.
    pub time: f64,
    /// Interleaved 32-bit float frames in `format`.
    pub samples: Vec<f32>,
    pub format: Format,
}

impl Block {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.format.channels.max(1) as usize
    }

    /// Length in seconds.
    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.format.sample_rate as f64
    }
}

/// A track's decoder. Every method blocks: opening and reading an https source waits on the
/// network (seconds when the server is slow). Use it from a worker thread.
///
/// A `Decoder` may move between threads. It uses COM in the multithreaded apartment and sets it up
/// on each thread that calls it, unless the thread already chose a single-threaded apartment.
pub struct Decoder {
    reader: IMFSourceReader,
    format: Format,
    sample: Sample,
    duration: Option<f64>,
    /// After a seek: frames before this track time are dropped.
    trim_to: Option<f64>,
    ended: bool,
    url: bool,
}

// SAFETY: the source reader lives in the multithreaded apartment, where any thread may call it;
// the decoder is used by one thread at a time (it is not Sync).
unsafe impl Send for Decoder {}

impl Decoder {
    /// Opens a track: an https URL (any auth token in its query string) or a local file path.
    /// Blocks until Media Foundation has read enough to know the format.
    pub fn open(source: &str) -> Result<Decoder, Error> {
        if !ensure_com() {
            return Err(Error::new(ErrorKind::Unsupported, "Media Foundation is not available on this PC."));
        }
        let url = is_url(source);
        let src = source.trim();
        if src.is_empty() {
            return Err(Error::new(ErrorKind::InvalidInput, "The track has no source."));
        }
        // SAFETY: plain COM calls on a reader this function owns.
        unsafe {
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(src), None::<&IMFAttributes>)
                .map_err(|e| source_error(&e, url))?;
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader.SetStreamSelection(AUDIO, true).map_err(|e| {
                Error::new(ErrorKind::Unsupported, "This file has no audio Windows can play.").with_code(e.code().0)
            })?;
            set_float_output(&reader)?;
            let (format, sample) = current_format(&reader)?;
            let duration = read_duration(&reader);
            Ok(Decoder { reader, format, sample, duration, trim_to: None, ended: false, url })
        }
    }

    /// The format of the blocks [`Decoder::read`] returns. It can change mid-track (rarely: some
    /// AAC streams switch rate after the first frames); each block carries its own.
    pub fn format(&self) -> Format {
        self.format
    }

    /// The track's length as the file states it, in seconds, when it does.
    pub fn duration(&self) -> Option<f64> {
        self.duration
    }

    /// Moves to `seconds` of track time. The next block starts at that exact frame when the
    /// format can seek to it, or at the nearest point after it.
    pub fn seek(&mut self, seconds: f64) -> Result<(), Error> {
        let t = if seconds.is_finite() { seconds.max(0.0) } else { 0.0 };
        if let Some(d) = self.duration {
            if t >= d {
                self.ended = true;
                self.trim_to = None;
                return Ok(());
            }
        }
        let pv = PROPVARIANT {
            Anonymous: PROPVARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(PROPVARIANT_0_0 {
                    vt: VT_I8,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: PROPVARIANT_0_0_0 { hVal: (t * HNS).round() as i64 },
                }),
            },
        };
        // SAFETY: GUID_NULL selects 100-nanosecond units; a VT_I8 variant owns nothing to free.
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &pv) }.map_err(|e| source_error(&e, self.url))?;
        self.trim_to = Some(t);
        self.ended = false;
        Ok(())
    }

    /// The next block, or `None` at the end of the track. Blocks while the source reads and
    /// decodes.
    pub fn read(&mut self) -> Result<Option<Block>, Error> {
        if self.ended {
            return Ok(None);
        }
        loop {
            let mut flags = 0u32;
            let mut stamp = 0i64;
            let mut sample: Option<IMFSample> = None;
            // SAFETY: a synchronous read; the out pointers are valid locals.
            unsafe {
                self.reader.ReadSample(AUDIO, 0, None, Some(&mut flags), Some(&mut stamp), Some(&mut sample))
            }
            .map_err(|e| source_error(&e, self.url))?;
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(Error::new(ErrorKind::Other, "The file could not be read."));
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                // SAFETY: plain COM calls on the reader this decoder owns.
                let (format, kind) = unsafe { current_format(&self.reader) }?;
                self.format = format;
                self.sample = kind;
            }
            let end = flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0;
            if let Some(sample) = sample {
                let samples = self.convert(&sample)?;
                if let Some(block) = self.trim(stamp as f64 / HNS, samples) {
                    self.ended = end;
                    return Ok(Some(block));
                }
            }
            if end {
                self.ended = true;
                return Ok(None);
            }
        }
    }

    /// Drops what lies before a seek target; `None` when the whole block does.
    fn trim(&mut self, time: f64, mut samples: Vec<f32>) -> Option<Block> {
        let ch = self.format.channels.max(1) as usize;
        let rate = self.format.sample_rate as f64;
        let frames = samples.len() / ch;
        if frames == 0 {
            return None;
        }
        let mut time = time;
        if let Some(target) = self.trim_to {
            let end = time + frames as f64 / rate;
            if end <= target + 0.5 / rate {
                return None;
            }
            self.trim_to = None;
            let skip = ((target - time) * rate).round();
            if skip >= 1.0 {
                let skip = (skip as usize).min(frames);
                samples.drain(..skip * ch);
                time += skip as f64 / rate;
            }
        }
        Some(Block { time, samples, format: self.format })
    }

    fn convert(&self, sample: &IMFSample) -> Result<Vec<f32>, Error> {
        let bad = |e: windows::core::Error| source_error(&e, self.url);
        // SAFETY: the buffer is locked while its bytes are read and unlocked on every path.
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer().map_err(bad)?;
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut ptr, None, Some(&mut len)).map_err(bad)?;
            let bytes = if ptr.is_null() { &[][..] } else { std::slice::from_raw_parts(ptr, len as usize) };
            let out = to_f32(bytes, self.sample);
            let _ = buffer.Unlock();
            Ok(out)
        }
    }
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder").field("format", &self.format).field("duration", &self.duration).finish()
    }
}

fn to_f32(bytes: &[u8], sample: Sample) -> Vec<f32> {
    match sample {
        Sample::F32 => bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect(),
        Sample::F64 => bytes
            .chunks_exact(8)
            .map(|b| f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]) as f32)
            .collect(),
        Sample::U8 => bytes.iter().map(|&b| (b as f32 - 128.0) / 128.0).collect(),
        Sample::I16 => bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect(),
        Sample::I24 => bytes
            .chunks_exact(3)
            .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0)
            .collect(),
        Sample::I32 => bytes
            .chunks_exact(4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0)
            .collect(),
    }
}

/// Asks for 32-bit float output at the native rate and channels (the source reader puts in the
/// decoder and any converter), falling back to integer PCM, which is converted here.
unsafe fn set_float_output(reader: &IMFSourceReader) -> Result<(), Error> {
    let unsupported = |e: windows::core::Error| {
        Error::new(ErrorKind::Unsupported, "Windows cannot decode this file.").with_code(e.code().0)
    };
    unsafe {
        let mt = MFCreateMediaType().map_err(unsupported)?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(unsupported)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).map_err(unsupported)?;
        if reader.SetCurrentMediaType(AUDIO, None, &mt).is_ok() {
            return Ok(());
        }
        mt.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM).map_err(unsupported)?;
        reader.SetCurrentMediaType(AUDIO, None, &mt).map_err(unsupported)
    }
}

unsafe fn current_format(reader: &IMFSourceReader) -> Result<(Format, Sample), Error> {
    let unsupported = || Error::new(ErrorKind::Unsupported, "Windows cannot decode this file.");
    unsafe {
        let mt = reader.GetCurrentMediaType(AUDIO).map_err(|e| unsupported().with_code(e.code().0))?;
        let rate = mt.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).map_err(|_| unsupported())?;
        let channels = mt.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).map_err(|_| unsupported())?;
        let subtype = mt.GetGUID(&MF_MT_SUBTYPE).map_err(|_| unsupported())?;
        let bits = mt.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(if subtype == MFAudioFormat_Float { 32 } else { 16 });
        let sample = match (subtype == MFAudioFormat_Float, bits) {
            (true, 32) => Sample::F32,
            (true, 64) => Sample::F64,
            (false, 8) if subtype == MFAudioFormat_PCM => Sample::U8,
            (false, 16) if subtype == MFAudioFormat_PCM => Sample::I16,
            (false, 24) if subtype == MFAudioFormat_PCM => Sample::I24,
            (false, 32) if subtype == MFAudioFormat_PCM => Sample::I32,
            _ => return Err(unsupported()),
        };
        if rate == 0 || channels == 0 || channels > u16::MAX as u32 {
            return Err(unsupported());
        }
        Ok((Format { sample_rate: rate, channels: channels as u16 }, sample))
    }
}

unsafe fn read_duration(reader: &IMFSourceReader) -> Option<f64> {
    unsafe {
        let mut pv = reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION).ok()?;
        let inner = &pv.Anonymous.Anonymous;
        let value = if inner.vt == VT_UI8 { Some(inner.Anonymous.uhVal) } else { None };
        let _ = PropVariantClear(&mut pv);
        value.filter(|&v| v > 0).map(|v| v as f64 / HNS)
    }
}
