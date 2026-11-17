// SPDX-License-Identifier: AGPL-3.0-or-later
//! OBEX Object Push client (OBEX 1.0, IrOBEX section 3) over any byte stream.
//!
//! The transport (an RFCOMM socket on Windows) is supplied by the caller as a
//! blocking `Read + Write`; nothing here touches the platform. One packet is
//! always one `write_all`, and every response is read in full before the next
//! packet goes out, so a stalled or hostile peer can never make the client
//! buffer more than one bounded packet.

use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

const OP_CONNECT: u8 = 0x80;
const OP_DISCONNECT: u8 = 0x81;
const OP_PUT: u8 = 0x02;
const OP_PUT_FINAL: u8 = 0x82;
const OP_ABORT: u8 = 0xFF;

const RESPONSE_CONTINUE: u8 = 0x90;
const RESPONSE_SUCCESS: u8 = 0xA0;

const HEADER_NAME: u8 = 0x01;
const HEADER_LENGTH: u8 = 0xC3;
const HEADER_BODY: u8 = 0x48;
const HEADER_END_OF_BODY: u8 = 0x49;
const HEADER_CONNECTION_ID: u8 = 0xCB;

const OBEX_VERSION: u8 = 0x10;
/// Smallest packet size the specification allows a peer to negotiate.
const MIN_PACKET: usize = 255;
/// The largest packet this client advertises and accepts. Chunks follow the
/// smaller of this and the peer's own limit.
const OUR_MAX_PACKET: usize = 0x2000;
/// Opcode (1) and packet length (2).
const PACKET_PREFIX: usize = 3;
/// A Name header is bounded by what any phone stores; the packet limit may be
/// stricter still.
const MAX_NAME_UNITS: usize = 255;

/// The Length header is a 32-bit byte count, which bounds the transfer.
pub const MAX_FILE_BYTES: u64 = u32::MAX as u64;

#[derive(Debug, thiserror::Error)]
pub enum ObexError {
    #[error("Bluetooth connection failed: {0}")]
    Io(#[from] io::Error),
    #[error("Could not read the file being sent: {0}")]
    Source(io::Error),
    #[error("The file changed while it was being sent")]
    SourceChanged,
    #[error("Transfer cancelled")]
    Cancelled,
    #[error("{}", rejection_message(*.code))]
    Rejected { code: u8 },
    #[error("The phone sent an invalid response: {0}")]
    Protocol(String),
    #[error("The file is larger than 4 GiB, which Bluetooth transfer cannot carry")]
    TooLarge,
    #[error("The file name is empty, contains a path separator, or is too long for this phone")]
    InvalidName,
}

fn rejection_message(code: u8) -> String {
    match code {
        0xC1 => "The phone refused the connection (unauthorized). Pair the devices and try again"
            .to_string(),
        0xC3 => {
            "The phone declined the file. Accept the incoming transfer on the phone".to_string()
        }
        0xC6 | 0xCF => "The phone does not accept this kind of file".to_string(),
        0xCD => "The phone says the file is too large to receive".to_string(),
        0xE0 => "The phone's storage is full".to_string(),
        0xD3 => "The phone is not ready to receive files".to_string(),
        _ => format!("The phone rejected the transfer (OBEX response 0x{code:02X})"),
    }
}

/// A connected Object Push session.
pub struct Client<S: Read + Write> {
    stream: S,
    /// Largest packet either side may send, after negotiation.
    max_packet: usize,
    connection_id: Option<u32>,
}

impl<S: Read + Write> Client<S> {
    /// Opens the OBEX session: version 1.0, packet size negotiated down to the
    /// peer's limit.
    pub fn connect(mut stream: S) -> Result<Self, ObexError> {
        let mut request = Vec::with_capacity(7);
        request.push(OP_CONNECT);
        request.extend_from_slice(&7u16.to_be_bytes());
        request.push(OBEX_VERSION);
        request.push(0); // flags
        request.extend_from_slice(&(OUR_MAX_PACKET as u16).to_be_bytes());
        send(&mut stream, &request)?;
        let (code, payload) = read_response(&mut stream)?;
        if code != RESPONSE_SUCCESS {
            return Err(rejected_or_invalid(code));
        }
        // Version, flags, maximum packet length, then optional headers.
        let [_version, _flags, high, low, headers @ ..] = payload.as_slice() else {
            return Err(ObexError::Protocol("connect response is too short".into()));
        };
        let peer_max = usize::from(u16::from_be_bytes([*high, *low]));
        if peer_max < MIN_PACKET {
            return Err(ObexError::Protocol(format!(
                "the phone offered a packet size of {peer_max} bytes, below the OBEX minimum of {MIN_PACKET}"
            )));
        }
        Ok(Self {
            stream,
            max_packet: peer_max.min(OUR_MAX_PACKET),
            connection_id: find_connection_id(headers)?,
        })
    }

