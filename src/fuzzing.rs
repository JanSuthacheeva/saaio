//! The parsers' properties as oracles: each takes any input, runs a parser on it and panics when
//! a property breaks. `cargo test` drives them with proptest, the targets in `.fuzz/` with
//! libFuzzer.

use std::fmt::Debug;
use std::io::Cursor;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::adapter::claude_code::status_line;
use crate::adapter::{Adapter, LineReader, Output, Reply};
use crate::event::{EVENT_VERSION, Event};
use crate::fold;
use crate::id::FlowId;
use crate::program_status::{Found, Scanner, Sequence};
use crate::proto::{self, ClientMsg, Error, MAX_MESSAGE, ServerMsg};
use crate::workflow::Workflow;

/// A clock a little past today, for folding: logs are read long after they were written.
const NOW: u64 = 1_800_000_000_000;

/// Any text as a log line: an event it reads as writes one line that reads back as the same
/// event, at EVENT_VERSION.
///
/// # Panics
///
/// When the event does not survive its line.
pub fn log_line(text: &str) {
    let Some(event) = Event::from_line(text) else {
        return;
    };
    assert_eq!(event.v, EVENT_VERSION, "{text:?}");
    let line = event.to_line();
    assert!(!line.contains('\n'), "a line break in {line:?}");
    assert_eq!(Event::from_line(&line), Some(event), "{text:?} as {line:?}");
}

/// Any bytes as a whole log: every event it reads keeps log_line's property, and the events fold.
///
/// # Panics
///
/// When an event does not survive its line, or folding panics.
pub fn log(bytes: &[u8]) {
    let events = Event::from_log(bytes);
    for event in &events {
        log_line(&event.to_line());
    }
    let id = FlowId::parse("01a14000-0000-7000-8000-000000000000").expect("a flow id's text");
    fold::fold(id, &events, None, NOW);
    fold::fold(id, &events, Some(NOW), NOW);
}

/// Any text as a Claude Code hook payload: what Adapter::ClaudeCode makes of it survives the log.
///
/// # Panics
///
/// When the adapter panics, or an event it makes does not survive its line.
pub fn claude_code_hook(text: &str) {
    hook(Adapter::ClaudeCode, text, &|_, _| None);
}

/// Any text as a Codex hook payload, for either approver: a rollout that says nothing, one whose
/// turn routes approvals to the reviewer, and one whose every line is that text.
///
/// # Panics
///
/// When the adapter panics, or an event it makes does not survive its line.
pub fn codex_hook(text: &str) {
    hook(Adapter::Codex, text, &|_, _| None);
    let turn = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|payload| payload["turn_id"].as_str().map(str::to_string));
    let reviewed = serde_json::json!({
        "type": "turn_context",
        "payload": { "turn_id": turn, "approvals_reviewer": "auto_review" },
    })
    .to_string();
    hook(Adapter::Codex, text, &|_, matches| {
        matches(&reviewed).then(|| reviewed.clone())
    });
    hook(Adapter::Codex, text, &|_, _| Some(text.to_string()));
}

/// Any text as the input Claude Code hands its status line, and as a settings file that may name
/// the user's own: a context use is a percentage, and a status line command is not blank.
///
/// # Panics
///
/// When the reader panics, a context use is past 100 percent, or a command is blank.
pub fn status_line(text: &str) {
    let Ok(input) = serde_json::from_str::<Value>(text) else {
        return;
    };
    if let Some(context) = status_line::context(&input, 0) {
        assert!(context.percent <= 100, "{context:?}");
    }
    let _ = status_line::project_dir(&input);
    if let Some(command) =
        status_line::users(std::slice::from_ref(&input), std::path::Path::new("saaio"))
    {
        assert!(!command.trim().is_empty(), "{command:?}");
    }
}

/// Any text as an agy hook payload, with a transcript that answers every read with nothing and
/// with that text as its line: what Adapter::Agy makes of it survives the log, and its reply is
/// JSON.
///
/// # Panics
///
/// When the adapter panics, an event it makes does not survive its line, or a reply is not one
/// line holding a JSON object.
pub fn agy_hook(text: &str) {
    hook(Adapter::Agy, text, &|_, _| None);
    agy_hook_reading(text, text);
}

