//! The part of the control endpoint that needs no hardware: what a SETUP
//! packet asks for (USB 2.0, chapter 9), and the descriptors that describe
//! the helper. No register access here, so its tests (at the end) run on
//! the computer, in `tool/helper-tests`, which includes this file with
//! `#[path]`.

pub use prime_protocol::PRODUCT;
use prime_protocol::{EP_IN, EP_OUT, INTERFACE, PID, REQUEST_RESET, VID};

pub const MANUFACTURER: &str = "hp-prime-g2";

/// Max packet size of the control endpoint.
pub const CONTROL_PACKET: usize = 64;
/// Room for the longest reply on the control endpoint.
pub const CONTROL_BYTES: usize = 256;

// Standard requests.
const GET_STATUS: u8 = 0;
const CLEAR_FEATURE: u8 = 1;
const SET_FEATURE: u8 = 3;
const SET_ADDRESS: u8 = 5;
const GET_DESCRIPTOR: u8 = 6;
const GET_CONFIGURATION: u8 = 8;
const SET_CONFIGURATION: u8 = 9;
const GET_INTERFACE: u8 = 10;
const SET_INTERFACE: u8 = 11;
/// The feature of CLEAR_FEATURE and SET_FEATURE for endpoints.
const ENDPOINT_HALT: u16 = 0;

// Descriptor types.
const DEVICE: u8 = 1;
const CONFIGURATION: u8 = 2;
const STRING: u8 = 3;
const INTERFACE_DESCRIPTOR: u8 = 4;
const ENDPOINT: u8 = 5;
const DEVICE_QUALIFIER: u8 = 6;
const OTHER_SPEED_CONFIGURATION: u8 = 7;

/// Bulk packet sizes.
pub const HIGH_SPEED_PACKET: u16 = 512;
pub const FULL_SPEED_PACKET: u16 = 64;

/// The 8 bytes of a SETUP packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub request_type: u8,
    pub request: u8,
    pub value: u16,
    pub index: u16,
    pub length: u16,
}

impl Setup {
    pub fn parse(bytes: [u8; 8]) -> Setup {
        Setup {
            request_type: bytes[0],
            request: bytes[1],
            value: u16::from_le_bytes([bytes[2], bytes[3]]),
            index: u16::from_le_bytes([bytes[4], bytes[5]]),
            length: u16::from_le_bytes([bytes[6], bytes[7]]),
        }
    }
}

/// What a SETUP packet asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    GetDescriptor {
        kind: u8,
        index: u8,
    },
    SetAddress(u8),
    GetConfiguration,
    SetConfiguration(u8),
    GetDeviceStatus,
    GetInterfaceStatus,
    GetEndpointStatus(u8),
    /// SET_FEATURE (`halt`) or CLEAR_FEATURE of ENDPOINT_HALT.
    Halt {
        endpoint: u8,
        halt: bool,
    },
    GetInterface,
    /// SET_INTERFACE of our interface, with this alternate setting.
    SetInterface(u16),
    /// [`prime_protocol::REQUEST_RESET`].
    Reset,
    /// Anything else: answered with a STALL.
    Unsupported,
}

/// Decodes a SETUP packet. Requests with fields that USB says must be zero,
/// or for another interface, are [`Request::Unsupported`].
pub fn decode(setup: &Setup) -> Request {
    let Setup {
        request_type,
        request,
        value,
        index,
        length,
    } = *setup;
    let interface = index == u16::from(INTERFACE);
    match (request_type, request) {
        (0x80, GET_DESCRIPTOR) => Request::GetDescriptor {
            kind: (value >> 8) as u8,
            index: value as u8,
        },
        (0x00, SET_ADDRESS) if value <= 127 && index == 0 && length == 0 => {
            Request::SetAddress(value as u8)
        }
        (0x80, GET_CONFIGURATION) if value == 0 && index == 0 => Request::GetConfiguration,
        (0x00, SET_CONFIGURATION) if value <= 0xFF && index == 0 && length == 0 => {
            Request::SetConfiguration(value as u8)
        }
        (0x80, GET_STATUS) if value == 0 && index == 0 => Request::GetDeviceStatus,
        (0x81, GET_STATUS) if value == 0 && interface => Request::GetInterfaceStatus,
        (0x82, GET_STATUS) if value == 0 && index <= 0xFF => {
            Request::GetEndpointStatus(index as u8)
        }
        (0x02, CLEAR_FEATURE | SET_FEATURE)
            if value == ENDPOINT_HALT && index <= 0xFF && length == 0 =>
        {
            Request::Halt {
                endpoint: index as u8,
                halt: request == SET_FEATURE,
            }
        }
        (0x81, GET_INTERFACE) if value == 0 && interface => Request::GetInterface,
        (0x01, SET_INTERFACE) if interface && length == 0 => Request::SetInterface(value),
        (0x41, REQUEST_RESET) if interface && length == 0 => Request::Reset,
        _ => Request::Unsupported,
    }
}