    /// The negotiated packet size.
    #[cfg(test)]
    fn max_packet(&self) -> usize {
        self.max_packet
    }

    /// Sends one file: `length` bytes from `source`, announced as `name`.
    /// `progress(sent, total)` runs after the phone acknowledges each packet.
    /// `cancel` is checked before every packet; on cancellation the transfer
    /// is aborted on the wire first.
    pub fn put(
        &mut self,
        name: &str,
        length: u64,
        source: &mut impl Read,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ObexError> {
        if length > MAX_FILE_BYTES {
            return Err(ObexError::TooLarge);
        }
        let first_headers = self.first_put_headers(name, length)?;
        // Opcode/length prefix, one body-style header prefix, and the headers
        // that ride only on the first packet.
        let later_headers = self.connection_header();
        progress(0, length);
        let mut sent = 0u64;
        let mut buffer = Vec::new();
        let mut packet = Vec::new();
        loop {
            if cancel.load(Ordering::Relaxed) {
                self.abort();
                return Err(ObexError::Cancelled);
            }
            let headers = if sent == 0 {
                &first_headers
            } else {
                &later_headers
            };
            let overhead = PACKET_PREFIX + headers.len() + 3;
            if overhead >= self.max_packet {
                return Err(ObexError::InvalidName);
            }
            let remaining = length - sent;
            let take = remaining.min((self.max_packet - overhead) as u64) as usize;
            buffer.resize(take, 0);
            source.read_exact(&mut buffer).map_err(|error| {
                if error.kind() == io::ErrorKind::UnexpectedEof {
                    ObexError::SourceChanged
                } else {
                    ObexError::Source(error)
                }
            })?;
            let last = remaining == take as u64;

            packet.clear();
            packet.push(if last { OP_PUT_FINAL } else { OP_PUT });
            packet.extend_from_slice(&((overhead + take) as u16).to_be_bytes());
            packet.extend_from_slice(headers);
            packet.push(if last {
                HEADER_END_OF_BODY
            } else {
                HEADER_BODY
            });
            packet.extend_from_slice(&((3 + take) as u16).to_be_bytes());
            packet.extend_from_slice(&buffer);
            send(&mut self.stream, &packet)?;

            let (code, _) = read_response(&mut self.stream)?;
            match (code, last) {
                (RESPONSE_CONTINUE, false) | (RESPONSE_SUCCESS, true) => {}
                (RESPONSE_SUCCESS, false) => {
                    return Err(ObexError::Protocol(
                        "the phone ended the transfer before the file was complete".into(),
                    ));
                }
                (RESPONSE_CONTINUE, true) => {
                    return Err(ObexError::Protocol(
                        "the phone did not confirm the finished file".into(),
                    ));
                }
                (code, _) => return Err(rejected_or_invalid(code)),
            }
            sent += take as u64;
            progress(sent, length);
            if last {
                return Ok(());
            }
        }
    }

    /// Closes the OBEX session. Phones commonly drop the link right after a
    /// successful push, so callers treat a failure here as non-fatal.
    pub fn disconnect(&mut self) -> Result<(), ObexError> {
        let headers = self.connection_header();
        let mut request = vec![OP_DISCONNECT];
        request.extend_from_slice(&((PACKET_PREFIX + headers.len()) as u16).to_be_bytes());
        request.extend_from_slice(&headers);
        send(&mut self.stream, &request)?;
        let (code, _) = read_response(&mut self.stream)?;
        if code == RESPONSE_SUCCESS {
            Ok(())
        } else {
            Err(rejected_or_invalid(code))
        }
    }

    /// Best-effort ABORT; the transfer is already being abandoned.
    fn abort(&mut self) {
        let headers = self.connection_header();
        let mut request = vec![OP_ABORT];
        request.extend_from_slice(&((PACKET_PREFIX + headers.len()) as u16).to_be_bytes());
        request.extend_from_slice(&headers);
        if send(&mut self.stream, &request).is_ok() {
            let _ = read_response(&mut self.stream);
        }
    }

    fn connection_header(&self) -> Vec<u8> {
        self.connection_id.map_or_else(Vec::new, |id| {
            let mut header = vec![HEADER_CONNECTION_ID];
            header.extend_from_slice(&id.to_be_bytes());
            header
        })
    }

    /// Connection id (when the peer issued one), Name and Length, in the
    /// order the specification requires.
    fn first_put_headers(&self, name: &str, length: u64) -> Result<Vec<u8>, ObexError> {
        let units = valid_name_units(name)?;
        let mut headers = self.connection_header();
        headers.push(HEADER_NAME);
        // Header id, length, UTF-16BE units and a two-byte terminator.
        headers.extend_from_slice(&((3 + 2 * (units.len() + 1)) as u16).to_be_bytes());
        for unit in &units {
            headers.extend_from_slice(&unit.to_be_bytes());
        }
        headers.extend_from_slice(&[0, 0]);
        headers.push(HEADER_LENGTH);
        headers.extend_from_slice(&(length as u32).to_be_bytes());
        Ok(headers)
    }
}

fn valid_name_units(name: &str) -> Result<Vec<u16>, ObexError> {
    let units: Vec<u16> = name.encode_utf16().collect();
    if units.is_empty()
        || units.len() > MAX_NAME_UNITS
        || name
            .chars()
            .any(|c| matches!(c, '/' | '\\') || c.is_control())
    {
        return Err(ObexError::InvalidName);
    }
    Ok(units)
}

fn send(stream: &mut impl Write, packet: &[u8]) -> Result<(), ObexError> {
    stream.write_all(packet)?;
    stream.flush()?;
    Ok(())
}

/// One response packet: its code and everything after the three-byte prefix.
fn read_response(stream: &mut impl Read) -> Result<(u8, Vec<u8>), ObexError> {
    let mut prefix = [0u8; PACKET_PREFIX];
    stream.read_exact(&mut prefix)?;
    let length = usize::from(u16::from_be_bytes([prefix[1], prefix[2]]));
    if !(PACKET_PREFIX..=OUR_MAX_PACKET).contains(&length) {
        return Err(ObexError::Protocol(format!(
            "response length {length} is outside the negotiated limit"
        )));
    }
    let mut payload = vec![0u8; length - PACKET_PREFIX];
    stream.read_exact(&mut payload)?;
    Ok((prefix[0], payload))
}

/// A final response other than Success/Continue is a peer rejection; a code
/// without the final bit is not a response at all.
fn rejected_or_invalid(code: u8) -> ObexError {
    if code & 0x80 == 0 {
        ObexError::Protocol(format!("response code 0x{code:02X} is not final"))
    } else {
        ObexError::Rejected { code }
    }
}

/// Walks response headers (bounds-checked) for the Connection Id.
fn find_connection_id(mut headers: &[u8]) -> Result<Option<u32>, ObexError> {
    let malformed = || ObexError::Protocol("malformed header".into());
    while let Some((&id, rest)) = headers.split_first() {
        let (value, rest) = match id >> 6 {
            // Null-terminated Unicode text and byte sequences carry a 16-bit
            // length that includes the three-byte header prefix.
            0 | 1 => {
                let length = rest
                    .get(..2)
                    .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
                    .ok_or_else(malformed)?;
                if length < 3 || length - 1 > rest.len() {
                    return Err(malformed());
                }
                rest[2..].split_at(length - 3)
            }
            2 => rest.split_at_checked(1).ok_or_else(malformed)?,
            _ => rest.split_at_checked(4).ok_or_else(malformed)?,
        };
        if id == HEADER_CONNECTION_ID {
            let bytes: [u8; 4] = value.try_into().map_err(|_| malformed())?;
            return Ok(Some(u32::from_be_bytes(bytes)));
        }
        headers = rest;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// Scripted peer: every packet the client writes is recorded and answered
    /// by `respond(packet_index, packet)`.
    struct FakePeer<F: FnMut(usize, &[u8]) -> Vec<u8>> {
        packets: Vec<Vec<u8>>,
        replies: VecDeque<u8>,
        respond: F,
    }

    impl<F: FnMut(usize, &[u8]) -> Vec<u8>> FakePeer<F> {
        fn new(respond: F) -> Self {
            Self {
                packets: Vec::new(),
                replies: VecDeque::new(),
                respond,
            }
        }
    }

    impl<F: FnMut(usize, &[u8]) -> Vec<u8>> Read for FakePeer<F> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let count = buf.len().min(self.replies.len());
            for slot in &mut buf[..count] {
                *slot = self.replies.pop_front().unwrap();
            }
            Ok(count)
        }
    }