/// Any text as an agy hook payload whose transcript answers every read with `line`, and both as
/// what a reply carries.
///
/// # Panics
///
/// As `agy_hook`.
pub fn agy_hook_reading(text: &str, line: &str) {
    hook(Adapter::Agy, text, &|_, _| Some(line.to_string()));
    for said in [text, line] {
        for reply in [
            Reply::Nothing,
            Reply::News(said.to_string()),
            Reply::Instructions(said.to_string()),
        ] {
            let Output::Json(printed) = Adapter::Agy.output(&reply) else {
                panic!("agy reads JSON, not {:?}", Adapter::Agy.output(&reply));
            };
            assert!(!printed.contains('\n'), "one line: {printed:?}");
            let parsed: Value = serde_json::from_str(&printed).expect("a reply agy can parse");
            assert!(parsed.is_object(), "{printed}");
        }
    }
}

/// Every event a payload means, through the adapter's whole surface; text that is not JSON ends
/// where saaio hook stops.
fn hook(adapter: Adapter, text: &str, last_line: &LineReader) {
    let Ok(payload) = serde_json::from_str::<Value>(text) else {
        return;
    };
    adapter.turn(&payload, last_line);
    adapter.before_tool(&payload);
    adapter.command(&payload);
    adapter.asks(&payload);
    adapter.takes_instructions(&payload);
    adapter.call(&payload);
    if let Some(context) = adapter.context(&payload, last_line, 0) {
        assert!(context.percent <= 100, "{context:?}");
    }
    for kind in adapter.translate(&payload, &Workflow::builtin(), last_line) {
        log_line(&Event::new(0, kind).to_line());
    }
}

/// Bytes as a stream of frames, read as ClientMsg and again as ServerMsg: each read ends as its
/// header says (End, Cut, TooLarge(len)) or as the body decodes (a message that survives its
/// frame, or Decode, which ends the stream); never Io or Encode.
///
/// # Panics
///
/// When a read ends otherwise than its header says, or a message changes on its way through
/// another frame.
pub fn frames(bytes: &[u8]) {
    read_all::<ClientMsg>(bytes);
    read_all::<ServerMsg>(bytes);
}

/// The most places program_status splits one input at, so a long input stays quick.
const SPLITS: usize = 512;

/// Any bytes as pane output: a scan in two reads, split anywhere, finds the same sequences at
/// the same places as one scan, every offset inside the input, in order and just past a
/// terminator.
///
/// # Panics
///
/// When a split changes what is found, or an offset is out of place.
pub fn program_status(bytes: &[u8]) {
    let whole = Scanner::default().scan(bytes);
    let mut last = 0;
    for found in &whole {
        assert!(
            found.end > last && found.end <= bytes.len(),
            "{found:?} after {last}"
        );
        let terminator = match found.sequence {
            Sequence::Version => matches!(bytes[found.end - 1], b'q'),
            _ => matches!(bytes[found.end - 1], 0x07 | b'\\'),
        };
        assert!(terminator, "{found:?} ends without a terminator");
        last = found.end;
    }
    let step = bytes.len().div_ceil(SPLITS).max(1);
    for split in (0..=bytes.len()).step_by(step) {
        let mut scanner = Scanner::default();
        let (first, second) = bytes.split_at(split);
        let mut found = scanner.scan(first);
        found.extend(scanner.scan(second).into_iter().map(|later| Found {
            end: later.end + split,
            ..later
        }));
        assert_eq!(found, whole, "split at {split}");
    }
}

/// What the header in front of the rest of a stream says the next read must end as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Header {
    /// Nothing left: the stream ended between messages.
    End,
    /// The stream ends inside the length or the body.
    Cut,
    TooLarge(usize),
    /// A whole body of this length follows.
    Body(usize),
}

fn header(rest: &[u8]) -> Header {
    let Some((len, body)) = rest.split_first_chunk::<4>() else {
        return if rest.is_empty() {
            Header::End
        } else {
            Header::Cut
        };
    };
    let len = u32::from_le_bytes(*len) as usize;
    if len > MAX_MESSAGE {
        Header::TooLarge(len)
    } else if body.len() < len {
        Header::Cut
    } else {
        Header::Body(len)
    }
}