// The descriptors as USB 2.0 (chapter 9.6) lays them out: one line per
// field, multi-byte fields little-endian.

/// The device descriptor: USB 2.00, the class is in the interface, control
/// packets of 64 bytes, strings 1 to 3, one configuration.
#[rustfmt::skip]
const DEVICE_BYTES: [u8; 18] = [
    18, DEVICE,
    0x00, 0x02,                         // bcdUSB 2.00
    0, 0, 0,                            // class, subclass, protocol
    CONTROL_PACKET as u8,
    VID as u8, (VID >> 8) as u8,
    PID as u8, (PID >> 8) as u8,
    0x00, 0x01,                         // bcdDevice 1.00
    1, 2, 3,                            // manufacturer, product, serial
    1,                                  // configurations
];

/// The device qualifier: how the device looks at the other speed (the same,
/// apart from the bulk packet size in the other-speed configuration).
#[rustfmt::skip]
const QUALIFIER_BYTES: [u8; 10] = [
    10, DEVICE_QUALIFIER,
    0x00, 0x02,                         // bcdUSB 2.00
    0, 0, 0,                            // class, subclass, protocol
    CONTROL_PACKET as u8,
    1,                                  // configurations
    0,
];

/// The configuration with its interface and the two bulk endpoints, as
/// descriptor type `kind` (configuration or other-speed configuration).
/// Bus powered, 100 mA, so GET_STATUS says "not self powered".
#[rustfmt::skip]
fn configuration(kind: u8, packet: u16) -> [u8; 32] {
    let [low, high] = packet.to_le_bytes();
    [
        9, kind,
        32, 0,                          // wTotalLength: all 4 descriptors
        1,                              // interfaces
        1,                              // bConfigurationValue
        0,                              // no string
        0x80,                           // bus powered, no remote wakeup
        50,                             // 100 mA
        9, INTERFACE_DESCRIPTOR,
        INTERFACE,
        0,                              // alternate setting
        2,                              // endpoints
        0xFF, 0, 0,                     // vendor class, subclass, protocol
        0,                              // no string
        7, ENDPOINT,
        EP_OUT,
        2,                              // bulk
        low, high,                      // packet size
        0,
        7, ENDPOINT,
        EP_IN,
        2,
        low, high,
        0,
    ]
}

/// Writes the descriptor GET_DESCRIPTOR asks for to `out` and returns its
/// length (cut to `out.len()`), or `None` if there is no such descriptor:
/// then the request is stalled. `high_speed` is the current speed, `serial`
/// the chip ID, sent as 16 hex digits.
pub fn descriptor(
    kind: u8,
    index: u8,
    high_speed: bool,
    serial: u64,
    out: &mut [u8],
) -> Option<usize> {
    let (this, other) = if high_speed {
        (HIGH_SPEED_PACKET, FULL_SPEED_PACKET)
    } else {
        (FULL_SPEED_PACKET, HIGH_SPEED_PACKET)
    };
    let length = match (kind, index) {
        (DEVICE, 0) => copy(&DEVICE_BYTES, out),
        (CONFIGURATION, 0) => copy(&configuration(CONFIGURATION, this), out),
        (DEVICE_QUALIFIER, 0) => copy(&QUALIFIER_BYTES, out),
        (OTHER_SPEED_CONFIGURATION, 0) => {
            copy(&configuration(OTHER_SPEED_CONFIGURATION, other), out)
        }
        (STRING, 0) => copy(&[4, STRING, 0x09, 0x04], out), // English (US)
        (STRING, 1) => string(MANUFACTURER.as_bytes(), out),
        (STRING, 2) => string(PRODUCT.as_bytes(), out),
        (STRING, 3) => string(&hex(serial), out),
        _ => return None,
    };
    Some(length)
}

