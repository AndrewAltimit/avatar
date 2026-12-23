//! Minimal **OSCQuery advertisement**, VRChat flavor — the modern discovery handshake that
//! replaces "VRChat always sends to 9001".
//!
//! Since 2023 VRChat discovers OSC apps over mDNS: a service advertises `_oscjson._tcp.local`,
//! VRChat fetches `http://<addr>/?HOST_INFO` from it, reads `OSC_PORT`, checks the service's
//! parameter tree for an `/avatar` node, and then **sends its avatar-parameter output straight
//! to that port** — whatever it is. A listener that only binds the legacy 9001 misses traffic
//! whenever the port is taken or the client is routing to discovered services, so the capture
//! tools advertise themselves instead of guessing.
//!
//! Scope: same-host VRChat (the advertised address is `127.0.0.1`), advertise-only apart from
//! noting VRChat's own announcements as a diagnostic; [`crate::discover`] finds other services.
//! The DNS packets are hand-built and hand-parsed like every other format in this repo — the
//! subset mDNS needs is a 12-byte header plus labelled names, and the responder answers exactly
//! one question: `PTR _oscjson._tcp.local`.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

/// The mDNS multicast group / port.
pub(crate) const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub(crate) const MDNS_PORT: u16 = 5353;
/// The service type VRChat browses for.
pub(crate) const SERVICE: &str = "_oscjson._tcp.local";

/// A running advertisement: an HTTP responder answering the OSCQuery handshake and an mDNS
/// responder answering (and periodically announcing) the service record. Dropping it stops both.
pub struct OscQueryAdvertiser {
    name: String,
    http_port: u16,
    stop: Arc<AtomicBool>,
    /// Diagnostics from the mDNS thread: names of VRChat's own OSCQuery announcements seen.
    vrchat_seen: mpsc::Receiver<String>,
}

