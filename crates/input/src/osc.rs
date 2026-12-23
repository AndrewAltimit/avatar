//! OSC tracker backend (behind the `osc` feature).
//!
//! Receives transform messages over UDP and folds them into a [`TrackerState`]. The address scheme
//! is deliberately simple and transform-oriented (raw poses, *not* VRChat `/avatar/parameters/*`):
//!
//! | Address                       | Args                                                    |
//! |-------------------------------|---------------------------------------------------------|
//! | `/tracking/hmd`               | `f×7`: pos xyz, quat xyzw                                |
//! | `/tracking/controller/left`   | `f×7` pose, then `trigger grip stickX stickY` (`f×4`), optional `int` buttons |
//! | `/tracking/controller/right`  | as left                                                 |
//! | `/tracking/tracker/<n>`       | `f×7`: pos xyz, quat xyzw                                |
//!
//! The decode of one message into the state ([`apply_message`]) is a pure function, unit-tested
//! without a socket; the UDP receive loop is a thin non-blocking wrapper.

use std::io;
use std::net::{ToSocketAddrs, UdpSocket};

use glam::{Quat, Vec3};
use rosc::{OscPacket, OscType};

use crate::{Controller, Pose6dof, TrackerSource, TrackerState};

/// Upper bound on the number of indexed trackers we'll keep state for. The index comes straight
/// from an untrusted OSC address (`/tracking/tracker/<n>`); without a cap a single hostile packet
/// with a huge `n` would `resize` the vec to that many entries and OOM/panic. Real rigs use a
/// handful of trackers, so 256 is far above any legitimate count.
const MAX_TRACKERS: usize = 256;

/// A live OSC backend: binds a UDP socket and drains pending datagrams on each [`poll`].
///
/// [`poll`]: TrackerSource::poll
pub struct OscSource {
    socket: UdpSocket,
    state: TrackerState,
    buf: Vec<u8>,
}

impl OscSource {
    /// Bind a non-blocking UDP socket (e.g. `"127.0.0.1:9000"`).
    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(OscSource {
            socket,
            state: TrackerState::default(),
            buf: vec![0u8; 65_535],
        })
    }
}

