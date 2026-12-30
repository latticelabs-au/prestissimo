//! What an attached window and the player say to each other (see
//! [`ControlRequest::Attach`](crate::control::ControlRequest::Attach)).
//!
//! The window sends [`WindowInput`], one JSON object per line: a key, a new size, or the window
//! gaining focus. The player
//! sends [`WindowOutput`], framed: the terminal bytes to write, or a last word. Frames are bytes
//! and not lines because a screen holds any byte.
//!
//! The format is tied to the build. `Attach` carries the window's build, and a window and a
//! player of different builds never pair, so nothing here is versioned.
//!
//! A message on the wire is one tag byte (0 for a frame, 1 for a bye, 2 for a copy), a
//! little-endian `u32` length, then that many payload bytes. A frame's payload is the terminal
//! bytes. A bye's payload is one byte: 0 for [`Bye::Quit`], 1 for [`Bye::OpenedElsewhere`] and 2
//! for [`Bye::Replaced`]. A copy's payload is the text, as UTF-8.
//!
//! A copy ([`WindowOutput::Copy`]) is how the player asks the window's terminal to set the
//! clipboard when the player could not set it itself. It is not part of any frame: the player
//! never drops it with a frame it has no room for, and the window writes it to its terminal on
//! its own, as [`osc52`] (never inside the bytes of a frame).

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::{self, Read, Write};

/// What the window sends the player, one JSON line each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "input", rename_all = "snake_case")]
pub enum WindowInput {
    Key(Key),
    /// The window's new size, in cells. The player draws the whole screen again at that size.
    Resize { width: u16, height: u16 },
    /// The window gained focus (its terminal said so): the person is looking at it, and the player
    /// warms what a paused song needs. A terminal that does not report focus never sends it.
    Focused,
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
#[derive(Clone, PartialEq, Eq)]
pub enum WindowOutput {
    /// Terminal bytes (ANSI) for the window to write to its screen as they are. A screen too big
    /// for one frame ([`MAX_FRAME`]) comes as several, to be written in order.
    Frame(Vec<u8>),
    /// The player's last word. Nothing follows it, and the window ends on it: it does not wait for
    /// the connection to close, which the player leaves to the window.
    Bye(Bye),
    /// Text for the window to put on the clipboard through its terminal: the window writes
    /// [`osc52`] of it to the terminal, and the terminal sets the clipboard if it allows that.
    /// At most [`MAX_COPY`] bytes. The text is the user's, so it is never shown in a `Debug`.
    Copy(String),
}

impl fmt::Debug for WindowOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WindowOutput::Frame(bytes) => f.debug_tuple("Frame").field(bytes).finish(),
            WindowOutput::Bye(why) => f.debug_tuple("Bye").field(why).finish(),
            // The length only: what was copied is never written to a log.
            WindowOutput::Copy(text) => write!(f, "Copy({} bytes)", text.len()),
        }
    }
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

/// The longest text a [`WindowOutput::Copy`] carries, in bytes. A longer length on the wire is
/// refused as the stream's error. (What Prestissimo copies is a link or a command; terminals that
/// take OSC 52 take far less than their own limit, which some set near 100,000 bytes.)
pub const MAX_COPY: usize = 1 << 20;

const TAG_FRAME: u8 = 0;
const TAG_BYE: u8 = 1;
const TAG_COPY: u8 = 2;
const BYE_QUIT: u8 = 0;
const BYE_OPENED_ELSEWHERE: u8 = 1;
const BYE_REPLACED: u8 = 2;

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// What a terminal reads as "put this text on the clipboard": ESC, `]52;c;`, the base64 of the
/// UTF-8 text, then ESC and a backslash (OSC 52 for the system clipboard, ended by ST). Windows
/// Terminal reads it from the byte stream and sets the clipboard while it has focus, unless its
/// profile turns that off.
pub fn osc52(text: &str) -> Vec<u8> {
    let mut out = String::from("\x1b]52;c;");
    base64::engine::general_purpose::STANDARD.encode_string(text.as_bytes(), &mut out);
    out.push_str("\x1b\\");
    out.into_bytes()
}