impl OscQueryAdvertiser {
    /// Start advertising `name` (sanitized to DNS-label characters) as an OSCQuery service whose
    /// OSC endpoint is `127.0.0.1:<osc_port>`.
    pub fn start(name: &str, osc_port: u16) -> Result<OscQueryAdvertiser> {
        let name = service_label(name);
        let http = TcpListener::bind(("127.0.0.1", 0)).context("binding OSCQuery HTTP socket")?;
        let http_port = http.local_addr().context("HTTP local addr")?.port();
        http.set_nonblocking(true)
            .context("setting HTTP socket non-blocking")?;

        let stop = Arc::new(AtomicBool::new(false));
        let (seen_tx, seen_rx) = mpsc::channel();

        // HTTP thread: answer every request — HOST_INFO or the parameter tree.
        {
            let stop = stop.clone();
            let name = name.clone();
            std::thread::spawn(move || serve_http(&http, &stop, &name, osc_port));
        }

        // mDNS thread: answer PTR queries for the service type, announce periodically, and note
        // VRChat's own announcements as a diagnostic.
        {
            let stop = stop.clone();
            let name = name.clone();
            std::thread::spawn(move || {
                let Ok(socket) = mdns_socket() else {
                    let _ = seen_tx.send(
                        "(mDNS bind failed — another responder holds 5353 exclusively)".into(),
                    );
                    return;
                };
                let response = build_response(&name, http_port);
                let mut next_announce = Instant::now();
                let mut buf = [0u8; 4096];
                while !stop.load(Ordering::Relaxed) {
                    if Instant::now() >= next_announce {
                        let _ = socket.send_to(&response, (MDNS_ADDR, MDNS_PORT));
                        next_announce = Instant::now() + Duration::from_secs(15);
                    }
                    match socket.recv_from(&mut buf) {
                        Ok((n, from)) => {
                            let pkt = &buf[..n];
                            if packet_queries_service(pkt) {
                                let _ = socket.send_to(&response, (MDNS_ADDR, MDNS_PORT));
                                let _ = socket.send_to(&response, from);
                            }
                            if let Some(inst) = vrchat_instance_in(pkt) {
                                let _ = seen_tx.send(inst);
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            });
        }

        Ok(OscQueryAdvertiser {
            name,
            http_port,
            stop,
            vrchat_seen: seen_rx,
        })
    }

    /// The advertised service name (sanitized).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The HTTP port the OSCQuery handshake answers on.
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    /// Drain diagnostics: instance names of VRChat's own OSCQuery service seen on mDNS since the
    /// last call (deduplicated by the caller if desired).
    pub fn vrchat_announcements(&self) -> Vec<String> {
        self.vrchat_seen.try_iter().collect()
    }
}

impl Drop for OscQueryAdvertiser {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// `name` as a single DNS label: ASCII letters, digits and dashes, 1 to 63 of them.
fn service_label(name: &str) -> String {
    let label: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(63)
        .collect();
    if label.is_empty() { "-".into() } else { label }
}

/// How long one HTTP client may take to deliver its request. Connections are served one at a time,
/// so this also bounds how long a silent one can hold up VRChat's handshake.
const HTTP_READ_TIMEOUT: Duration = Duration::from_secs(1);
/// Largest request head we accept; VRChat's is a bare GET.
const HTTP_MAX_REQUEST: usize = 8 * 1024;

/// Accept loop of the HTTP responder, until `stop` is set. `http` must be non-blocking.
fn serve_http(http: &TcpListener, stop: &AtomicBool, name: &str, osc_port: u16) {
    while !stop.load(Ordering::Relaxed) {
        match http.accept() {
            // A failed connection concerns that client only; it can retry.
            Ok((conn, _)) => drop(answer_http(conn, name, osc_port)),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

/// Answer one HTTP connection: HOST_INFO or the parameter tree. A request that never arrives in
/// full gets an error status, never a guessed body.
fn answer_http(mut conn: TcpStream, name: &str, osc_port: u16) -> std::io::Result<()> {
    // Windows hands accepted sockets the listener's non-blocking mode; Unix does not.
    conn.set_nonblocking(false)?;
    conn.set_write_timeout(Some(HTTP_READ_TIMEOUT))?;
    let (status, body) = match read_request_line(&mut conn) {
        Ok(line) if line.contains("HOST_INFO") => ("200 OK", host_info_json(name, osc_port)),
        Ok(_) => ("200 OK", tree_json(name)),
        Err(e) => match e.kind() {
            // Which of the two a read timeout reports is platform-dependent.
            ErrorKind::TimedOut | ErrorKind::WouldBlock => ("408 Request Timeout", "{}".into()),
            ErrorKind::InvalidData | ErrorKind::UnexpectedEof => ("400 Bad Request", "{}".into()),
            _ => return Err(e),
        },
    };
    conn.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        )
        .as_bytes(),
    )
}

/// Read a whole request head (it may arrive in pieces) and return its first line.
fn read_request_line(conn: &mut TcpStream) -> std::io::Result<String> {
    let deadline = Instant::now() + HTTP_READ_TIMEOUT;
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        if head.len() > HTTP_MAX_REQUEST {
            return Err(ErrorKind::InvalidData.into());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        conn.set_read_timeout(Some(left))?;
        match conn.read(&mut buf) {
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => head.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let line = head.split(|&b| b == b'\r').next().unwrap_or_default();
    Ok(String::from_utf8_lossy(line).into_owned())
}

/// The `?HOST_INFO` handshake document: where our OSC endpoint is.
fn host_info_json(name: &str, osc_port: u16) -> String {
    format!(
        r#"{{"NAME":"{name}","OSC_IP":"127.0.0.1","OSC_PORT":{osc_port},"OSC_TRANSPORT":"UDP","EXTENSIONS":{{"ACCESS":true,"VALUE":true,"DESCRIPTION":true}}}}"#
    )
}

/// The parameter tree: advertising an `/avatar` node is what tells VRChat to route its
/// avatar-parameter output (and `/avatar/change`) to this service.
fn tree_json(name: &str) -> String {
    format!(
        r#"{{"DESCRIPTION":"{name}","FULL_PATH":"/","ACCESS":0,"CONTENTS":{{"avatar":{{"FULL_PATH":"/avatar","ACCESS":2,"CONTENTS":{{"change":{{"FULL_PATH":"/avatar/change","TYPE":"s","ACCESS":2}},"parameters":{{"FULL_PATH":"/avatar/parameters","ACCESS":2,"CONTENTS":{{}}}}}}}}}}}}"#
    )
}

/// Build the mDNS socket: port 5353, address reuse (the OS resolver usually shares it),
/// multicast membership, non-blocking.
pub(crate) fn mdns_socket() -> Result<UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("creating mDNS socket")?;
    s.set_reuse_address(true).context("SO_REUSEADDR")?;
    // SO_REUSEPORT needs the `all` feature on unix; SO_REUSEADDR alone shares 5353 with the
    // system responder on both platforms we care about (Windows on the rig, Linux in dev).

    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, MDNS_PORT)).into())
        .context("binding 5353")?;
    s.join_multicast_v4(&MDNS_ADDR, &Ipv4Addr::UNSPECIFIED)
        .context("joining mDNS multicast group")?;
    s.set_nonblocking(true).context("non-blocking")?;
    Ok(s.into())
}

// ---- DNS wire helpers (the subset mDNS needs) ----------------------------------------------

/// Append a DNS name (dot-separated labels, uncompressed).
pub(crate) fn put_name(out: &mut Vec<u8>, name: &str) {
    for label in name.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}

/// Append one resource record.
pub(crate) fn put_record(
    out: &mut Vec<u8>,
    name: &str,
    rtype: u16,
    cache_flush: bool,
    ttl: u32,
    rdata: &[u8],
) {
    put_name(out, name);
    out.extend_from_slice(&rtype.to_be_bytes());
    let class: u16 = if cache_flush { 0x8001 } else { 0x0001 };
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

/// The full announcement/response: PTR (service → instance), SRV (instance → host:port),
/// TXT, and the host's A record (127.0.0.1).
pub(crate) fn build_response(instance: &str, http_port: u16) -> Vec<u8> {
    let inst_name = format!("{instance}.{SERVICE}");
    let host_name = format!("{instance}.local");
    let mut out = Vec::with_capacity(256);
    // Header: response, authoritative; 4 answers.
    out.extend_from_slice(&0u16.to_be_bytes()); // ID
    out.extend_from_slice(&0x8400u16.to_be_bytes()); // QR | AA
    out.extend_from_slice(&0u16.to_be_bytes()); // QD
    out.extend_from_slice(&4u16.to_be_bytes()); // AN
    out.extend_from_slice(&0u16.to_be_bytes()); // NS
    out.extend_from_slice(&0u16.to_be_bytes()); // AR

    let mut rdata = Vec::new();
    put_name(&mut rdata, &inst_name);
    put_record(&mut out, SERVICE, 12, false, 4500, &rdata); // PTR (shared — no cache-flush)

    rdata.clear();
    rdata.extend_from_slice(&0u16.to_be_bytes()); // priority
    rdata.extend_from_slice(&0u16.to_be_bytes()); // weight
    rdata.extend_from_slice(&http_port.to_be_bytes());
    put_name(&mut rdata, &host_name);
    put_record(&mut out, &inst_name, 33, true, 120, &rdata); // SRV

    put_record(
        &mut out,
        &inst_name,
        16,
        true,
        4500,
        &[9, b't', b'x', b't', b'v', b'e', b'r', b's', b'=', b'1'],
    ); // TXT

    put_record(
        &mut out,
        &host_name,
        1,
        true,
        120,
        &Ipv4Addr::LOCALHOST.octets(),
    ); // A

    out
}

/// Read a DNS name starting at `pos`; returns the dotted name lowercased and the position just
/// after it (in the uncompressed stream).
fn read_name(pkt: &[u8], pos: usize) -> Option<(String, usize)> {
    let (labels, after) = read_labels(pkt, pos)?;
    Some((labels.join(".").to_lowercase(), after))
}

/// Read a (possibly compression-pointed) DNS name starting at `pos` as its labels, plus the position
/// just after it. An instance label may itself contain dots.
pub(crate) fn read_labels(pkt: &[u8], mut pos: usize) -> Option<(Vec<String>, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut jumped_end: Option<usize> = None;
    let mut hops = 0;
    loop {
        let len = *pkt.get(pos)? as usize;
        if len == 0 {
            pos += 1;
            break;
        }
        if len & 0xC0 == 0xC0 {
            let ptr = ((len & 0x3F) << 8) | *pkt.get(pos + 1)? as usize;
            if jumped_end.is_none() {
                jumped_end = Some(pos + 2);
            }
            pos = ptr;
            hops += 1;
            if hops > 8 {
                return None; // pointer loop
            }
            continue;
        }
        if len & 0xC0 != 0 {
            return None; // reserved label type
        }
        let label = pkt.get(pos + 1..pos + 1 + len)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        pos += 1 + len;
    }
    Some((labels, jumped_end.unwrap_or(pos)))
}

/// Does this packet's question section ask for our service type (PTR/ANY)?
fn packet_queries_service(pkt: &[u8]) -> bool {
    let Some(header) = pkt.get(..12) else {
        return false;
    };
    let flags = u16::from_be_bytes([header[2], header[3]]);
    if flags & 0x8000 != 0 {
        return false; // a response, not a query
    }
    let qdcount = u16::from_be_bytes([header[4], header[5]]) as usize;
    let mut pos = 12;
    for _ in 0..qdcount.min(16) {
        let Some((name, after)) = read_name(pkt, pos) else {
            return false;
        };
        let Some(qtype) = pkt.get(after..after + 2) else {
            return false;
        };
        let qtype = u16::from_be_bytes([qtype[0], qtype[1]]);
        if name == SERVICE && (qtype == 12 || qtype == 255) {
            return true;
        }
        pos = after + 4;
    }
    false
}

/// If this packet is a response carrying records for a `VRChat-Client-*` OSCQuery instance,
/// return that instance name (a diagnostic: VRChat's OSCQuery side is alive on this host).
fn vrchat_instance_in(pkt: &[u8]) -> Option<String> {
    let header = pkt.get(..12)?;
    let flags = u16::from_be_bytes([header[2], header[3]]);
    if flags & 0x8000 == 0 {
        return None; // a query
    }
    let qdcount = u16::from_be_bytes([header[4], header[5]]) as usize;
    let ancount = u16::from_be_bytes([header[6], header[7]]) as usize;
    let mut pos = 12;
    for _ in 0..qdcount.min(16) {
        let (_, after) = read_name(pkt, pos)?;
        pos = after + 4;
    }
    for _ in 0..ancount.min(32) {
        let (name, after) = read_name(pkt, pos)?;
        let rdlen = u16::from_be_bytes([*pkt.get(after + 8)?, *pkt.get(after + 9)?]) as usize;
        if name.starts_with("vrchat-client") && name.ends_with(SERVICE) {
            return Some(name);
        }
        // PTR rdata can also carry the instance name.
        if name == SERVICE
            && let Some((target, _)) = read_name(pkt, after + 10)
            && target.starts_with("vrchat-client")
        {
            return Some(target);
        }
        pos = after + 10 + rdlen;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our own response parses back: the PTR question matcher sees a query for the service, and
    /// the VRChat detector finds a VRChat-Client instance in a response shaped like ours.
    #[test]
    fn dns_roundtrip_and_matchers() {
        // A query packet: header + one PTR question for the service type.
        let mut q = Vec::new();
        q.extend_from_slice(&0u16.to_be_bytes());
        q.extend_from_slice(&0u16.to_be_bytes()); // flags: query
        q.extend_from_slice(&1u16.to_be_bytes());
        q.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        put_name(&mut q, SERVICE);
        q.extend_from_slice(&12u16.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        assert!(packet_queries_service(&q));
        assert!(
            vrchat_instance_in(&q).is_none(),
            "queries are not announcements"
        );

        // Our response is not mistaken for a query, and carries our (non-VRChat) instance.
        let r = build_response("avatar-capture", 8080);
        assert!(!packet_queries_service(&r));
        assert!(vrchat_instance_in(&r).is_none());

        // A VRChat-shaped response is detected.
        let v = build_response("VRChat-Client-ABC123", 9001);
        assert_eq!(
            vrchat_instance_in(&v).as_deref(),
            Some("vrchat-client-abc123._oscjson._tcp.local")
        );

        // Name reader handles compression pointers: point back at the service name in `q`.
        let mut c = q.clone();
        let ptr_pos = c.len();
        c.extend_from_slice(&[0xC0, 12]); // pointer to offset 12 (the question name)
        let (name, after) = read_name(&c, ptr_pos).unwrap();
        assert_eq!(name, SERVICE);
        assert_eq!(after, ptr_pos + 2);
    }

    /// A DNS label holds 1 to 63 bytes; a longer length byte would read as a compression pointer.
    #[test]
    fn any_service_name_makes_a_valid_announcement() {
        for name in ["", "ü b.c", &"x".repeat(200)] {
            let label = service_label(name);
            let packet = build_response(&label, 80);
            let (_, after) = read_labels(&packet, 12).unwrap();
            let (target, _) = read_labels(&packet, after + 10).unwrap();
            assert_eq!(target.join("."), format!("{label}.{SERVICE}"), "{name:?}");
            assert!(!target[0].is_empty() && target[0].len() <= 63, "{name:?}");
        }
    }

    /// The handshake JSON is valid and carries the OSC endpoint + an /avatar node.
    #[test]
    fn handshake_json_is_valid() {
        let hi: serde_json::Value = serde_json::from_str(&host_info_json("cap", 9012)).unwrap();
        assert_eq!(hi["OSC_PORT"], 9012);
        assert_eq!(hi["OSC_IP"], "127.0.0.1");
        let tree: serde_json::Value = serde_json::from_str(&tree_json("cap")).unwrap();
        assert_eq!(tree["CONTENTS"]["avatar"]["FULL_PATH"], "/avatar");
        assert!(tree["CONTENTS"]["avatar"]["CONTENTS"]["parameters"].is_object());
    }
    /// Run the HTTP responder on loopback (no mDNS), send `chunks` with a pause before each, and
    /// return the response.
    fn http_exchange(chunks: &[&str]) -> String {
        let http = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        http.set_nonblocking(true).unwrap();
        let addr = http.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let stop = stop.clone();
            std::thread::spawn(move || serve_http(&http, &stop, "cap", 9012))
        };
        let mut conn = TcpStream::connect(addr).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        for chunk in chunks {
            std::thread::sleep(Duration::from_millis(200));
            conn.write_all(chunk.as_bytes()).unwrap();
        }
        let mut response = String::new();
        conn.read_to_string(&mut response).unwrap();
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        response
    }

    #[test]
    fn http_waits_for_a_late_or_split_request() {
        let late = http_exchange(&["GET /?HOST_INFO HTTP/1.1\r\n\r\n"]);
        assert!(late.contains("\"OSC_PORT\":9012"), "got: {late}");
        let split = http_exchange(&["GET /?HOST", "_INFO HTTP/1.1\r\nHost: x\r\n\r\n"]);
        assert!(split.contains("\"OSC_PORT\":9012"), "got: {split}");
        let tree = http_exchange(&["GET / HTTP/1.1\r\n\r\n"]);
        assert!(tree.contains("/avatar/parameters"), "got: {tree}");
    }

    #[test]
    fn http_request_that_never_arrives_gets_an_error_not_a_body() {
        let silent = http_exchange(&[]);
        assert!(silent.starts_with("HTTP/1.1 408"), "got: {silent}");
    }
}
