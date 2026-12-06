//! The wire format of the message channel between the library, the viewer and the page.
//!
//! Every message is one [`Frame`]. A frame is a 16-byte header, a name, then the data, with
//! padding so that the data and the next frame start at a multiple of 8 bytes. That lets the
//! page view array data as a typed array without copying it. All numbers are little-endian.
//!
//! ```text
//! offset  size  field
//!      0     4  frame length, padding included (a multiple of 8)
//!      4     4  data length
//!      8     1  kind (FrameKind)
//!      9     1  element type of array data (ElementType), 0 otherwise
//!     10     1  flags (FLAG_LATEST)
//!     11     1  reserved, 0
//!     12     2  name length
//!     14     2  reserved, 0
//!     16     n  name, UTF-8
//!      …        padding to a multiple of 8
//!      …     d  data
//!      …        padding to a multiple of 8
//! ```
//!
//! The page receives frames in this same layout, several at a time.

use std::collections::VecDeque;
use std::io::{self, Read, Write};

/// Size of a frame header in bytes.
pub const HEADER_LEN: usize = 16;

/// Largest frame either side accepts, in bytes.
pub const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

/// Flag: the frame replaces an undelivered frame with the same name.
pub const FLAG_LATEST: u8 = 1;

/// What a frame carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameKind {
    /// The viewer's first frame to the library; the data is the session token.
    Hello = 0,
    /// A JSON value as UTF-8 text.
    Json = 1,
    /// A named array of numbers.
    Array = 2,
}

impl FrameKind {
    fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hello),
            1 => Some(Self::Json),
            2 => Some(Self::Array),
            _ => None,
        }
    }
}

/// The element type of array data. The numbers match the page's typed arrays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ElementType {
    /// `i8`, `Int8Array`.
    I8 = 1,
    /// `u8`, `Uint8Array`.
    U8 = 2,
    /// `i16`, `Int16Array`.
    I16 = 3,
    /// `u16`, `Uint16Array`.
    U16 = 4,
    /// `i32`, `Int32Array`.
    I32 = 5,
    /// `u32`, `Uint32Array`.
    U32 = 6,
    /// `f32`, `Float32Array`.
    F32 = 7,
    /// `f64`, `Float64Array`.
    F64 = 8,
}

/// One message on the channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// What the frame carries.
    pub kind: FrameKind,
    /// Element type for [`FrameKind::Array`], `None` otherwise.
    pub element: Option<ElementType>,
    /// [`FLAG_LATEST`] or 0.
    pub flags: u8,
    /// Name of an array; empty for other kinds.
    pub name: String,
    /// The payload.
    pub data: Vec<u8>,
}

/// `n` rounded up to a multiple of 8.
const fn align8(n: usize) -> usize {
    (n + 7) & !7
}

impl Frame {
    /// A JSON frame holding `text`.
    pub fn json(text: Vec<u8>) -> Self {
        Self {
            kind: FrameKind::Json,
            element: None,
            flags: 0,
            name: String::new(),
            data: text,
        }
    }

    /// Where the data starts, from the start of the frame.
    fn data_offset(&self) -> usize {
        align8(HEADER_LEN + self.name.len())
    }

    /// The encoded length of the frame, padding included.
    pub fn encoded_len(&self) -> usize {
        align8(self.data_offset() + self.data.len())
    }

    /// Whether this frame replaces an undelivered frame with the same name.
    pub fn is_latest(&self) -> bool {
        self.flags & FLAG_LATEST != 0
    }