impl TrackerSource for OscSource {
    fn poll(&mut self) -> TrackerState {
        // Drain everything queued; keep only the resulting (latest) state.
        loop {
            match self.socket.recv_from(&mut self.buf) {
                Ok((n, _)) => {
                    if let Some(packet) = decode(&self.buf[..n]) {
                        apply_packet(&mut self.state, &packet);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        self.state.clone()
    }
}

/// Most bundles, and deepest nested array, accepted in one datagram.
const MAX_NESTING: usize = 64;

/// Decode one datagram; `None` if it is malformed.
fn decode(datagram: &[u8]) -> Option<OscPacket> {
    // rosc handles nested bundles and arrays recursively without a limit, and a datagram has room for
    // enough of them to overflow the stack. The count of bundle tags bounds the depth of bundles.
    let tags = datagram.windows(7).filter(|w| w == b"#bundle");
    if tags.count() > MAX_NESTING || array_depth(datagram) > MAX_NESTING {
        return None;
    }
    let (_, packet) = rosc::decoder::decode_udp(datagram).ok()?;
    Some(packet)
}

/// The deepest `[` nesting in any run of bytes without a NUL. Type tags are such a run, so no array
/// in the datagram is nested deeper than this.
fn array_depth(datagram: &[u8]) -> usize {
    let (mut depth, mut deepest) = (0usize, 0);
    for byte in datagram {
        match byte {
            b'[' => depth += 1,
            b']' => depth = depth.saturating_sub(1),
            0 => depth = 0,
            _ => {}
        }
        deepest = deepest.max(depth);
    }
    deepest
}

/// Fold an OSC packet (message or bundle) into the tracking state.
pub fn apply_packet(state: &mut TrackerState, packet: &OscPacket) {
    match packet {
        OscPacket::Message(m) => apply_message(state, &m.addr, &m.args),
        OscPacket::Bundle(b) => {
            for p in &b.content {
                apply_packet(state, p);
            }
        }
    }
}

/// Fold one OSC message (by address + args) into the tracking state. Pure — the unit of testing.
pub fn apply_message(state: &mut TrackerState, addr: &str, args: &[OscType]) {
    match addr {
        "/tracking/hmd" => {
            if let Some(p) = read_pose(args) {
                state.hmd = p;
            }
        }
        "/tracking/controller/left" => {
            if let Some(c) = read_controller(args) {
                state.left = c;
            }
        }
        "/tracking/controller/right" => {
            if let Some(c) = read_controller(args) {
                state.right = c;
            }
        }
        _ => {
            if let Some(rest) = addr.strip_prefix("/tracking/tracker/")
                && let Ok(idx) = rest.parse::<usize>()
                && idx < MAX_TRACKERS
                && let Some(p) = read_pose(args)
            {
                if state.trackers.len() <= idx {
                    state.trackers.resize(idx + 1, Pose6dof::default());
                }
                state.trackers[idx] = p;
            }
        }
    }
}

/// Leading floating-point args, accepting both `Float` and `Double`.
fn floats(args: &[OscType]) -> Vec<f32> {
    args.iter()
        .filter_map(|a| match a {
            OscType::Float(f) => Some(*f),
            OscType::Double(d) => Some(*d as f32),
            _ => None,
        })
        .collect()
}

fn read_pose(args: &[OscType]) -> Option<Pose6dof> {
    let f = floats(args);
    if f.len() < 7 {
        return None;
    }
    let position = Vec3::new(f[0], f[1], f[2]);
    let orientation = Quat::from_xyzw(f[3], f[4], f[5], f[6]);
    let length = orientation.length();
    // One NaN here would spread through the IK into the whole pose.
    if !position.is_finite() || !length.is_finite() {
        return None;
    }
    Some(Pose6dof {
        position,
        // An untracked device sends an all-zero rotation.
        orientation: if length > 1e-6 {
            orientation / length
        } else {
            Quat::IDENTITY
        },
    })
}

fn read_controller(args: &[OscType]) -> Option<Controller> {
    let pose = read_pose(args)?;
    let f = floats(args);
    let buttons = args
        .iter()
        .find_map(|a| match a {
            OscType::Int(i) => Some(*i as u32),
            _ => None,
        })
        .unwrap_or(0);
    Some(Controller {
        pose,
        trigger: f.get(7).copied().unwrap_or(0.0),
        grip: f.get(8).copied().unwrap_or(0.0),
        stick: [
            f.get(9).copied().unwrap_or(0.0),
            f.get(10).copied().unwrap_or(0.0),
        ],
        buttons,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deeply_nested_arrays_are_refused() {
        let datagram = |depth: usize| {
            let mut d = b"/a\0\0,".to_vec();
            d.extend(vec![b'['; depth]);
            d.extend(vec![b']'; depth]);
            d.push(0);
            d.resize(d.len().next_multiple_of(4), 0);
            d
        };
        assert!(decode(&datagram(3)).is_some());
        assert!(decode(&datagram(20_000)).is_none());
    }

    /// One datagram can nest thousands of bundles, and the decoder recurses into each.
    #[test]
    fn deeply_nested_bundles_do_not_overflow_the_stack() {
        let mut packet = b"/tracking/hmd\0\0\0,\0\0\0".to_vec();
        assert!(decode(&packet).is_some());
        while packet.len() < 60_000 {
            let len = (packet.len() as u32).to_be_bytes();
            packet = [&b"#bundle\0\0\0\0\0\0\0\0\0"[..], &len, &packet].concat();
        }
        assert!(decode(&packet).is_none());
    }

    #[test]
    fn decodes_hmd_pose() {
        let mut state = TrackerState::default();
        let args = vec![
            OscType::Float(1.0),
            OscType::Float(2.0),
            OscType::Float(3.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(1.0),
        ];
        apply_message(&mut state, "/tracking/hmd", &args);
        assert_eq!(state.hmd.position, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(state.hmd.orientation, Quat::IDENTITY);
    }

    #[test]
    fn an_untracked_or_broken_pose_never_becomes_nan() {
        let mut state = TrackerState::default();
        let zeros = vec![OscType::Float(0.0); 7];
        apply_message(&mut state, "/tracking/hmd", &zeros);
        assert_eq!(state.hmd.orientation, Quat::IDENTITY);
        for bad in [f32::NAN, f32::INFINITY] {
            for i in [0, 4] {
                let mut args = zeros.clone();
                args[i] = OscType::Float(bad);
                apply_message(&mut state, "/tracking/hmd", &args);
            }
        }
        assert_eq!(state.hmd, Pose6dof::default());
    }

    #[test]
    fn decodes_controller_with_analog_and_buttons() {
        let mut state = TrackerState::default();
        let mut args: Vec<OscType> = (0..7).map(|_| OscType::Float(0.0)).collect();
        args[6] = OscType::Float(1.0); // quat w = 1
        args.push(OscType::Float(0.8)); // trigger
        args.push(OscType::Float(0.5)); // grip
        args.push(OscType::Float(-1.0)); // stick x
        args.push(OscType::Float(0.25)); // stick y
        args.push(OscType::Int(0b101)); // buttons
        apply_message(&mut state, "/tracking/controller/right", &args);
        assert_eq!(state.right.trigger, 0.8);
        assert_eq!(state.right.grip, 0.5);
        assert_eq!(state.right.stick, [-1.0, 0.25]);
        assert_eq!(state.right.buttons, 0b101);
    }

    #[test]
    fn decodes_indexed_tracker_and_grows_vec() {
        let mut state = TrackerState::default();
        let args = vec![
            OscType::Float(0.0),
            OscType::Float(0.9),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(1.0),
        ];
        apply_message(&mut state, "/tracking/tracker/2", &args);
        assert_eq!(state.trackers.len(), 3, "vec grew to hold index 2");
        assert_eq!(state.trackers[2].position, Vec3::new(0.0, 0.9, 0.0));
    }

    #[test]
    fn huge_tracker_index_is_rejected_without_oom() {
        // A hostile packet with an enormous index must not trigger an unbounded `resize`.
        let mut state = TrackerState::default();
        let pose = vec![
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(0.0),
            OscType::Float(1.0),
        ];
        for addr in [
            format!("/tracking/tracker/{}", u32::MAX),
            format!("/tracking/tracker/{}", usize::MAX),
            format!("/tracking/tracker/{MAX_TRACKERS}"), // exactly the cap (out of range)
        ] {
            apply_message(&mut state, &addr, &pose);
            assert!(
                state.trackers.len() <= MAX_TRACKERS,
                "index {addr} must not grow trackers past the cap"
            );
        }
        // The last in-range index is still accepted.
        apply_message(
            &mut state,
            &format!("/tracking/tracker/{}", MAX_TRACKERS - 1),
            &pose,
        );
        assert_eq!(state.trackers.len(), MAX_TRACKERS);
    }

    #[test]
    fn short_message_is_ignored() {
        let mut state = TrackerState::default();
        apply_message(&mut state, "/tracking/hmd", &[OscType::Float(1.0)]);
        assert_eq!(state.hmd, Pose6dof::default(), "too few floats → no update");
    }
}
