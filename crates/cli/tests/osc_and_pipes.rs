//! `avatar osc send|input|capture` against a loopback socket, and how the binary behaves when its
//! output has nowhere to go. No VRChat and no mDNS: captures run with `--no-advertise`.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _};
use std::net::UdpSocket;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const AVATAR: &str = env!("CARGO_BIN_EXE_avatar");

/// Run `avatar osc <args>` aimed at a loopback socket and return the datagram it sent.
fn sent_by(args: &[&str]) -> Vec<u8> {
    let vrchat = UdpSocket::bind("127.0.0.1:0").unwrap();
    vrchat
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let port = vrchat.local_addr().unwrap().port().to_string();
    let out = Command::new(AVATAR)
        .arg("osc")
        .args(args)
        .args(["--port", &port])
        .output()
        .unwrap();
    assert!(out.status.success(), "{args:?}: {out:?}");
    let mut buf = [0u8; 256];
    let n = vrchat.recv(&mut buf).unwrap();
    buf[..n].to_vec()
}

/// The OSC type tag and argument bytes at the end of a one-argument message.
fn ends_with(message: &[u8], tag: char, argument: &[u8]) -> bool {
    let tail = [&[b',', tag as u8, 0, 0][..], argument].concat();
    message.ends_with(&tail)
}

#[test]
fn osc_send_types_values_as_documented() {
    let int = |n: i32| n.to_be_bytes();
    assert!(ends_with(&sent_by(&["send", "E", "1"]), 'i', &int(1)));
    assert!(ends_with(&sent_by(&["send", "E", "0"]), 'i', &int(0)));
    assert!(ends_with(&sent_by(&["send", "E", "-1"]), 'i', &int(-1)));
    assert!(ends_with(&sent_by(&["send", "E", "true"]), 'T', &[]));
    let float = (-0.5f32).to_be_bytes();
    assert!(ends_with(&sent_by(&["send", "E", "-0.5"]), 'f', &float));
    let small = (-1e-3f32).to_be_bytes();
    assert!(ends_with(&sent_by(&["send", "E", "-1e-3"]), 'f', &small));
    assert!(ends_with(&sent_by(&["send", "E", "-.5"]), 'f', &float));
    let after_flag = sent_by(&["send", "E", "--type", "float", "-2"]);
    assert!(ends_with(&after_flag, 'f', &(-2f32).to_be_bytes()));
    // Every type can be forced.
    let forced = |t| sent_by(&["send", "E", "1", "--type", t]);
    assert!(ends_with(&forced("bool"), 'T', &[]));
    assert!(ends_with(&forced("int"), 'i', &int(1)));
    assert!(ends_with(&forced("float"), 'f', &1f32.to_be_bytes()));
}

#[test]
fn osc_input_accepts_a_negative_axis() {
    let message = sent_by(&["input", "Vertical", "-1"]);
    assert!(ends_with(&message, 'f', &(-1f32).to_be_bytes()));
}

#[test]
fn osc_send_reaches_localhost_by_name() {
    let message = sent_by(&["send", "E", "3", "--host", "localhost"]);
    assert!(ends_with(&message, 'i', &3i32.to_be_bytes()));
}

#[test]
fn osc_capture_keeps_an_existing_log() {
    let log = std::env::temp_dir().join(format!("avatar-cli-{}-capture", std::process::id()));
    std::fs::write(&log, "earlier session\n").unwrap();
    let out = Command::new(AVATAR)
        .args(["osc", "capture", "--no-advertise", "--port", "0"])
        .args(["--seconds", "0", "-o"])
        .arg(&log)
        .output()
        .unwrap();
    let text = std::fs::read_to_string(&log).unwrap();
    std::fs::remove_file(&log).unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(text, "earlier session\n");
}

#[test]
fn osc_durations_may_exceed_what_the_clock_can_represent() {
    for command in ["capture", "monitor"] {
        // Learn a free port, then hand it over.
        let port = {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            s.local_addr().unwrap().port()
        };
        let mut args = vec!["osc", command, "--seconds", "18446744073709551615"];
        if command == "capture" {
            args.push("--no-advertise");
        }
        let mut child = Command::new(AVATAR)
            .args(&args)
            .args(["--port", &port.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // Keep sending until the first update is echoed; a crash closes stdout instead.
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let sender = std::thread::spawn(move || {
            let s = UdpSocket::bind("127.0.0.1:0").unwrap();
            for _ in 0..100 {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let _ = s.send_to(b"/avatar/parameters/E\0\0\0\0,T\0\0", ("127.0.0.1", port));
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        let echoed = BufReader::new(child.stdout.take().unwrap())
            .lines()
            .map_while(Result::ok)
            .any(|line| line.contains("E = Bool(true)"));
        done.store(true, Ordering::Relaxed);
        let _ = child.kill();
        child.wait().unwrap();
        sender.join().unwrap();
        assert!(echoed, "{command} did not survive to echo an update");
    }
}

/// `avatar schema all | head -1`: losing the reader is not an error.
#[test]
fn closed_output_pipe_is_quiet() {
    for args in [&["schema", "all"][..], &["mcp", "serve"], &["--help"]] {
        let mut child = Command::new(AVATAR)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        drop(child.stdout.take());
        // Makes the MCP server answer; the others may be gone already.
        let _ = std::io::Write::write_all(&mut child.stdin.take().unwrap(), b"x\n");
        let mut stderr = String::new();
        let mut pipe = child.stderr.take().unwrap();
        pipe.read_to_string(&mut stderr).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(0), "{args:?}: {stderr}");
        assert_eq!(stderr, "", "{args:?}");
    }
}

/// A stdout that refuses writes for any other reason is still a failure.
#[test]
#[cfg(any(windows, target_os = "linux"))]
fn other_output_errors_are_reported() {
    let refusing = if cfg!(windows) {
        // Opened without write access.
        File::open(AVATAR).unwrap()
    } else {
        File::options().write(true).open("/dev/full").unwrap()
    };
    let out = Command::new(AVATAR)
        .args(["schema", "all"])
        .stdout(Stdio::from(refusing))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("writing to stdout"), "got: {stderr}");
}
