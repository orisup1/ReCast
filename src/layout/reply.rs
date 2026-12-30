//! One deadline for an entire compositor response, including fragmented reads.
use nix::poll::{poll, PollFd, PollFlags};
use std::io::{self, Read};
use std::os::unix::net::UnixStream;
use std::time::Instant;

// Wait for the file descriptor instead of charging a 1 ms sleep to every focus query.
// The caller checks the deadline after each wakeup.
pub(super) fn wait_ready(
    fd: &impl std::os::fd::AsFd,
    events: PollFlags,
    deadline: Instant,
) -> Option<()> {
    loop {
        let millis = deadline
            .saturating_duration_since(Instant::now())
            .as_nanos()
            .div_ceil(1_000_000);
        if millis == 0 {
            return None;
        }
        match poll(&mut [PollFd::new(fd, events)], millis.try_into().ok()?) {
            Ok(0) => return None,
            Ok(_) => return (Instant::now() < deadline).then_some(()),
            Err(nix::errno::Errno::EINTR) => continue,
            Err(_) => return None,
        }
    }
}

pub(super) struct Reply<'a>(pub &'a UnixStream, pub Instant);

impl Read for Reply<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // The compositor socket has one reader. Poll also wakes on EOF.
        wait_ready(self.0, PollFlags::POLLIN, self.1).ok_or(io::ErrorKind::TimedOut)?;
        self.0.read(buf)
    }
}

impl Reply<'_> {
    pub(super) fn text(self, limit: usize) -> Option<String> {
        let mut text = String::new();
        self.take(limit as u64 + 1).read_to_string(&mut text).ok()?;
        (text.len() <= limit).then_some(text)
    }
}

pub(super) const SWAY_MAGIC: &[u8; 6] = b"i3-ipc";
const MAX_SWAY_BYTES: usize = 16 * 1024 * 1024;

/// Read just one message from the persistent stream. A valid JSON payload
/// from a different request or event cannot acknowledge a layout switch.
pub(super) fn sway_message(stream: &mut impl Read, expected: u32) -> Option<String> {
    let mut header = [0u8; 14];
    stream.read_exact(&mut header).ok()?;
    if &header[..6] != SWAY_MAGIC || header[10..] != expected.to_ne_bytes() {
        return None;
    }
    let len = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
    if len > MAX_SWAY_BYTES {
        return None;
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

#[test]
fn sway_messages_check_type_and_length_before_reading_the_body() {
    let frame = |kind: u32, len: u32, bytes: &[u8]| {
        [
            SWAY_MAGIC.as_slice(),
            &len.to_ne_bytes(),
            &kind.to_ne_bytes(),
            bytes,
        ]
        .concat()
    };
    for bad in [frame(100, MAX_SWAY_BYTES as u32 + 1, b""), frame(2, 2, b"")] {
        let bytes = [bad, frame(100, 2, b"[]")].concat();
        let mut input = bytes.as_slice();
        assert_eq!(sway_message(&mut input, 100), None);
        assert_eq!(sway_message(&mut input, 100).as_deref(), Some("[]"));
    }
    let mut corrupt = frame(100, 2, b"[]");
    corrupt[0] = 0;
    for bad in [corrupt, frame(100, 3, b"[]"), frame(100, 1, &[0xff])] {
        assert_eq!(sway_message(&mut bad.as_slice(), 100), None);
    }
    let bytes = frame(0x8000_0015, 4, "אב".as_bytes());
    for split in 0..=bytes.len() {
        let (a, b) = bytes.split_at(split);
        assert_eq!(
            sway_message(&mut a.chain(b), 0x8000_0015).as_deref(),
            Some("אב")
        );
    }
}

#[test]
fn an_expired_reader_refuses_even_buffered_bytes() {
    use std::io::Write;
    use std::time::Duration;
    let (client, mut server) = UnixStream::pair().unwrap();
    server.write_all(b"ok").unwrap();
    let mut reply = Reply(&client, Instant::now() + Duration::from_secs(1));
    reply.read_exact(&mut [0]).unwrap();
    reply.1 = Instant::now();
    assert_eq!(
        reply.read_exact(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::TimedOut
    );
}

#[test]
fn oversized_or_invalid_replies_are_never_truncated_into_valid_text() {
    use std::io::Write;
    use std::time::Duration;
    for (bytes, expected) in [
        (b"ok".as_slice(), Some("ok")),
        (b"ok!", None),
        (&[0xff], None),
    ] {
        let (client, mut server) = UnixStream::pair().unwrap();
        server.write_all(bytes).unwrap();
        drop(server);
        let reply = Reply(&client, Instant::now() + Duration::from_secs(1));
        assert_eq!(reply.text(2).as_deref(), expected);
    }
}
