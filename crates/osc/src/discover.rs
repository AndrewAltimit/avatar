//! OSCQuery **discovery**: find running services (VRChat among them) over mDNS, then ask one for its
//! OSC endpoint and live parameter tree over HTTP. The other half of [`crate::oscquery`], which
//! advertises us to VRChat.
//!
//! Split like the rest of the crate. The pure parts turn bytes into types: [`Browser`] accumulates
//! mDNS packets into [`Service`]s, [`parse_host_info`] reads the handshake, and
//! [`parse_tree`](crate::query::parse_tree) flattens the node tree. The I/O parts
//! ([`browse`], [`fetch_host_info`], [`fetch_tree`], [`resolve`]) own the sockets.
//!
//! Anything on the local network can answer, so every reply is untrusted: browsing and each HTTP
//! exchange have a deadline, and packets, services, and response sizes are capped.

use std::collections::BTreeMap;
use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::oscquery::{MDNS_ADDR, MDNS_PORT, SERVICE, mdns_socket, read_labels};
use crate::query::{AvatarParam, parse_tree, strip_bom};

/// How long one HTTP exchange (connect to last byte) may take.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(3);
/// Largest HTTP response accepted. An avatar's tree is a few hundred bytes per parameter.
const MAX_RESPONSE: usize = 8 * 1024 * 1024;
/// Largest HTTP response head accepted.
const MAX_HEAD: usize = 16 * 1024;
/// Most services (and hosts) remembered while browsing.
const MAX_SERVICES: usize = 32;
/// Most addresses remembered per host.
const MAX_ADDRS: usize = 8;
/// Most records read from one packet.
const MAX_RECORDS: usize = 128;
/// Pause between repeated mDNS queries; multicast over UDP is lossy.
const QUERY_INTERVAL: Duration = Duration::from_secs(1);

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_SRV: u16 = 33;

/// One OSCQuery service found on the network, resolved to where its HTTP server might be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// The advertised instance name, e.g. `VRChat-Client-1A2B3C`.
    pub name: String,
    /// HTTP addresses to try, in order: what the service announced, then where the announcement
    /// came from.
    pub http: Vec<SocketAddr>,
}

impl Service {
    /// Whether this is a VRChat client, going by its name.
    pub fn is_vrchat(&self) -> bool {
        is_vrchat_name(&self.name)
    }
}

/// VRChat names its service `VRChat-Client-<id>`.
pub fn is_vrchat_name(name: &str) -> bool {
    name.to_lowercase().starts_with("vrchat-client")
}

#[derive(Debug)]
struct Instance {
    name: String,
    /// SRV target host (lowercased) and HTTP port, once seen.
    target: Option<(String, u16)>,
    /// Who told us about it last.
    from: IpAddr,
}

/// Accumulates mDNS responses into services. Pure: feed it packets with [`ingest`](Self::ingest).
/// The records describing one service may be spread over several packets.
#[derive(Debug, Default)]
pub struct Browser {
    /// By lowercased instance name.
    instances: BTreeMap<String, Instance>,
    /// A records by lowercased host name.
    hosts: BTreeMap<String, Vec<Ipv4Addr>>,
}