/// One message type read over the whole stream, each read checked against its header.
fn read_all<T: Serialize + DeserializeOwned + PartialEq + Debug>(bytes: &[u8]) {
    let mut cursor = Cursor::new(bytes);
    loop {
        let at = cursor.position() as usize;
        let header = header(&bytes[at..]);
        let Some(message) = settle(header, proto::read_msg::<_, T>(&mut cursor)) else {
            return;
        };
        if let Header::Body(len) = header {
            assert_eq!(cursor.position() as usize, at + 4 + len, "{message:?}");
        }
        let again = proto::encode(&message).expect("a decoded message encodes");
        let back = proto::read_msg::<_, T>(&mut again.as_slice()).expect("its frame reads");
        assert_eq!(
            back.as_ref(),
            Some(&message),
            "a message changed in its frame"
        );
    }
}

/// The message a read gave as its header promised, or None when the read ended the stream as
/// its header says.
fn settle<T: Debug>(header: Header, read: Result<Option<T>, Error>) -> Option<T> {
    match (header, read) {
        (Header::Body(_), Ok(Some(message))) => Some(message),
        (Header::End, Ok(None))
        | (Header::Cut, Err(Error::Cut))
        | (Header::Body(_), Err(Error::Decode(_))) => None,
        (Header::TooLarge(len), Err(Error::TooLarge(read))) if read == len => None,
        (header, read) => panic!("the header said {header:?}, the read gave {read:?}"),
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;

    fn frame(len: u32, body: &[u8]) -> Vec<u8> {
        let mut bytes = len.to_le_bytes().to_vec();
        bytes.extend_from_slice(body);
        bytes
    }

    #[test]
    fn reads_each_header_as_the_end_it_promises() {
        let too_large = MAX_MESSAGE as u32 + 1;

        assert_eq!(header(&[]), Header::End);
        assert_eq!(header(&[3, 0]), Header::Cut);
        assert_eq!(header(&frame(3, &[1, 2])), Header::Cut);
        assert_eq!(
            header(&frame(too_large, &[])),
            Header::TooLarge(too_large as usize)
        );
        assert_eq!(header(&frame(2, &[1, 2, 3])), Header::Body(2));
        assert_eq!(header(&frame(0, &[])), Header::Body(0));
    }

    #[test]
    fn a_stream_of_every_ending_passes() {
        let message = proto::encode(&ClientMsg::StopServer).unwrap();
        let mut stream = message.clone();
        stream.extend(&message);

        frames(&[]);
        frames(&stream);
        frames(&[stream.as_slice(), &[3, 0]].concat());
        frames(&[stream.as_slice(), &frame(MAX_MESSAGE as u32 + 1, &[])].concat());
        frames(&frame(1, &[0xff]));
    }

    #[test]
    fn settles_a_read_that_ends_as_its_header_says() {
        let decode = postcard::from_bytes::<u8>(&[]).unwrap_err();

        assert_eq!(settle(Header::Body(1), Ok(Some(7))), Some(7));
        assert_eq!(settle::<u8>(Header::End, Ok(None)), None);
        assert_eq!(settle::<u8>(Header::Cut, Err(Error::Cut)), None);
        assert_eq!(
            settle::<u8>(Header::TooLarge(9), Err(Error::TooLarge(9))),
            None
        );
        assert_eq!(
            settle::<u8>(Header::Body(1), Err(Error::Decode(decode))),
            None
        );
    }

    #[test]
    #[should_panic(expected = "the header said Body(1)")]
    fn a_read_that_fails_otherwise_breaks_the_property() {
        settle::<u8>(Header::Body(1), Err(Error::Io(io::Error::other("disk"))));
    }

    #[test]
    #[should_panic(expected = "the header said TooLarge(9)")]
    fn a_read_that_names_another_length_breaks_the_property() {
        settle::<u8>(Header::TooLarge(9), Err(Error::TooLarge(8)));
    }
}