/// Writes one [`WindowOutput`]. A frame over [`MAX_FRAME`], or a copy over [`MAX_COPY`], is
/// `InvalidInput` and nothing is written.
pub fn write_output(w: &mut impl Write, out: &WindowOutput) -> io::Result<()> {
    match out {
        WindowOutput::Copy(text) => {
            if text.len() > MAX_COPY {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "a copy over the longest allowed"));
            }
            let mut header = [TAG_COPY, 0, 0, 0, 0];
            header[1..].copy_from_slice(&(text.len() as u32).to_le_bytes());
            w.write_all(&header)?;
            w.write_all(text.as_bytes())
        }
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

/// Reads one [`WindowOutput`]. A length over [`MAX_FRAME`] (or [`MAX_COPY`] for a copy), a tag it
/// does not know, a bye it cannot read, or a copy that is not UTF-8 is `InvalidData`, and nothing
/// is allocated for an oversized length. A stream that ends inside one is `UnexpectedEof`.
pub fn read_output(r: &mut impl Read) -> io::Result<WindowOutput> {
    let mut header = [0u8; 5];
    r.read_exact(&mut header)?;
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    match header[0] {
        TAG_COPY => {
            if len > MAX_COPY {
                return Err(invalid("a copy over the longest allowed"));
            }
            let mut bytes = vec![0u8; len];
            r.read_exact(&mut bytes)?;
            String::from_utf8(bytes).map(WindowOutput::Copy).map_err(|_| invalid("a copy that is not UTF-8"))
        }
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
    fn the_window_gaining_focus_round_trips_as_one_line() {
        let line = serde_json::to_string(&WindowInput::Focused).unwrap();
        assert_eq!(line, r#"{"input":"focused"}"#);
        assert_eq!(serde_json::from_str::<WindowInput>(&line).unwrap(), WindowInput::Focused);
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
        assert_eq!(invalid(&[3, 0, 0, 0, 0]), ErrorKind::InvalidData, "an unknown tag");
        assert_eq!(invalid(&[1, 0, 0, 0, 0]), ErrorKind::InvalidData, "a bye with no reason");
        assert_eq!(invalid(&[1, 2, 0, 0, 0, 0, 0]), ErrorKind::InvalidData, "a bye with two bytes");
        assert_eq!(invalid(&[1, 1, 0, 0, 0, 3]), ErrorKind::InvalidData, "a bye with an unknown reason");
        assert_eq!(invalid(&[]), ErrorKind::UnexpectedEof, "nothing");
        assert_eq!(invalid(&[0, 4, 0]), ErrorKind::UnexpectedEof, "a header cut short");
        assert_eq!(invalid(&[0, 4, 0, 0, 0, b'a', b'b']), ErrorKind::UnexpectedEof, "a payload cut short");
    }

    #[test]
    fn a_copy_round_trips_between_frames_and_a_goodbye() {
        let mut wire = Vec::new();
        let link = WindowOutput::Copy("https://music.apple.com/us/song/x/1".into());
        let odd = WindowOutput::Copy("caf\u{e9} \u{6f22}\u{5b57} \u{1f600}\n\"\\\0".into());
        write_output(&mut wire, &WindowOutput::Frame(b"\x1b[2Jhi".to_vec())).unwrap();
        write_output(&mut wire, &link).unwrap();
        write_output(&mut wire, &WindowOutput::Copy(String::new())).unwrap();
        write_output(&mut wire, &odd).unwrap();
        write_output(&mut wire, &WindowOutput::Bye(Bye::Quit)).unwrap();
        let mut r = Cursor::new(wire);
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Frame(b"\x1b[2Jhi".to_vec()));
        assert_eq!(read_output(&mut r).unwrap(), link);
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Copy(String::new()));
        assert_eq!(read_output(&mut r).unwrap(), odd);
        assert_eq!(read_output(&mut r).unwrap(), WindowOutput::Bye(Bye::Quit));
        assert_eq!(read_output(&mut r).unwrap_err().kind(), ErrorKind::UnexpectedEof, "then the stream ends");
    }

    #[test]
    fn a_copy_on_the_wire_is_tag_two_a_length_and_its_utf8() {
        let mut wire = Vec::new();
        write_output(&mut wire, &WindowOutput::Copy("h\u{e9}".into())).unwrap();
        assert_eq!(wire, [2, 3, 0, 0, 0, b'h', 0xC3, 0xA9]);
    }

    #[test]
    fn a_copy_over_the_limit_is_not_written_or_read() {
        let mut wire = Vec::new();
        let err = write_output(&mut wire, &WindowOutput::Copy("x".repeat(MAX_COPY + 1))).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(wire.is_empty(), "nothing went out");
        write_output(&mut wire, &WindowOutput::Copy("x".repeat(MAX_COPY))).unwrap();
        assert_eq!(wire.len(), 5 + MAX_COPY);
        // MAX_COPY + 1 on the wire is refused before any payload is read or allocated.
        let header = [2u8, 0x01, 0x00, 0x10, 0x00];
        assert_eq!(MAX_COPY as u32 + 1, 0x0010_0001);
        assert_eq!(read_output(&mut Cursor::new(header)).unwrap_err().kind(), ErrorKind::InvalidData);
        // MAX_COPY itself is allowed: it only runs out of bytes.
        let at_the_limit = [2u8, 0x00, 0x00, 0x10, 0x00];
        assert_eq!(read_output(&mut Cursor::new(at_the_limit)).unwrap_err().kind(), ErrorKind::UnexpectedEof);
    }

    #[test]
    fn a_copy_that_is_not_utf8_or_is_cut_short_is_refused() {
        let kind = |bytes: &[u8]| read_output(&mut Cursor::new(bytes.to_vec())).unwrap_err().kind();
        assert_eq!(kind(&[2, 2, 0, 0, 0, 0xC3, 0x28]), ErrorKind::InvalidData, "not UTF-8");
        assert_eq!(kind(&[2, 4, 0, 0, 0, b'a']), ErrorKind::UnexpectedEof, "a payload cut short");
        assert_eq!(kind(&[2, 4, 0]), ErrorKind::UnexpectedEof, "a header cut short");
    }

    #[test]
    fn what_was_copied_is_never_in_a_debug() {
        let copy = WindowOutput::Copy("secret-text".into());
        assert_eq!(format!("{copy:?}"), "Copy(11 bytes)");
        assert!(!format!("{:?}", vec![copy]).contains("secret"));
        // The others are shown as a derive would.
        assert_eq!(format!("{:?}", WindowOutput::Bye(Bye::Quit)), "Bye(Quit)");
        assert_eq!(format!("{:?}", WindowOutput::Frame(vec![1, 2])), "Frame([1, 2])");
    }

    #[test]
    fn osc52_is_the_escape_the_base64_of_the_utf8_and_st() {
        // RFC 4648's test vectors, in the sequence a terminal reads.
        for (text, base64) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
            assert_eq!(osc52(text), format!("\x1b]52;c;{base64}\x1b\\").into_bytes(), "{text:?}");
        }
        // UTF-8, not UTF-16 or a code page: an e with an acute accent is C3 A9.
        assert_eq!(osc52("\u{e9}"), b"\x1b]52;c;w6k=\x1b\\");
        assert_eq!(osc52("irm https://example.com/install.ps1 | iex"), b"\x1b]52;c;aXJtIGh0dHBzOi8vZXhhbXBsZS5jb20vaW5zdGFsbC5wczEgfCBpZXg=\x1b\\");
        // Exactly these bytes: ESC ] 5 2 ; c ; ... ESC \.
        let bytes = osc52("a");
        assert_eq!(bytes[..7], [0x1b, b']', b'5', b'2', b';', b'c', b';']);
        assert_eq!(bytes[bytes.len() - 2..], [0x1b, b'\\']);
        assert!(bytes[7..bytes.len() - 2].iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')), "base64 and nothing else");
    }
}