impl Browser {
    /// Take in one packet received from `from`. Queries, other services, and malformed records are
    /// ignored.
    pub fn ingest(&mut self, pkt: &[u8], from: IpAddr) {
        for r in records(pkt) {
            match r.rtype {
                TYPE_PTR if is_service(&r.name) => {
                    if let Some((target, _)) = read_labels(pkt, r.data) {
                        self.instance(&target, r.ttl, from);
                    }
                }
                TYPE_SRV => {
                    let Some(instance) = self.instance(&r.name, r.ttl, from) else {
                        continue;
                    };
                    // priority, weight, port, target
                    if let Some(port) = be16(pkt, r.data + 4)
                        && let Some((host, _)) = read_labels(pkt, r.data + 6)
                    {
                        instance.target = Some((host.join(".").to_lowercase(), port));
                    }
                }
                TYPE_A if r.ttl > 0 && r.len == 4 => {
                    let Some(&[a, b, c, d]) = pkt.get(r.data..r.data + 4) else {
                        continue;
                    };
                    let host = r.name.join(".").to_lowercase();
                    if self.hosts.len() < MAX_SERVICES || self.hosts.contains_key(&host) {
                        let addrs = self.hosts.entry(host).or_default();
                        let ip = Ipv4Addr::new(a, b, c, d);
                        if addrs.len() < MAX_ADDRS && !addrs.contains(&ip) {
                            addrs.push(ip);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// The entry for the instance `name` (`<instance>._oscjson._tcp.local`), added if new. A zero
    /// TTL is a goodbye and removes it.
    fn instance(&mut self, name: &[String], ttl: u32, from: IpAddr) -> Option<&mut Instance> {
        let (label, service) = name.split_first()?;
        if label.is_empty() || !is_service(service) {
            return None;
        }
        let key = label.to_lowercase();
        if ttl == 0 {
            self.instances.remove(&key);
            return None;
        }
        if self.instances.len() >= MAX_SERVICES && !self.instances.contains_key(&key) {
            return None;
        }
        let instance = self.instances.entry(key).or_insert_with(|| Instance {
            name: label.clone(),
            target: None,
            from,
        });
        instance.from = from;
        Some(instance)
    }

    /// Every service whose HTTP port is known, VRChat clients first, then by name.
    pub fn services(&self) -> Vec<Service> {
        let mut out: Vec<Service> = self
            .instances
            .values()
            .filter_map(|i| {
                let (host, port) = i.target.as_ref()?;
                let announced = self.hosts.get(host).into_iter().flatten();
                let mut http: Vec<SocketAddr> = Vec::new();
                for ip in announced.map(|ip| IpAddr::V4(*ip)).chain([i.from]) {
                    let addr = SocketAddr::new(ip, *port);
                    if !ip.is_unspecified() && !ip.is_multicast() && !http.contains(&addr) {
                        http.push(addr);
                    }
                }
                Some(Service {
                    name: i.name.clone(),
                    http,
                })
            })
            .collect();
        out.sort_by_key(|s| !s.is_vrchat());
        out
    }

    /// The next query to send: who offers the service, plus where the ones still missing their SRV
    /// record are.
    pub fn query(&self) -> Vec<u8> {
        let service: Vec<&str> = SERVICE.split('.').collect();
        let mut questions = vec![(service.clone(), TYPE_PTR)];
        for i in self.instances.values().filter(|i| i.target.is_none()) {
            // Replacement characters can make a mangled name longer than a label may be. Stop
            // while the packet still fits an Ethernet frame.
            if i.name.len() <= 63 && questions.len() < 10 {
                let name = std::iter::once(i.name.as_str()).chain(service.iter().copied());
                questions.push((name.collect(), TYPE_SRV));
            }
        }
        let mut out = vec![0, 0, 0, 0, 0, questions.len() as u8, 0, 0, 0, 0, 0, 0];
        for (labels, qtype) in questions {
            for label in labels {
                out.push(label.len() as u8);
                out.extend_from_slice(label.as_bytes());
            }
            out.push(0);
            out.extend_from_slice(&qtype.to_be_bytes());
            out.extend_from_slice(&1u16.to_be_bytes()); // class IN
        }
        out
    }
}

fn is_service(labels: &[String]) -> bool {
    labels.join(".").eq_ignore_ascii_case(SERVICE)
}

fn be16(pkt: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*pkt.get(pos)?, *pkt.get(pos + 1)?]))
}

/// One resource record: where its data sits in the packet.
struct Record {
    name: Vec<String>,
    rtype: u16,
    ttl: u32,
    data: usize,
    len: usize,
}

/// The records of a response packet, from all three sections, up to the first malformed one.
fn records(pkt: &[u8]) -> Vec<Record> {
    let mut out = Vec::new();
    let mut read = || {
        if be16(pkt, 2)? & 0x8000 == 0 {
            return None; // a query
        }
        let questions = be16(pkt, 4)?;
        let count = [6, 8, 10].iter().filter_map(|&at| be16(pkt, at));
        let count: usize = count.map(usize::from).sum();
        let mut pos = 12;
        for _ in 0..questions {
            pos = read_labels(pkt, pos)?.1 + 4;
        }
        for _ in 0..count.min(MAX_RECORDS) {
            let (name, after) = read_labels(pkt, pos)?;
            let ttl = [be16(pkt, after + 4)?, be16(pkt, after + 6)?];
            let len = usize::from(be16(pkt, after + 8)?);
            let data = after + 10;
            pkt.get(data..data + len)?;
            out.push(Record {
                name,
                rtype: be16(pkt, after)?,
                ttl: u32::from(ttl[0]) << 16 | u32::from(ttl[1]),
                data,
                len,
            });
            pos = data + len;
        }
        Some(())
    };
    let _ = read();
    out
}

/// Ask the local network for OSCQuery services and collect answers for `window`.
pub fn browse(window: Duration) -> Result<Vec<Service>> {
    // Answers go to the multicast group on port 5353 or, for a query from any other port, straight
    // back to the sender. Something else may hold 5353 exclusively, so use both.
    let ephemeral =
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).context("binding mDNS query socket")?;
    ephemeral
        .set_nonblocking(true)
        .context("setting mDNS query socket non-blocking")?;
    let sockets: Vec<UdpSocket> = mdns_socket().into_iter().chain([ephemeral]).collect();

    let mut browser = Browser::default();
    let start = Instant::now();
    let mut next_query = start;
    let mut buf = [0u8; 9000]; // the most an mDNS packet may hold
    while start.elapsed() < window {
        if Instant::now() >= next_query {
            let query = browser.query();
            let mut sent = Err(ErrorKind::NotConnected.into());
            for s in &sockets {
                sent = sent.or(s.send_to(&query, (MDNS_ADDR, MDNS_PORT)));
            }
            sent.context("sending an mDNS query (is multicast blocked on this network?)")?;
            next_query += QUERY_INTERVAL;
        }
        for s in &sockets {
            // Bounded, so a flood cannot keep us from noticing the deadline.
            for _ in 0..64 {
                match s.recv_from(&mut buf) {
                    Ok((n, from)) => browser.ingest(&buf[..n], from.ip()),
                    Err(_) => break,
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(browser.services())
}

/// What a service says about itself in answer to `?HOST_INFO`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct HostInfo {
    #[serde(rename = "NAME")]
    pub name: Option<String>,
    /// Where it receives OSC; when absent, the address of its HTTP server.
    #[serde(rename = "OSC_IP")]
    pub osc_ip: Option<IpAddr>,
    #[serde(rename = "OSC_PORT")]
    pub osc_port: Option<u16>,
    /// `UDP` or `TCP`; UDP when absent.
    #[serde(rename = "OSC_TRANSPORT")]
    pub osc_transport: Option<String>,
}

impl HostInfo {
    /// The OSC endpoint of a service whose HTTP server is at `http`.
    pub fn osc_addr(&self, http: SocketAddr) -> SocketAddr {
        SocketAddr::new(
            self.osc_ip.unwrap_or(http.ip()),
            self.osc_port.unwrap_or(http.port()),
        )
    }
}

/// Parse a `?HOST_INFO` document.
pub fn parse_host_info(text: &str) -> Result<HostInfo> {
    serde_json::from_str(strip_bom(text)).context("parsing OSCQuery HOST_INFO")
}

/// Fetch the handshake document from the OSCQuery server at `http`.
pub fn fetch_host_info(http: SocketAddr, timeout: Duration) -> Result<HostInfo> {
    parse_host_info(&http_get(http, "/?HOST_INFO", timeout)?)
}

/// Fetch every value-bearing node of the OSCQuery server at `http`, current values included.
pub fn fetch_tree(http: SocketAddr, timeout: Duration) -> Result<Vec<AvatarParam>> {
    parse_tree(&http_get(http, "/", timeout)?)
}

/// Find which of a service's addresses answers, trying each for up to `timeout`.
pub fn resolve(service: &Service, timeout: Duration) -> Result<(SocketAddr, HostInfo)> {
    let mut failure = anyhow::anyhow!("it announced no usable address");
    for &addr in &service.http {
        match fetch_host_info(addr, timeout) {
            Ok(info) => return Ok((addr, info)),
            Err(e) => failure = e,
        }
    }
    Err(failure)
}

/// GET `target` from `addr` and return the body of a 200 response.
fn http_get(addr: SocketAddr, target: &str, timeout: Duration) -> Result<String> {
    let deadline = Instant::now() + timeout;
    let mut conn = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("connecting to {addr}"))?;
    let body = exchange(&mut conn, addr, target, deadline)
        .with_context(|| format!("GET http://{addr}{target}"))?;
    String::from_utf8(body).with_context(|| format!("http://{addr}{target} is not UTF-8"))
}

fn exchange(
    conn: &mut TcpStream,
    addr: SocketAddr,
    target: &str,
    deadline: Instant,
) -> Result<Vec<u8>> {
    let left = || {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            bail!("timed out");
        }
        Ok(left)
    };
    conn.set_write_timeout(Some(left()?))?;
    // VRChat's server (.NET HttpListener) only answers to its own address in `Host`.
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {addr}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
    );
    conn.write_all(request.as_bytes())?;

    let mut data = Vec::new();
    let mut head = None;
    let mut buf = [0u8; 16 * 1024];
    loop {
        conn.set_read_timeout(Some(left()?))?;
        let n = match conn.read(&mut buf) {
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            // Which of the two a read timeout reports is platform-dependent.
            Err(e) if matches!(e.kind(), ErrorKind::TimedOut | ErrorKind::WouldBlock) => {
                bail!("timed out")
            }
            Err(e) => return Err(e.into()),
        };
        data.extend_from_slice(&buf[..n]);
        if data.len() > MAX_RESPONSE {
            bail!("response is larger than {MAX_RESPONSE} bytes");
        }
        if head.is_none() {
            head = Head::parse(&data)?;
        }
        if let Some(head) = &head
            && let Some(body) = head.body(&data, n == 0)?
        {
            return Ok(body);
        }
        if n == 0 {
            bail!("connection closed before the whole response arrived");
        }
    }
}

/// How a response body is delimited.
#[derive(Debug, PartialEq)]
enum Framing {
    Length(usize),
    Chunked,
    UntilClose,
}

/// The parsed head of a 200 response.
#[derive(Debug, PartialEq)]
struct Head {
    body_start: usize,
    framing: Framing,
}

impl Head {
    /// Parse the head at the start of `data`; `None` while it is incomplete.
    fn parse(data: &[u8]) -> Result<Option<Head>> {
        let searched = &data[..data.len().min(MAX_HEAD)];
        let Some(end) = searched.windows(4).position(|w| w == b"\r\n\r\n") else {
            if data.len() >= MAX_HEAD {
                bail!("response head is larger than {MAX_HEAD} bytes");
            }
            return Ok(None);
        };
        let head = String::from_utf8_lossy(&data[..end]);
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap_or_default();
        let mut parts = status.split(' ');
        if !parts.next().is_some_and(|v| v.starts_with("HTTP/1.")) {
            bail!("not an HTTP server");
        }
        if parts.next() != Some("200") {
            bail!("server answered {status:?}");
        }
        let mut framing = Framing::UntilClose;
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            if name.eq_ignore_ascii_case("transfer-encoding") {
                if !value.eq_ignore_ascii_case("chunked") {
                    bail!("unsupported transfer encoding {value:?}");
                }
                framing = Framing::Chunked;
            } else if name.eq_ignore_ascii_case("content-length") && framing != Framing::Chunked {
                let length = value
                    .parse()
                    .with_context(|| format!("bad Content-Length {value:?}"))?;
                if length > MAX_RESPONSE {
                    bail!("response is larger than {MAX_RESPONSE} bytes");
                }
                framing = Framing::Length(length);
            }
        }
        Ok(Some(Head {
            body_start: end + 4,
            framing,
        }))
    }

    /// The body, or `None` while more of it is to come. `closed`: no more will.
    fn body(&self, data: &[u8], closed: bool) -> Result<Option<Vec<u8>>> {
        let body = &data[self.body_start..];
        match self.framing {
            Framing::Length(n) => Ok(body.get(..n).map(<[u8]>::to_vec)),
            Framing::UntilClose => Ok(closed.then(|| body.to_vec())),
            // Decode only when this looks like the end, not again for every piece.
            Framing::Chunked if closed || body.ends_with(b"0\r\n\r\n") => dechunk(body),
            Framing::Chunked => Ok(None),
        }
    }
}

/// Decode a chunked body; `None` if the terminating chunk is not there yet.
fn dechunk(mut rest: &[u8]) -> Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") else {
            return Ok(None);
        };
        let line = String::from_utf8_lossy(&rest[..eol]);
        let size = line.split(';').next().unwrap_or_default().trim();
        let size =
            usize::from_str_radix(size, 16).with_context(|| format!("bad chunk size {size:?}"))?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(Some(out));
        }
        let Some(chunk) = rest.get(..size) else {
            return Ok(None);
        };
        out.extend_from_slice(chunk);
        let after = &rest[size..];
        if after.len() < 2 {
            return Ok(None);
        }
        rest = after
            .strip_prefix(b"\r\n")
            .context("chunk is longer than its size")?;
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::oscquery::{OscQueryAdvertiser, build_response, put_name, put_record};
    use crate::query::OscValue;

    const LAN: IpAddr = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9));
    const HOUR: u32 = 3600;

    fn response(answers: u16, additional: u16) -> Vec<u8> {
        let mut out = vec![0, 0, 0x84, 0, 0, 0];
        out.extend_from_slice(&answers.to_be_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(&additional.to_be_bytes());
        out
    }

    fn ptr(instance: &str, ttl: u32) -> Vec<u8> {
        let mut target = Vec::new();
        put_name(&mut target, &format!("{instance}.{SERVICE}"));
        let mut out = response(1, 0);
        put_record(&mut out, SERVICE, TYPE_PTR, false, ttl, &target);
        out
    }

    #[test]
    fn our_own_announcement_resolves() {
        let mut b = Browser::default();
        b.ingest(&build_response("avatar-capture", 8080), LAN);
        b.ingest(&build_response("VRChat-Client-ABC", 8081), LAN);
        let found = b.services();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].name, "VRChat-Client-ABC", "VRChat first");
        assert!(found[0].is_vrchat() && !found[1].is_vrchat());
        let expected = ["127.0.0.1:8080", "192.168.1.9:8080"].map(|a| a.parse().unwrap());
        assert_eq!(found[1].http, expected);
    }

    /// A PTR answer with the SRV in the additional section, every name compressed, and mixed case.
    #[test]
    fn compressed_packet_resolves() {
        let mut p = response(1, 1);
        put_name(&mut p, "_OSCJSON._tcp.local"); // at 12
        p.extend_from_slice(&[0, 12, 0, 1, 0, 0, 0, 120, 0, 6]);
        p.extend_from_slice(&[3, b'A', b'.', b'b', 0xC0, 12]); // instance at 43
        p.extend_from_slice(&[0xC0, 43, 0, 33, 0x80, 1, 0, 0, 0, 120, 0, 10]);
        p.extend_from_slice(&[0, 0, 0, 0, 0x1F, 0x90, 1, b'h', 0xC0, 26]);
        let mut b = Browser::default();
        b.ingest(&p, LAN);
        let found = b.services();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "A.b");
        assert_eq!(found[0].http, ["192.168.1.9:8080".parse().unwrap()]);
    }

    #[test]
    fn missing_srv_is_asked_for_and_goodbye_removes() {
        let mut b = Browser::default();
        assert_eq!(b.query()[5], 1);
        b.ingest(&ptr("Dotted", HOUR), LAN);
        assert!(b.services().is_empty(), "no port known yet");
        let q = b.query();
        assert_eq!(q[5], 2);
        assert!(q.ends_with(&[5, b'l', b'o', b'c', b'a', b'l', 0, 0, 33, 0, 1]));
        b.ingest(&build_response("Dotted", 80), LAN);
        assert_eq!(b.services().len(), 1);
        b.ingest(&ptr("dotted", 0), LAN);
        assert!(b.services().is_empty());
    }

    #[test]
    fn hostile_packets_are_survived_and_bounded() {
        // Every truncation, and every byte replaced by a pointer or an out-of-range value.
        let good = build_response("VRChat-Client-ABC", 9001);
        for i in 0..good.len() {
            let mut b = Browser::default();
            b.ingest(&good[..i], LAN);
            for byte in [0, 0x3F, 0x40, 0xC0, 0xFF] {
                let mut bad = good.clone();
                bad[i] = byte;
                b.ingest(&bad, LAN);
            }
            let _ = (b.services(), b.query());
        }
        // Queries, and services of another type, are not answers.
        let mut b = Browser::default();
        b.ingest(&Browser::default().query(), LAN);
        let mut other = response(1, 0);
        put_record(&mut other, "x._http._tcp.local", 33, false, HOUR, &[0; 7]);
        b.ingest(&other, LAN);
        assert!(b.instances.is_empty());
        for i in 0..1000 {
            b.ingest(&build_response(&format!("s{i}"), 80), LAN);
        }
        assert_eq!(b.services().len(), MAX_SERVICES);
        assert_eq!(b.hosts.len(), MAX_SERVICES);
    }

    #[test]
    fn host_info_defaults_to_the_http_endpoint() {
        let http = "10.0.0.2:8080".parse().unwrap();
        let info = parse_host_info(r#"{"NAME":"x","OSC_IP":"127.0.0.1","OSC_PORT":9000}"#).unwrap();
        assert_eq!(info.osc_addr(http), "127.0.0.1:9000".parse().unwrap());
        assert_eq!(parse_host_info("{}").unwrap().osc_addr(http), http);
        assert!(parse_host_info(r#"{"OSC_PORT":70000}"#).is_err());
    }

    fn body_of(response: &str) -> Result<Option<String>> {
        let Some(head) = Head::parse(response.as_bytes())? else {
            return Ok(None);
        };
        let body = head.body(response.as_bytes(), true)?;
        Ok(body.map(|b| String::from_utf8(b).unwrap()))
    }

    #[test]
    fn http_bodies_are_delimited_every_way() {
        let ok = |r: &str| body_of(r).unwrap();
        let length = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(ok(length).as_deref(), Some("{}"));
        assert_eq!(ok(&length[..length.len() - 1]), None);
        assert_eq!(ok("HTTP/1.1 200 OK\r\nContent-Le"), None);
        let until_close = "HTTP/1.0 200 OK\r\n\r\n{}";
        assert_eq!(ok(until_close).as_deref(), Some("{}"));
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n";
        let full = format!("{chunked}1;x=y\r\n{{\r\n1\r\n}}\r\n0\r\n\r\n");
        assert_eq!(ok(&full).as_deref(), Some("{}"));
        assert_eq!(ok(&format!("{chunked}5\r\n{{")), None);
        for bad in [
            "HTTP/1.1 404 Not Found\r\n\r\n",
            "SSH-2.0-x\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 999999999\r\n\r\n",
            &format!("{chunked}zz\r\n"),
            &format!("{chunked}ffffffffffffffffff\r\n"),
            &format!("{chunked}1\r\nabc\r\n0\r\n\r\n"),
        ] {
            assert!(body_of(bad).is_err(), "{bad:?}");
        }
    }

    /// Serve one connection: read the request head, write `reply`, then hold the connection open
    /// until the client hangs up.
    fn one_shot(reply: Vec<u8>) -> (SocketAddr, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let n = conn.read(&mut buf).unwrap();
                request.extend_from_slice(&buf[..n]);
            }
            let _ = conn.write_all(&reply);
            while conn.read(&mut buf).is_ok_and(|n| n > 0) {}
            String::from_utf8(request).unwrap()
        });
        (addr, server)
    }

    #[test]
    fn fetches_from_a_server_that_keeps_the_connection_open() {
        let body = r#"{"FULL_PATH":"/","CONTENTS":{"x":{"FULL_PATH":"/avatar/parameters/Mood","TYPE":"f","ACCESS":3,"VALUE":[1]}}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let (addr, server) = one_shot(reply.into_bytes());
        let tree = fetch_tree(addr, HTTP_TIMEOUT).unwrap();
        assert_eq!(tree[0].name.as_deref(), Some("Mood"));
        assert_eq!(tree[0].value, [OscValue::Float(1.0)]);
        let request = server.join().unwrap();
        assert!(request.starts_with("GET / HTTP/1.1\r\n"), "{request}");
        assert!(request.contains(&format!("Host: {addr}\r\n")), "{request}");
    }

    #[test]
    fn silent_and_endless_servers_are_given_up_on() {
        let (addr, server) = one_shot(Vec::new());
        let err = fetch_tree(addr, Duration::from_millis(100)).unwrap_err();
        assert!(format!("{err:#}").contains("timed out"), "{err:#}");
        server.join().unwrap();

        let mut endless = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
        endless.resize(MAX_RESPONSE + 64 * 1024, b' ');
        let (addr, server) = one_shot(endless);
        let err = fetch_tree(addr, Duration::from_secs(30)).unwrap_err();
        assert!(format!("{err:#}").contains("larger than"), "{err:#}");
        server.join().unwrap();
    }

    /// Discovery against this crate's own advertiser, minus the multicast hop: its announcement
    /// bytes are handed to the browser directly.
    #[test]
    fn discovers_our_own_advertiser() {
        let advertiser = OscQueryAdvertiser::start("avatar-capture", 9012).unwrap();
        let mut b = Browser::default();
        let announcement = build_response(advertiser.name(), advertiser.http_port());
        b.ingest(&announcement, Ipv4Addr::LOCALHOST.into());
        let service = b.services().remove(0);
        let (http, info) = resolve(&service, HTTP_TIMEOUT).unwrap();
        assert_eq!(info.name.as_deref(), Some("avatar-capture"));
        assert_eq!(info.osc_addr(http), "127.0.0.1:9012".parse().unwrap());
        let tree = fetch_tree(http, HTTP_TIMEOUT).unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].full_path, "/avatar/change");
    }
}
