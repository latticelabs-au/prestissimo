//! What an attached window and the player say to each other (see
//! [`ControlRequest::Attach`](crate::control::ControlRequest::Attach)).
//!
//! The window sends [`WindowInput`], one JSON object per line: a key, or a new size. The player
//! sends [`WindowOutput`], framed: the terminal bytes to write, or a last word. Frames are bytes
//! and not lines because a screen holds any byte.
//!
//! The format is tied to the build. `Attach` carries the window's build, and a window and a
//! player of different builds never pair, so nothing here is versioned.
//!
//! A frame on the wire is one tag byte (0 for a frame, 1 for a bye), a little-endian `u32`
//! length, then that many payload bytes. A frame's payload is the terminal bytes. A bye's payload
//! is one byte: 0 for [`Bye::Quit`], 1 for [`Bye::OpenedElsewhere`] and 2 for [`Bye::Replaced`].

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

/// What the window sends the player, one JSON line each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "input", rename_all = "snake_case")]
pub enum WindowInput {
    Key(Key),
    /// The window's new size, in cells. The player draws the whole screen again at that size.
    Resize { width: u16, height: u16 },
}

/// A key as crossterm reports it, without crossterm: the window turns its event into this and
/// the player turns it back into the same event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Key {
    pub code: KeyCode,
    /// crossterm 0.29's `KeyModifiers` bits: SHIFT 1, CONTROL 2, ALT 4, SUPER 8, HYPER 16, META 32.
    pub modifiers: u8,
    pub kind: KeyKind,
    /// The window saw this key arrive in a paste (more input was waiting behind it). Only the
    /// window's console can tell, so the window works it out and sends it with the key.
    #[serde(default)]
    pub pasted: bool,
}

/// crossterm's `KeyCode`. Its media and modifier keys have no meaning to the player and map to
/// [`KeyCode::Null`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyCode {
    Backspace,
    Enter,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Tab,
    BackTab,
    Delete,
    Insert,
    F(u8),
    Char(char),
    Null,
    Esc,
    CapsLock,
    ScrollLock,
    NumLock,
    PrintScreen,
    Pause,
    Menu,
    KeypadBegin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyKind {
    Press,
    Repeat,
    Release,
}

/// What the player sends the window, framed (see the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowOutput {
    /// Terminal bytes (ANSI) for the window to write to its screen as they are. A screen too big
    /// for one frame ([`MAX_FRAME`]) comes as several, to be written in order.
    Frame(Vec<u8>),
    /// The player's last word. Nothing follows it, and the window ends on it: it does not wait for
    /// the connection to close, which the player leaves to the window.
    Bye(Bye),
}

/// Why the player ends a window's session, for the window to say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bye {
    /// The player is quitting.
    Quit,
    /// Another window attached and has the screen now.
    OpenedElsewhere,
    /// A player of another build took over from this one (an update, or a build run from
    /// another folder): this player is going, and music plays on in the new one. A window of
    /// this build cannot pair with it, so it says so and ends.
    Replaced,
}

/// The longest frame, in bytes. A longer length on the wire is refused as the stream's error.
pub const MAX_FRAME: usize = 16 << 20;

const TAG_FRAME: u8 = 0;
const TAG_BYE: u8 = 1;
const BYE_QUIT: u8 = 0;
const BYE_OPENED_ELSEWHERE: u8 = 1;
const BYE_REPLACED: u8 = 2;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Writes one [`WindowOutput`]. A frame over [`MAX_FRAME`] is `InvalidInput` and nothing is written.
pub fn write_output(w: &mut impl Write, out: &WindowOutput) -> io::Result<()> {
    match out {
        WindowOutput::Frame(bytes) => {
            if bytes.len() > MAX_FRAME {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "a frame over the longest allowed"));
            }
            let mut header = [TAG_FRAME, 0, 0, 0, 0];
            header[1..].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
            w.write_all(&header)?;
            w.write_all(bytes)
        }
        WindowOutput::Bye(why) => {
            let mut wire = [TAG_BYE, 1, 0, 0, 0, 0];
            wire[5] = match why {
                Bye::Quit => BYE_QUIT,
                Bye::OpenedElsewhere => BYE_OPENED_ELSEWHERE,
                Bye::Replaced => BYE_REPLACED,
            };
            w.write_all(&wire)
        }
    }
}