fn copy(bytes: &[u8], out: &mut [u8]) -> usize {
    let length = bytes.len().min(out.len());
    out[..length].copy_from_slice(&bytes[..length]);
    length
}

/// A string descriptor: ASCII `text` as UTF-16LE.
fn string(text: &[u8], out: &mut [u8]) -> usize {
    let length = (2 + 2 * text.len()).min(out.len()).min(254) & !1;
    if length < 2 {
        return 0;
    }
    out[0] = length as u8;
    out[1] = STRING;
    let (pairs, _) = out[2..length].as_chunks_mut::<2>();
    for (pair, &letter) in pairs.iter_mut().zip(text) {
        *pair = [letter, 0];
    }
    length
}

/// `value` as 16 upper-case hex digits, like `prime` writes the chip ID.
fn hex(value: u64) -> [u8; 16] {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    core::array::from_fn(|n| DIGITS[(value >> (60 - 4 * n) & 0xF) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERIAL: u64 = 0x0123_4567_89AB_CDEF;

    fn request(bytes: [u8; 8]) -> Request {
        decode(&Setup::parse(bytes))
    }

    #[test]
    fn decoding() {
        use Request::*;
        // The bytes as they come: type, request, value, index, length.
        let cases = [
            (
                [0x80, 6, 0, 1, 0, 0, 64, 0],
                GetDescriptor { kind: 1, index: 0 },
            ),
            (
                [0x80, 6, 3, 3, 9, 4, 255, 0],
                GetDescriptor { kind: 3, index: 3 },
            ),
            // Windows' MS OS string: decoded here, refused by `descriptor`.
            (
                [0x80, 6, 0xEE, 3, 0, 0, 18, 0],
                GetDescriptor {
                    kind: 3,
                    index: 0xEE,
                },
            ),
            ([0x00, 5, 7, 0, 0, 0, 0, 0], SetAddress(7)),
            ([0x00, 5, 128, 0, 0, 0, 0, 0], Unsupported),
            ([0x00, 5, 7, 0, 0, 0, 1, 0], Unsupported),
            ([0x80, 8, 0, 0, 0, 0, 1, 0], GetConfiguration),
            ([0x00, 9, 1, 0, 0, 0, 0, 0], SetConfiguration(1)),
            ([0x00, 9, 0, 0, 0, 0, 0, 0], SetConfiguration(0)),
            ([0x00, 9, 0, 1, 0, 0, 0, 0], Unsupported),
            ([0x80, 0, 0, 0, 0, 0, 2, 0], GetDeviceStatus),
            ([0x81, 0, 0, 0, 0, 0, 2, 0], GetInterfaceStatus),
            ([0x81, 0, 0, 0, 1, 0, 2, 0], Unsupported),
            ([0x82, 0, 0, 0, 0x81, 0, 2, 0], GetEndpointStatus(0x81)),
            (
                [0x02, 1, 0, 0, 0x81, 0, 0, 0],
                Halt {
                    endpoint: 0x81,
                    halt: false,
                },
            ),
            (
                [0x02, 3, 0, 0, 0x01, 0, 0, 0],
                Halt {
                    endpoint: 0x01,
                    halt: true,
                },
            ),
            ([0x02, 1, 1, 0, 0x81, 0, 0, 0], Unsupported),
            ([0x81, 10, 0, 0, 0, 0, 1, 0], GetInterface),
            ([0x01, 11, 0, 0, 0, 0, 0, 0], SetInterface(0)),
            ([0x01, 11, 1, 0, 0, 0, 0, 0], SetInterface(1)),
            ([0x41, REQUEST_RESET, 0, 0, INTERFACE, 0, 0, 0], Reset),
            // Another interface, with data, to the device, or an IN request.
            ([0x41, REQUEST_RESET, 0, 0, 1, 0, 0, 0], Unsupported),
            ([0x41, REQUEST_RESET, 0, 0, 0, 0, 1, 0], Unsupported),
            ([0x40, REQUEST_RESET, 0, 0, 0, 0, 0, 0], Unsupported),
            ([0xC1, REQUEST_RESET, 0, 0, 0, 0, 0, 0], Unsupported),
        ];
        for (bytes, expected) in cases {
            assert_eq!(request(bytes), expected, "{bytes:02x?}");
        }
    }

    fn get(kind: u8, index: u8, high_speed: bool) -> Option<Vec<u8>> {
        let mut out = [0; CONTROL_BYTES];
        descriptor(kind, index, high_speed, SERIAL, &mut out).map(|length| out[..length].to_vec())
    }

    fn utf16(text: &str) -> Vec<u8> {
        let mut bytes = vec![(2 + 2 * text.len()) as u8, STRING];
        for letter in text.bytes() {
            bytes.extend([letter, 0]);
        }
        bytes
    }

    #[test]
    fn descriptors() {
        let ([vid_low, vid_high], [pid_low, pid_high]) = (VID.to_le_bytes(), PID.to_le_bytes());
        #[rustfmt::skip]
        let device = [
            18, 1, 0, 2, 0, 0, 0, 64, vid_low, vid_high, pid_low, pid_high, 0, 1, 1, 2, 3, 1,
        ];
        assert_eq!(get(DEVICE, 0, true).unwrap(), device);
        #[rustfmt::skip]
        let configuration = [
            9, 2, 32, 0, 1, 1, 0, 0x80, 50,
            9, 4, INTERFACE, 0, 2, 0xFF, 0, 0, 0,
            7, 5, EP_OUT, 2, 0, 2, 0,
            7, 5, EP_IN, 2, 0, 2, 0,
        ];
        assert_eq!(get(CONFIGURATION, 0, true).unwrap(), configuration);
        // The bulk packet size of the current speed in the configuration,
        // of the other one in the other-speed configuration, which is the
        // same apart from that and its type.
        for (high_speed, this, other) in [(true, [0, 2], [64, 0]), (false, [64, 0], [0, 2])] {
            let configuration = get(CONFIGURATION, 0, high_speed).unwrap();
            let mut other_speed = get(OTHER_SPEED_CONFIGURATION, 0, high_speed).unwrap();
            assert_eq!(other_speed[1], OTHER_SPEED_CONFIGURATION);
            other_speed[1] = CONFIGURATION;
            for at in [22, 29] {
                assert_eq!(configuration[at..at + 2], this);
                assert_eq!(other_speed[at..at + 2], other);
                other_speed[at..at + 2].copy_from_slice(&this);
            }
            assert_eq!(other_speed, configuration);
        }
        let qualifier = [10, 6, 0, 2, 0, 0, 0, 64, 1, 0];
        assert_eq!(get(DEVICE_QUALIFIER, 0, true).unwrap(), qualifier);
        assert_eq!(get(STRING, 0, true).unwrap(), [4, 3, 0x09, 0x04]);
        assert_eq!(get(STRING, 1, true).unwrap(), utf16("hp-prime-g2"));
        assert_eq!(get(STRING, 2, true).unwrap(), utf16("prime helper"));
        assert_eq!(get(STRING, 3, true).unwrap(), utf16("0123456789ABCDEF"));
        // What the helper does not have is stalled: more strings, BOS (15),
        // debug (10), other indexes.
        for (kind, index) in [(STRING, 4), (STRING, 0xEE), (15, 0), (10, 0), (DEVICE, 1)] {
            assert_eq!(get(kind, index, true), None, "{kind} {index}");
        }
        // Each one's own length is right.
        for (kind, index) in [(DEVICE, 0), (DEVICE_QUALIFIER, 0), (STRING, 0), (STRING, 3)] {
            let bytes = get(kind, index, false).unwrap();
            assert_eq!(usize::from(bytes[0]), bytes.len());
        }
        for kind in [CONFIGURATION, OTHER_SPEED_CONFIGURATION] {
            let bytes = get(kind, 0, false).unwrap();
            assert_eq!(
                usize::from(u16::from_le_bytes([bytes[2], bytes[3]])),
                bytes.len()
            );
        }
    }

    #[test]
    fn cut_to_the_room() {
        let mut small = [0; 9];
        assert_eq!(
            descriptor(CONFIGURATION, 0, true, SERIAL, &mut small),
            Some(9)
        );
        assert_eq!(small, [9, 2, 32, 0, 1, 1, 0, 0x80, 50]);
        // A string keeps whole letters.
        let mut odd = [0; 7];
        assert_eq!(descriptor(STRING, 1, true, SERIAL, &mut odd), Some(6));
        assert_eq!(odd[..6], [6, 3, b'h', 0, b'p', 0]);
        assert_eq!(descriptor(STRING, 1, true, SERIAL, &mut [0; 1]), Some(0));
    }
}