    impl<F: FnMut(usize, &[u8]) -> Vec<u8>> Write for FakePeer<F> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let reply = (self.respond)(self.packets.len(), buf);
            self.packets.push(buf.to_vec());
            self.replies.extend(reply);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn response(code: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![code];
        out.extend_from_slice(&((3 + payload.len()) as u16).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn connect_reply(max: u16, extra: &[u8]) -> Vec<u8> {
        let mut payload = vec![OBEX_VERSION, 0];
        payload.extend_from_slice(&max.to_be_bytes());
        payload.extend_from_slice(extra);
        response(RESPONSE_SUCCESS, &payload)
    }

    /// Accepts the connect, then Continue for every non-final PUT and Success
    /// for the final one.
    fn accepting_peer(max: u16) -> FakePeer<impl FnMut(usize, &[u8]) -> Vec<u8>> {
        FakePeer::new(move |index, packet| match (index, packet[0]) {
            (0, OP_CONNECT) => connect_reply(max, &[]),
            (_, OP_PUT) => response(RESPONSE_CONTINUE, &[]),
            (_, OP_PUT_FINAL) => response(RESPONSE_SUCCESS, &[]),
            (_, OP_ABORT | OP_DISCONNECT) => response(RESPONSE_SUCCESS, &[]),
            other => panic!("unexpected packet {other:?}"),
        })
    }

    struct Parsed {
        name: Option<String>,
        length: Option<u32>,
        connection_id: Option<u32>,
        body: Vec<u8>,
        end_of_body: bool,
    }

    /// Decodes a PUT packet, checking its length field and header layout.
    fn parse_put(packet: &[u8]) -> Parsed {
        assert_eq!(
            usize::from(u16::from_be_bytes([packet[1], packet[2]])),
            packet.len(),
            "packet length field"
        );
        let mut parsed = Parsed {
            name: None,
            length: None,
            connection_id: None,
            body: Vec::new(),
            end_of_body: false,
        };
        let mut rest = &packet[3..];
        while let Some((&id, tail)) = rest.split_first() {
            let (value, next) = match id >> 6 {
                0 | 1 => {
                    let len = usize::from(u16::from_be_bytes([tail[0], tail[1]]));
                    tail[2..].split_at(len - 3)
                }
                2 => tail.split_at(1),
                _ => tail.split_at(4),
            };
            match id {
                HEADER_NAME => {
                    let units: Vec<u16> = value
                        .chunks(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    assert_eq!(units.last(), Some(&0), "name is null-terminated");
                    parsed.name = Some(String::from_utf16(&units[..units.len() - 1]).unwrap());
                }
                HEADER_LENGTH => {
                    parsed.length = Some(u32::from_be_bytes(value.try_into().unwrap()))
                }
                HEADER_CONNECTION_ID => {
                    parsed.connection_id = Some(u32::from_be_bytes(value.try_into().unwrap()));
                }
                HEADER_BODY | HEADER_END_OF_BODY => {
                    parsed.end_of_body = id == HEADER_END_OF_BODY;
                    parsed.body.extend_from_slice(value);
                }
                other => panic!("unexpected header 0x{other:02X}"),
            }
            rest = next;
        }
        parsed
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    fn put(
        client: &mut Client<impl Read + Write>,
        name: &str,
        data: &[u8],
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<(), ObexError> {
        client.put(name, data.len() as u64, &mut &data[..], cancel, progress)
    }

    #[test]
    fn connect_sends_version_one_and_our_packet_limit() {
        let peer = accepting_peer(0xFFFF);
        let client = Client::connect(peer).unwrap();
        assert_eq!(client.max_packet(), OUR_MAX_PACKET);
        assert_eq!(
            client.stream.packets[0],
            [0x80, 0x00, 0x07, 0x10, 0x00, 0x20, 0x00]
        );
    }

    #[test]
    fn small_file_goes_in_one_final_packet_with_name_length_and_body() {
        let data = pattern(100);
        let mut client = Client::connect(accepting_peer(0xFFFF)).unwrap();
        let mut seen = Vec::new();
        put(
            &mut client,
            "note.txt",
            &data,
            &AtomicBool::new(false),
            &mut |s, t| {
                seen.push((s, t));
            },
        )
        .unwrap();
        assert_eq!(client.stream.packets.len(), 2);
        let packet = &client.stream.packets[1];
        assert_eq!(packet[0], OP_PUT_FINAL);
        let parsed = parse_put(packet);
        assert_eq!(parsed.name.as_deref(), Some("note.txt"));
        assert_eq!(parsed.length, Some(100));
        assert!(parsed.end_of_body);
        assert_eq!(parsed.body, data);
        assert_eq!(seen, [(0, 100), (100, 100)]);
    }

    #[test]
    fn chunks_never_exceed_the_peers_negotiated_maximum_and_reassemble() {
        let data = pattern(10_000);
        let mut client = Client::connect(accepting_peer(1000)).unwrap();
        assert_eq!(client.max_packet(), 1000);
        let mut seen = Vec::new();
        put(
            &mut client,
            "photo.jpg",
            &data,
            &AtomicBool::new(false),
            &mut |s, t| {
                seen.push((s, t));
            },
        )
        .unwrap();

        let puts = &client.stream.packets[1..];
        assert!(puts.len() > 10);
        let mut body = Vec::new();
        for (index, packet) in puts.iter().enumerate() {
            assert!(
                packet.len() <= 1000,
                "packet {index} is {} bytes",
                packet.len()
            );
            let last = index == puts.len() - 1;
            assert_eq!(packet[0], if last { OP_PUT_FINAL } else { OP_PUT });
            let parsed = parse_put(packet);
            assert_eq!(parsed.end_of_body, last);
            // Name and Length ride only on the first packet.
            assert_eq!(parsed.name.is_some(), index == 0);
            assert_eq!(parsed.length.is_some(), index == 0);
            body.extend_from_slice(&parsed.body);
        }
        assert_eq!(body, data);
        assert!(seen.windows(2).all(|w| w[0].0 < w[1].0 || w[0].0 == 0));
        assert_eq!(seen.last(), Some(&(10_000, 10_000)));
        // The first packet is filled to the limit, not left short.
        assert_eq!(puts[0].len(), 1000);
    }

    #[test]
    fn empty_file_sends_one_empty_end_of_body() {
        let mut client = Client::connect(accepting_peer(0x1000)).unwrap();
        put(
            &mut client,
            "empty.bin",
            &[],
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        let parsed = parse_put(&client.stream.packets[1]);
        assert_eq!(client.stream.packets[1][0], OP_PUT_FINAL);
        assert_eq!(parsed.length, Some(0));
        assert!(parsed.end_of_body && parsed.body.is_empty());
    }

    #[test]
    fn unicode_names_are_utf16be_with_surrogate_pairs() {
        let name = "résumé 写真 😀.jpg";
        let mut client = Client::connect(accepting_peer(0x1000)).unwrap();
        put(
            &mut client,
            name,
            b"x",
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        let packet = &client.stream.packets[1];
        let expected: Vec<u8> = name
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_be_bytes)
            .collect();
        assert!(
            packet.windows(expected.len()).any(|w| w == expected),
            "Name header must hold the UTF-16BE, null-terminated name"
        );
        assert_eq!(parse_put(packet).name.as_deref(), Some(name));
    }

    #[test]
    fn peer_connection_id_is_the_first_header_of_every_packet() {
        let peer = FakePeer::new(|index, packet| match (index, packet[0]) {
            (0, OP_CONNECT) => connect_reply(512, &[HEADER_CONNECTION_ID, 0, 0, 0x12, 0x34]),
            (_, OP_PUT) => response(RESPONSE_CONTINUE, &[]),
            _ => response(RESPONSE_SUCCESS, &[]),
        });
        let mut client = Client::connect(peer).unwrap();
        put(
            &mut client,
            "a.bin",
            &pattern(1500),
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        for packet in &client.stream.packets[1..] {
            assert_eq!(packet[3], HEADER_CONNECTION_ID);
            assert_eq!(parse_put(packet).connection_id, Some(0x1234));
        }
    }

    #[test]
    fn rejection_mid_transfer_stops_sending_and_names_the_cause() {
        let peer = FakePeer::new(|index, packet| match (index, packet[0]) {
            (0, OP_CONNECT) => connect_reply(512, &[]),
            (1 | 2, OP_PUT) => response(RESPONSE_CONTINUE, &[]),
            _ => response(0xC3, &[]),
        });
        let mut client = Client::connect(peer).unwrap();
        let error = put(
            &mut client,
            "big.bin",
            &pattern(5000),
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, ObexError::Rejected { code: 0xC3 }));
        assert!(error.to_string().contains("declined"));
        assert_eq!(
            client.stream.packets.len(),
            4,
            "nothing is sent after the refusal"
        );
    }

    #[test]
    fn error_codes_have_clear_messages() {
        assert!(rejection_message(0xC1).contains("Pair"));
        assert!(rejection_message(0xCD).contains("too large"));
        assert!(rejection_message(0xE0).contains("storage"));
        assert!(rejection_message(0xD0).contains("0xD0"));
    }

    #[test]
    fn connect_refusal_is_reported() {
        let peer = FakePeer::new(|_, _| response(0xC1, &[]));
        let Err(error) = Client::connect(peer) else {
            panic!("connect must fail")
        };
        assert!(matches!(error, ObexError::Rejected { code: 0xC1 }));
    }

    #[test]
    fn success_before_the_last_chunk_is_a_protocol_error() {
        let peer = FakePeer::new(|index, _| {
            if index == 0 {
                connect_reply(512, &[])
            } else {
                response(RESPONSE_SUCCESS, &[])
            }
        });
        let mut client = Client::connect(peer).unwrap();
        let error = put(
            &mut client,
            "a.bin",
            &pattern(2000),
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, ObexError::Protocol(_)));
    }

    #[test]
    fn packet_limit_below_the_obex_minimum_is_refused() {
        let peer = FakePeer::new(|_, _| connect_reply(100, &[]));
        assert!(matches!(Client::connect(peer), Err(ObexError::Protocol(_))));
    }

    #[test]
    fn oversized_or_truncated_responses_are_refused() {
        let peer = FakePeer::new(|_, _| vec![RESPONSE_SUCCESS, 0xFF, 0xFF]);
        assert!(matches!(Client::connect(peer), Err(ObexError::Protocol(_))));
        let peer = FakePeer::new(|_, _| vec![RESPONSE_SUCCESS, 0x00, 0x20, 0x10]);
        assert!(matches!(Client::connect(peer), Err(ObexError::Io(_))));
    }

    #[test]
    fn malformed_connect_headers_are_refused() {
        let peer = FakePeer::new(|_, _| connect_reply(512, &[0x48, 0x00, 0x40, 1, 2]));
        assert!(matches!(Client::connect(peer), Err(ObexError::Protocol(_))));
    }

    #[test]
    fn cancellation_is_checked_between_packets_and_aborts_the_transfer() {
        let cancel = AtomicBool::new(false);
        let mut client = Client::connect(accepting_peer(512)).unwrap();
        let error = put(
            &mut client,
            "big.bin",
            &pattern(5000),
            &cancel,
            &mut |sent, _| {
                if sent > 0 {
                    cancel.store(true, Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, ObexError::Cancelled));
        let packets = &client.stream.packets;
        // Connect, exactly one data packet, then the abort.
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[2], [OP_ABORT, 0, 3]);
    }

    #[test]
    fn cancelling_before_the_first_packet_sends_no_data() {
        let mut client = Client::connect(accepting_peer(512)).unwrap();
        let error = put(
            &mut client,
            "a.bin",
            &pattern(10),
            &AtomicBool::new(true),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, ObexError::Cancelled));
        assert_eq!(client.stream.packets.len(), 2);
        assert_eq!(client.stream.packets[1][0], OP_ABORT);
    }

    #[test]
    fn invalid_names_and_oversized_files_never_reach_the_wire() {
        let mut client = Client::connect(accepting_peer(512)).unwrap();
        let cancel = AtomicBool::new(false);
        for name in ["", "a/b.txt", "a\\b.txt", "bad\nname", &"x".repeat(256)] {
            let error = put(&mut client, name, b"x", &cancel, &mut |_, _| {}).unwrap_err();
            assert!(matches!(error, ObexError::InvalidName), "{name:?}");
        }
        let error = client
            .put(
                "huge.bin",
                MAX_FILE_BYTES + 1,
                &mut io::empty(),
                &cancel,
                &mut |_, _| {},
            )
            .unwrap_err();
        assert!(matches!(error, ObexError::TooLarge));
        assert_eq!(client.stream.packets.len(), 1, "only the connect was sent");
    }

    #[test]
    fn a_name_that_cannot_fit_the_negotiated_packet_is_refused() {
        // 255 UTF-16 units need 513 name bytes; the smallest legal packet is 255.
        let mut client = Client::connect(accepting_peer(255)).unwrap();
        let error = put(
            &mut client,
            &"x".repeat(255),
            b"x",
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, ObexError::InvalidName));
    }

    #[test]
    fn a_file_that_shrinks_while_sending_is_reported() {
        let mut client = Client::connect(accepting_peer(512)).unwrap();
        let data = pattern(100);
        let error = client
            .put(
                "short.bin",
                1000,
                &mut &data[..],
                &AtomicBool::new(false),
                &mut |_, _| {},
            )
            .unwrap_err();
        assert!(matches!(error, ObexError::SourceChanged));
    }

    #[test]
    fn disconnect_carries_the_connection_id() {
        let mut client = Client::connect(accepting_peer(512)).unwrap();
        client.connection_id = Some(7);
        client.disconnect().unwrap();
        assert_eq!(
            client.stream.packets[1],
            [OP_DISCONNECT, 0, 8, HEADER_CONNECTION_ID, 0, 0, 0, 7]
        );
    }
}