    /// Append the encoded frame to `out`.
    ///
    /// Fails if the frame is longer than [`MAX_FRAME_LEN`] or its name longer than 65535 bytes.
    pub fn encode_into(&self, out: &mut Vec<u8>) -> io::Result<()> {
        let len = self.encoded_len();
        if len > MAX_FRAME_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("frame of {len} bytes is over the limit of {MAX_FRAME_LEN}"),
            ));
        }
        let name_len = u16::try_from(self.name.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name is over 65535 bytes"))?;
        let start = out.len();
        out.reserve(len);
        out.extend_from_slice(&(len as u32).to_le_bytes());
        out.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        out.push(self.kind as u8);
        out.push(self.element.map_or(0, |e| e as u8));
        out.push(self.flags);
        out.push(0);
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(self.name.as_bytes());
        out.resize(start + self.data_offset(), 0);
        out.extend_from_slice(&self.data);
        out.resize(start + len, 0);
        Ok(())
    }

    /// Write the encoded frame to `w`.
    pub fn write_to(&self, w: &mut impl Write) -> io::Result<()> {
        let mut buf = Vec::new();
        self.encode_into(&mut buf)?;
        w.write_all(&buf)
    }

    /// Read one frame from `r`. Returns `Ok(None)` at a clean end of stream.
    pub fn read_from(r: &mut impl Read) -> io::Result<Option<Self>> {
        let mut header = [0u8; HEADER_LEN];
        let mut got = 0;
        while got < HEADER_LEN {
            match r.read(&mut header[got..]) {
                Ok(0) if got == 0 => return Ok(None),
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => got += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let invalid = |msg: &str| io::Error::new(io::ErrorKind::InvalidData, msg.to_owned());
        let u32_at = |i: usize| {
            u32::from_le_bytes([header[i], header[i + 1], header[i + 2], header[i + 3]]) as usize
        };
        let len = u32_at(0);
        let data_len = u32_at(4);
        let kind = FrameKind::from_u8(header[8]).ok_or_else(|| invalid("unknown frame kind"))?;
        let element = match header[9] {
            0 => None,
            1 => Some(ElementType::I8),
            2 => Some(ElementType::U8),
            3 => Some(ElementType::I16),
            4 => Some(ElementType::U16),
            5 => Some(ElementType::I32),
            6 => Some(ElementType::U32),
            7 => Some(ElementType::F32),
            8 => Some(ElementType::F64),
            _ => return Err(invalid("unknown element type")),
        };
        let flags = header[10];
        let name_len = u16::from_le_bytes([header[12], header[13]]) as usize;
        let data_offset = align8(HEADER_LEN + name_len);
        if len > MAX_FRAME_LEN || len % 8 != 0 || len != align8(data_offset + data_len) {
            return Err(invalid("bad frame length"));
        }
        let mut body = vec![0u8; len - HEADER_LEN];
        r.read_exact(&mut body)?;
        let name = String::from_utf8(body[..name_len].to_vec())
            .map_err(|_| invalid("frame name is not UTF-8"))?;
        let start = data_offset - HEADER_LEN;
        body.truncate(start + data_len);
        body.drain(..start);
        Ok(Some(Self {
            kind,
            element,
            flags,
            name,
            data: body,
        }))
    }
}

/// Frames waiting to be delivered, with a running count of their encoded size.
///
/// A frame flagged [`FLAG_LATEST`] removes any queued frame of the same name, so a stream of
/// such frames never holds more than one per name.
#[derive(Debug, Default)]
pub struct FrameQueue {
    frames: VecDeque<Frame>,
    bytes: usize,
}

impl FrameQueue {
    /// An empty queue.
    pub fn new() -> Self {
        Self::default()
    }

    /// Encoded size of the queued frames.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// Whether the queue is empty.
    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Number of queued frames.
    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Bytes freed if `frame` were pushed now, because it replaces a queued frame.
    pub fn replaced_bytes(&self, frame: &Frame) -> usize {
        if !frame.is_latest() {
            return 0;
        }
        self.frames
            .iter()
            .find(|f| f.kind == frame.kind && f.name == frame.name)
            .map_or(0, Frame::encoded_len)
    }

    /// Add `frame` at the back, first removing a queued frame it replaces.
    pub fn push(&mut self, frame: Frame) {
        if frame.is_latest()
            && let Some(i) = self
                .frames
                .iter()
                .position(|f| f.kind == frame.kind && f.name == frame.name)
            && let Some(old) = self.frames.remove(i)
        {
            self.bytes -= old.encoded_len();
        }
        self.bytes += frame.encoded_len();
        self.frames.push_back(frame);
    }

    /// Remove frames from the front while their encoded size stays within `max_bytes`, and
    /// return them encoded back to back. Always removes at least one frame if any is queued.
    pub fn take_encoded(&mut self, max_bytes: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(front) = self.frames.front() {
            let len = front.encoded_len();
            if !out.is_empty() && out.len() + len > max_bytes {
                break;
            }
            if let Some(frame) = self.frames.pop_front() {
                self.bytes -= len;
                // A queued frame was checked against the size limit when it was made.
                let _ = frame.encode_into(&mut out);
            }
        }
        out
    }

    /// Remove and return the front frame.
    pub fn pop(&mut self) -> Option<Frame> {
        let frame = self.frames.pop_front()?;
        self.bytes -= frame.encoded_len();
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn array(name: &str, data: &[u8], flags: u8) -> Frame {
        Frame {
            kind: FrameKind::Array,
            element: Some(ElementType::U8),
            flags,
            name: name.into(),
            data: data.to_vec(),
        }
    }

    #[test]
    fn frames_round_trip_and_stay_aligned() {
        let frames = [
            Frame::json(br#"{"a":1}"#.to_vec()),
            array("wave", &[1, 2, 3], FLAG_LATEST),
            array("", &[], 0),
        ];
        let mut buf = Vec::new();
        for f in &frames {
            f.encode_into(&mut buf).unwrap();
            assert_eq!(buf.len() % 8, 0);
        }
        let mut r = &buf[..];
        for f in &frames {
            assert_eq!(Frame::read_from(&mut r).unwrap().as_ref(), Some(f));
        }
        assert!(Frame::read_from(&mut r).unwrap().is_none());
    }

    #[test]
    fn data_starts_on_a_multiple_of_eight() {
        let f = array("abc", &[9; 8], 0);
        let mut buf = Vec::new();
        f.encode_into(&mut buf).unwrap();
        assert_eq!(&buf[24..32], &[9; 8]);
    }

    #[test]
    fn bad_input_is_an_error() {
        let mut buf = Vec::new();
        Frame::json(b"1".to_vec()).encode_into(&mut buf).unwrap();
        buf[8] = 99;
        assert!(Frame::read_from(&mut &buf[..]).is_err());
        assert!(Frame::read_from(&mut &[1u8, 0][..]).is_err());
        let mut huge = [0u8; HEADER_LEN];
        huge[..4].copy_from_slice(&(!7u32).to_le_bytes());
        huge[8] = 1;
        assert!(Frame::read_from(&mut &huge[..]).is_err());
    }

    #[test]
    fn latest_frames_replace_queued_frames_of_the_same_name() {
        let mut q = FrameQueue::new();
        q.push(array("a", &[1], FLAG_LATEST));
        q.push(Frame::json(b"1".to_vec()));
        q.push(array("b", &[1], FLAG_LATEST));
        q.push(array("a", &[2], FLAG_LATEST));
        assert_eq!(q.len(), 3);
        assert_eq!(q.pop().unwrap().kind, FrameKind::Json);
        assert_eq!(q.pop().unwrap().name, "b");
        assert_eq!(q.pop().unwrap().data, vec![2]);
        assert_eq!(q.bytes(), 0);
    }

    #[test]
    fn plain_frames_are_all_kept() {
        let mut q = FrameQueue::new();
        q.push(array("a", &[1], 0));
        q.push(array("a", &[2], 0));
        assert_eq!(q.len(), 2);
    }

    #[test]
    fn take_encoded_respects_the_size_cap() {
        let mut q = FrameQueue::new();
        for _ in 0..4 {
            q.push(array("a", &[0; 100], 0));
        }
        let one = q.take_encoded(1);
        assert_eq!(one.len(), array("a", &[0; 100], 0).encoded_len());
        let rest = q.take_encoded(usize::MAX);
        assert_eq!(rest.len(), 3 * one.len());
        assert!(q.is_empty() && q.bytes() == 0);
    }
}