/// Reads one [`WindowOutput`]. A length over [`MAX_FRAME`], a tag it does not know, or a bye it
/// cannot read is `InvalidData`, and nothing is allocated for an oversized length. A stream that
/// ends inside one is `UnexpectedEof`.
pub fn read_output(r: &mut impl Read) -> io::Result<WindowOutput> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    match header[0] {
        TAG_FRAME => {
            if len > MAX_FRAME {
                return Err(invalid("a frame over the longest allowed"));
            }
            let mut bytes = vec![0u8; len];
            r.read_exact(&mut bytes)?;
            Ok(WindowOutput::Frame(bytes))
        }
        TAG_BYE => {
            if len != 1 {
                return Err(invalid("a bye is one byte"));
            }
            let mut why = [0u8; 1];
            r.read_exact(&mut why)?;
            match why[0] {
                BYE_QUIT => Ok(WindowOutput::Bye(Bye::Quit)),
                BYE_OPENED_ELSEWHERE => Ok(WindowOutput::Bye(Bye::OpenedElsewhere)),
                BYE_REPLACED => Ok(WindowOutput::Bye(Bye::Replaced)),
                _ => Err(invalid("a bye with a reason it does not know")),
            }
        }
        _ => Err(invalid("a message it does not know")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, ErrorKind};

    fn every_code() -> Vec<KeyCode> {
        use KeyCode::*;
        vec![
            Backspace, Enter, Left, Right, Up, Down, Home, End, PageUp, PageDown, Tab, BackTab, Delete, Insert, F(1), F(12), F(24), Char('a'), Char(' '), Char('é'), Char('漢'), Char('😀'),
            Char('\n'), Char('"'), Char('\\'), Null, Esc, CapsLock, ScrollLock, NumLock, PrintScreen, Pause, Menu, KeypadBegin,
        ]
    }

    #[test]
    fn every_key_code_round_trips() {
        for code in every_code() {
            for kind in [KeyKind::Press, KeyKind::Repeat, KeyKind::Release] {
                for pasted in [false, true] {
                    let input = WindowInput::Key(Key { code, modifiers: 0b10_0111, kind, pasted });
                    let line = serde_json::to_string(&input).unwrap();
                    assert!(!line.contains('\n'), "one line each: {line:?}");
                    assert_eq!(serde_json::from_str::<WindowInput>(&line).unwrap(), input, "{line}");
                }
            }
        }
    }

    #[test]
    fn a_key_without_pasted_reads_as_not_pasted() {
        let line = r#"{"input":"key","code":"enter","modifiers":0,"kind":"press"}"#;
        assert_eq!(serde_json::from_str::<WindowInput>(line).unwrap(), WindowInput::Key(Key { code: KeyCode::Enter, modifiers: 0, kind: KeyKind::Press, pasted: false }));
    }

    #[test]
    fn a_resize_round_trips_as_one_line() {
        let input = WindowInput::Resize { width: 200, height: 60 };
        let line = serde_json::to_string(&input).unwrap();
        assert_eq!(line, r#"{"input":"resize","width":200,"height":60}"#);
        assert_eq!(serde_json::from_str::<WindowInput>(&line).unwrap(), input);
    }

    #[test]
    fn output_round_trips_and_an_oversized_length_is_refused() {
        let mut wire = Vec::new();
        let frame = WindowOutput::Frame(vec![b'x'; 1 << 20]);
        write_output(&mut wire, &frame).unwrap();
        write_output(&mut wire, &WindowOutput::Bye(Bye::OpenedElsewhere)).unwrap();
        write_output(&mut wire, &WindowOutput::Bye(Bye::Replaced)).unwrap();
        write_output(&mut wire, &WindowOutput::Bye(Bye::Quit)).unwrap();
        write_output(&mut wire, &WindowOutput::Frame(Vec::new())).unwrap();
        let mut r = Cursor::new(wire);
        assert_eq!(read_output(&mut r).unwrap(), frame);
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Bye(Bye::OpenedElsewhere));
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Bye(Bye::Replaced));
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Bye(Bye::Quit));
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Frame(Vec::new()));
        assert_eq!(read_output(&mut r).unwrap_err().kind(), ErrorKind::UnexpectedEof, "then the stream ends");

        // MAX_FRAME + 1, little-endian, with nothing after it: refused before any read of a payload.
        let header = [0u8, 0x01, 0x00, 0x00, 0x01];
        assert_eq!(MAX_FRAME as u32 + 1, 0x0100_0001);
        assert_eq!(read_output(&mut Cursor::new(header)).unwrap_err().kind(), ErrorKind::InvalidData);
        // MAX_FRAME itself is allowed: it only runs out of bytes.
        let at_the_limit = [0u8, 0x00, 0x00, 0x00, 0x01];
        assert_eq!(read_output(&mut Cursor::new(at_the_limit)).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn the_wire_is_a_tag_a_little_endian_length_and_the_payload() {
        let mut wire = Vec::new();
        write_output(&mut wire, &WindowOutput::Frame(b"\x1b[2Jhi".to_vec())).unwrap();
        assert_eq!(wire, [&[0u8, 6, 0, 0, 0][..], b"\x1b[2Jhi"].concat());
        let mut wire = Vec::new();
        write_output(&mut wire, &WindowOutput::Bye(Bye::Quit)).unwrap();
        assert_eq!(wire, [1, 1, 0, 0, 0, 0]);
        let mut wire = Vec::new();
        write_output(&mut wire, &WindowOutput::Bye(Bye::OpenedElsewhere)).unwrap();
        assert_eq!(wire, [1, 1, 0, 0, 0, 1]);
        let mut wire = Vec::new();
        write_output(&mut wire, &WindowOutput::Bye(Bye::Replaced)).unwrap();
        assert_eq!(wire, [1, 1, 0, 0, 0, 2]);
    }

    #[test]
    fn a_frame_over_the_limit_is_not_written() {
        let mut wire = Vec::new();
        let err = write_output(&mut wire, &WindowOutput::Frame(vec![0; MAX_FRAME + 1])).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(wire.is_empty(), "nothing went out");
        write_output(&mut wire, &WindowOutput::Frame(vec![0; MAX_FRAME])).unwrap();
        assert_eq!(wire.len(), 5 + MAX_FRAME);
    }

    #[test]
    fn a_malformed_stream_is_invalid_data_or_cut_short() {
        let invalid = |bytes: &[u8]| read_output(&mut Cursor::new(bytes.to_vec())).unwrap_err().kind();
        assert_eq!(invalid(&[2, 0, 0, 0, 0]), ErrorKind::InvalidData, "an unknown tag");
        assert_eq!(invalid(&[1, 0, 0, 0, 0]), ErrorKind::InvalidData, "a bye with no reason");
        assert_eq!(invalid(&[1, 2, 0, 0, 0, 0, 0]), ErrorKind::InvalidData, "a bye with two bytes");
        assert_eq!(invalid(&[1, 1, 0, 0, 0, 3]), ErrorKind::InvalidData, "a bye with an unknown reason");
        assert_eq!(invalid(&[]), ErrorKind::UnexpectedEof, "nothing");
        assert_eq!(invalid(&[0, 4, 0]), ErrorKind::UnexpectedEof, "a header cut short");
        assert_eq!(invalid(&[0, 4, 0, 0, 0, b'a', b'b']), ErrorKind::UnexpectedEof, "a payload cut short");
    }
}
