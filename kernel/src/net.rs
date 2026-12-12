//! Minimal IPv4 network stack over the e1000 driver: Ethernet,
//! ARP, IPv4, ICMP echo (ping), UDP, a TCP client, DHCP, DNS and
//! HTTP/1.0 GET. Everything is blocking-with-polling: callers like
//! the Terminal `ping` and the Browser run `pump` loops with TSC
//! deadlines. No TLS (plain HTTP only - stated plainly in the UI).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::ptr::addr_of_mut;

use crate::netproto::{ETH_ARP, ETH_IPV4, PROTO_ICMP, PROTO_TCP, PROTO_UDP};
use crate::{e1000, netproto, serial_println};

pub fn tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}
// Nominal TSC rate for deadlines: 1.5e9 cycles ~ 0.5-1 s on typical
// hosts; timeouts below are generous multiples of the real RTTs.
const TSC_PER_SEC: u64 = 1_500_000_000;

#[derive(Clone, Copy, PartialEq)]
enum TcpState {
    SynSent,
    Established,
    CloseWait,
    Closed,
}

struct Tcp {
    peer_ip: [u8; 4],
    peer_port: u16,
    local_port: u16,
    state: TcpState,
    local_seq: u32, // next seq to send
    peer_next: u32, // next seq expected from peer
    peer_ack: u32,  // latest ack from peer
    recv: Vec<u8>,
    ooo: Vec<(u32, Vec<u8>)>,
    fin: bool,
    rst: bool,
}

struct Iface {
    mac: [u8; 6],
    ip: [u8; 4],
    mask: [u8; 4],
    gw: [u8; 4],
    dns: [u8; 4],
    arp: [([u8; 4], [u8; 6]); 4],
    arp_next: usize,
    ip_id: u16,
    dhcp_xid: u32,
    dhcp_pending: Option<([u8; 4], [u8; 4], [u8; 4], [u8; 4], u8, [u8; 4])>, // ip,mask,gw,dns,type,server
    ping_id: u16,
    ping_seq: u16,
    ping_got: Option<u64>, // tsc when matching reply arrived
    ping_sent_tsc: u64,
    dns_id: u16,
    dns_result: Option<[u8; 4]>,
    tcp: Option<Tcp>,
    next_port: u16,
    rx_count: u32,
    tx_count: u32,
}

static mut NET: Option<Iface> = None;

fn with_iface<R>(f: impl FnOnce(&mut Iface) -> R) -> Option<R> {
    unsafe { (*addr_of_mut!(NET)).as_mut().map(f) }
}

pub fn init() -> bool {
    if !e1000::present() && !e1000::init() {
        return false;
    }
    let mac = e1000::mac();
    unsafe {
        *addr_of_mut!(NET) = Some(Iface {
            mac,
            ip: [0, 0, 0, 0],
            mask: [255, 255, 255, 0],
            gw: [0, 0, 0, 0],
            dns: [0, 0, 0, 0],
            arp: [([0, 0, 0, 0], [0; 6]); 4],
            arp_next: 0,
            ip_id: 1,
            dhcp_xid: 0x5749_4E52,
            dhcp_pending: None,
            ping_id: 0x5749,
            ping_seq: 0,
            ping_got: None,
            ping_sent_tsc: 0,
            dns_id: 0x100,
            dns_result: None,
            tcp: None,
            next_port: 40000,
            rx_count: 0,
            tx_count: 0,
        });
    }
    serial_println!("NET: stack ready (DHCP on first use; plain HTTP only, no TLS)");
    true
}

pub fn present() -> bool {
    unsafe { (*addr_of_mut!(NET)).is_some() }
}

pub fn has_ip() -> bool {
    with_iface(|s| s.ip != [0, 0, 0, 0]).unwrap_or(false)
}

pub fn fmt_ip(ip: [u8; 4]) -> String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

pub fn parse_ip(s: &str) -> Option<[u8; 4]> {
    let mut parts = s.trim().split('.');
    let mut out = [0u8; 4];
    for i in 0..4 {
        let p = parts.next()?;
        if p.is_empty() || p.len() > 3 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        out[i] = p.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

fn send_frame(dst_mac: [u8; 6], ethertype: u16, payload: &[u8]) -> bool {
    let mac = with_iface(|s| s.mac).unwrap_or([0; 6]);
    let frame = netproto::build_eth(dst_mac, mac, ethertype, payload);
    let ok = e1000::send_frame(&frame);
    if ok {
        with_iface(|s| s.tx_count += 1);
    }
    ok
}

fn arp_cache_get(ip: [u8; 4]) -> Option<[u8; 6]> {
    if ip == [0, 0, 0, 0] {
        return None; // uninitialised cache slots hold 0.0.0.0
    }
    with_iface(|s| {
        for (i, m) in s.arp.iter() {
            if *i == ip && *i != [0, 0, 0, 0] {
                return Some(*m);
            }
        }
        None
    })
    .flatten()
}

fn arp_cache_put(ip: [u8; 4], mac: [u8; 6]) {
    with_iface(|s| {
        for e in s.arp.iter_mut() {
            if e.0 == ip {
                *e = (ip, mac);
                return;
            }
        }
        let idx = s.arp_next;
        s.arp[idx] = (ip, mac);
        s.arp_next = (idx + 1) % 4;
    });
}

fn send_arp_request(target: [u8; 4]) {
    let (mac, ip) = with_iface(|s| (s.mac, s.ip)).unwrap_or(([0; 6], [0; 4]));
    let p = netproto::build_arp(1, mac, ip, [0; 6], target);
    send_frame([0xFF; 6], ETH_ARP, &p);
}

fn same_subnet(a: [u8; 4], b: [u8; 4], mask: [u8; 4]) -> bool {
    (0..4).all(|i| a[i] & mask[i] == b[i] & mask[i])
}

fn pump<F: FnMut(&Iface) -> bool>(nominal_secs: u64, mut cond: F) -> bool {
    let deadline = tsc().wrapping_add(nominal_secs * TSC_PER_SEC);
    loop {
        // Keep the UI/clock/user processes serviced during waits
        // (and advance the watchdog progress counter).
        crate::service_main_duties();
        poll();
        let done = with_iface(|s| cond(s)).unwrap_or(false);
        if done {
            return true;
        }
        if tsc() > deadline {
            return false;
        }
    }
}

fn resolve_mac(ip: [u8; 4]) -> Option<[u8; 6]> {
    if let Some(m) = arp_cache_get(ip) {
        return Some(m);
    }
    send_arp_request(ip);
    let mut tries = 0;
    loop {
        if pump(1, |s| s.arp.iter().any(|(i, _)| *i == ip)) {
            return arp_cache_get(ip);
        }
        tries += 1;
        if tries >= 3 {
            return None;
        }
        send_arp_request(ip);
    }
}

fn send_ip(dst: [u8; 4], proto: u8, payload: &[u8]) -> bool {
    let (mac, my_ip, mask, gw) = with_iface(|s| (s.mac, s.ip, s.mask, s.gw)).unwrap_or(([0; 6], [0; 4], [0; 4], [0; 4]));
    let _ = mac;
    let dst_mac = if dst == [255, 255, 255, 255] {
        [0xFF; 6] // broadcast: no ARP needed
    } else {
        let nexthop = if same_subnet(my_ip, dst, mask) { dst } else { gw };
        match resolve_mac(nexthop) {
            Some(m) => m,
            None => return false,
        }
    };
    let id = with_iface(|s| {
        s.ip_id = s.ip_id.wrapping_add(1);
        s.ip_id
    }).unwrap_or(1);
    let pkt = netproto::build_ipv4(id, my_ip, dst, proto, payload);
    send_frame(dst_mac, ETH_IPV4, &pkt)
}

fn send_udp(dst: [u8; 4], sport: u16, dport: u16, payload: &[u8]) {
    let seg = netproto::build_udp(sport, dport, payload);
    let _ = send_ip(dst, PROTO_UDP, &seg);
}

fn send_icmp_echo(dst: [u8; 4], seq: u16) {
    let id = with_iface(|s| s.ping_id).unwrap_or(0x5749);
    let seg = netproto::build_icmp_echo(id, seq, &[0u8; 32]);
    let _ = send_ip(dst, PROTO_ICMP, &seg);
}

/// Blocking DHCP (3 attempts). Returns true once we hold a lease.
pub fn ensure_ip() -> bool {
    if has_ip() {
        return true;
    }
    let (mac, xid) = with_iface(|s| (s.mac, s.dhcp_xid)).unwrap_or(([0; 6], 0x57494E52));
    for _attempt in 0..3 {
        let pkt = netproto::build_dhcp_discover(xid, mac);
        send_udp([255, 255, 255, 255], 68, 67, &pkt);
        let got_offer = pump(2, |s| matches!(s.dhcp_pending, Some((_, _, _, _, 2, _))));
        // REQUEST with offered address.
        let Some((offered, _m, _g, _d, _, server)) = with_iface(|s| s.dhcp_pending).flatten() else {
            continue;
        };
        if !got_offer {
            continue;
        }
        let req = netproto::build_dhcp_request(xid, mac, offered, if server != [0; 4] { Some(server) } else { None });
        send_udp([255, 255, 255, 255], 68, 67, &req);
        let ok = pump(2, |s| matches!(s.dhcp_pending, Some((_, _, _, _, 5, _))));
        if ok {
            let (ip, mask, gw, dns, _, _) = with_iface(|s| s.dhcp_pending).flatten().unwrap();
            with_iface(|s| {
                s.ip = ip;
                s.mask = if mask == [0; 4] { [255, 255, 255, 0] } else { mask };
                s.gw = if gw == [0; 4] { [10, 0, 2, 2] } else { gw };
                s.dns = if dns == [0; 4] { s.gw } else { dns };
            });
            let (ip2, mask2, gw2, dns2) = with_iface(|s| (s.ip, s.mask, s.gw, s.dns)).unwrap();
            serial_println!("DHCP: ip={} mask={} gw={} dns={}", fmt_ip(ip2), fmt_ip(mask2), fmt_ip(gw2), fmt_ip(dns2));
            return true;
        }
    }
    serial_println!("DHCP: failed (no lease after 3 attempts)");
    false
}

pub fn my_ip() -> [u8; 4] {
    with_iface(|s| s.ip).unwrap_or([0; 4])
}

/// (ip, mask, gateway, dns) - zeroes if no lease yet.
pub fn addrs() -> ([u8; 4], [u8; 4], [u8; 4], [u8; 4]) {
    with_iface(|s| (s.ip, s.mask, s.gw, s.dns)).unwrap_or(([0; 4], [0; 4], [0; 4], [0; 4]))
}

/// (frames received, frames transmitted) since boot.
pub fn counters() -> (u32, u32) {
    with_iface(|s| (s.rx_count, s.tx_count)).unwrap_or((0, 0))
}

/// Resolve a hostname (or pass through a literal IP) via DNS.
pub fn resolve_name(host: &str) -> Option<[u8; 4]> {
    if let Some(ip) = parse_ip(host) {
        return Some(ip);
    }
    if !ensure_ip() {
        return None;
    }
    let (id, dns) = with_iface(|s| {
        s.dns_id = s.dns_id.wrapping_add(1);
        (s.dns_id, s.dns)
    }).unwrap_or((1, [10, 0, 2, 3]));
    with_iface(|s| s.dns_result = None);
    let q = netproto::build_dns_query(id, host)?;
    send_udp(dns, 5353, 53, &q);
    let ok = pump(3, |s| s.dns_result.is_some());
    if ok {
        let r = with_iface(|s| s.dns_result).flatten();
        if let Some(ip) = r {
            serial_println!("DNS: {host} -> {}", fmt_ip(ip));
        }
        r
    } else {
        serial_println!("DNS: no answer for {host}");
        None
    }
}

/// One ICMP echo; returns nominal ms RTT. Performs DHCP first.
pub fn ping(host: &str) -> Option<u64> {
    let dst = resolve_name(host)?;
    if !ensure_ip() {
        return None;
    }
    let seq = with_iface(|s| {
        s.ping_seq = s.ping_seq.wrapping_add(1);
        s.ping_got = None;
        s.ping_seq
    }).unwrap_or(1);
    with_iface(|s| s.ping_sent_tsc = tsc());
    send_icmp_echo(dst, seq);
    let ok = pump(2, |s| s.ping_got.is_some());
    if ok {
        let t = with_iface(|s| s.ping_got).flatten().unwrap_or(0);
        let t0 = with_iface(|s| s.ping_sent_tsc).unwrap_or(0);
        serial_println!("ICMP echo reply from {} seq={}", fmt_ip(dst), seq);
        Some((t - t0) / 1_000_000)
    } else {
        serial_println!("ICMP echo timeout for {} seq={}", fmt_ip(dst), seq);
        None
    }
}

// ------------------------------------------------------------- TCP

const FL_FIN: u8 = 0x01;
const FL_SYN: u8 = 0x02;
const FL_RST: u8 = 0x04;
const FL_PSH: u8 = 0x08;
const FL_ACK: u8 = 0x10;

fn tcp_send(flags: u8, payload: &[u8]) {
    let Some(t) = with_iface(|s| s.tcp.as_ref().map(|t| (t.peer_ip, t.peer_port, t.local_port, t.local_seq, t.peer_next, s.ip))).flatten() else {
        return;
    };
    let (peer_ip, peer_port, local_port, seq, ack, my_ip) = t;
    let seg = netproto::build_tcp(my_ip, peer_ip, local_port, peer_port, seq, ack, flags, 65535, payload);
    let _ = send_ip(peer_ip, PROTO_TCP, &seg);
}

fn tcp_connect(ip: [u8; 4], port: u16) -> bool {
    let local_port = with_iface(|s| {
        let p = s.next_port;
        s.next_port += 1;
        p
    }).unwrap_or(40000);
    let isn = (tsc() as u32) ^ 0x5749_4E52;
    with_iface(|s| {
        s.tcp = Some(Tcp {
            peer_ip: ip,
            peer_port: port,
            local_port,
            state: TcpState::SynSent,
            local_seq: isn,
            peer_next: 0,
            peer_ack: isn,
            recv: Vec::new(),
            ooo: Vec::new(),
            fin: false,
            rst: false,
        });
    });
    for _ in 0..3 {
        with_iface(|s| {
            if let Some(t) = s.tcp.as_mut() {
                t.local_seq = isn; // SYN retransmit reuses seq
            }
        });
        tcp_send(FL_SYN, &[]);
        with_iface(|s| {
            if let Some(t) = s.tcp.as_mut() {
                t.local_seq = isn.wrapping_add(1);
            }
        });
        if pump(2, |s| matches!(s.tcp.as_ref().map(|t| t.state), Some(TcpState::Established))) {
            // handle_tcp already ACKed the SYN-ACK.
            serial_println!("TCP: connected {}:{} from local port {}", fmt_ip(ip), port, local_port);
            return true;
        }
    }
    with_iface(|s| s.tcp = None);
    false
}

fn handle_tcp(src: [u8; 4], seg: &[u8]) {
    let Some(pkt) = netproto::parse_tcp(seg) else { return };
    let (sport, seq, ack, flags, payload) = (pkt.sport, pkt.seq, pkt.ack, pkt.flags, pkt.payload);
    let mut send_ack = false;
    with_iface(|s| {
        let Some(t) = s.tcp.as_mut() else { return };
        if t.peer_ip != src || t.peer_port != sport {
            return;
        }
        if flags & FL_RST != 0 {
            t.rst = true;
            t.state = TcpState::Closed;
            return;
        }
        t.peer_ack = ack;
        if flags & FL_SYN != 0 && flags & FL_ACK != 0 {
            t.peer_next = seq.wrapping_add(1);
            t.state = TcpState::Established;
            send_ack = true;
            return;
        }
        if !payload.is_empty() && t.state == TcpState::Established {
            let end = seq.wrapping_add(payload.len() as u32);
            if seq == t.peer_next {
                t.recv.extend_from_slice(payload);
                t.peer_next = end;
                // Drain buffered OOO segments that now fit.
                loop {
                    let pos = t.ooo.iter().position(|(sq, _)| *sq == t.peer_next);
                    match pos {
                        Some(i) => {
                            let (_, data) = t.ooo.remove(i);
                            t.peer_next = t.peer_next.wrapping_add(data.len() as u32);
                            t.recv.extend_from_slice(&data);
                        }
                        None => break,
                    }
                }
                send_ack = true;
            } else if seq.wrapping_sub(t.peer_next) < 0x8000_0000 {
                // Ahead of peer_next but within window: buffer it.
                if end.wrapping_sub(t.peer_next) < 262144 && !t.ooo.iter().any(|(sq, _)| *sq == seq) {
                    t.ooo.push((seq, payload.to_vec()));
                    send_ack = true;
                }
            }
            // else: old segment (already received) - just re-ACK below.
            if flags & FL_FIN != 0 {
                // FIN sits after payload.
                if end == t.peer_next {
                    t.fin = true;
                    t.peer_next = t.peer_next.wrapping_add(1);
                    t.state = TcpState::CloseWait;
                    send_ack = true;
                }
            }
        } else if flags & FL_FIN != 0 && seq == t.peer_next {
            t.fin = true;
            t.peer_next = t.peer_next.wrapping_add(1);
            t.state = TcpState::CloseWait;
            send_ack = true;
        }
    });
    if send_ack {
        tcp_send(FL_ACK, &[]);
    }
}

pub struct HttpResp {
    pub status: u16,
    pub body: Vec<u8>,
    pub location: Option<String>,
}

fn decode_chunked(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let text = String::from_utf8_lossy(data).into_owned();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        // Find end of chunk-size line.
        let line_end = match bytes[pos..].iter().position(|&b| b == b'\n') {
            Some(p) => pos + p,
            None => break,
        };
        let line = String::from_utf8_lossy(&bytes[pos..line_end]).trim().to_string();
        let size_str = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_str, 16).unwrap_or(0);
        pos = line_end + 1;
        if size == 0 {
            break;
        }
        let end = (pos + size).min(bytes.len());
        out.extend_from_slice(&bytes[pos..end]);
        pos = end;
        // Skip trailing CRLF.
        while pos < bytes.len() && (bytes[pos] == b'\r' || bytes[pos] == b'\n') {
            pos += 1;
        }
    }
    out
}

/// Plain-HTTP GET (no TLS). Follows no redirects (caller decides).
pub fn http_get(url: &str) -> Result<HttpResp, String> {
    let rest = url.strip_prefix("http://").ok_or_else(|| {
        if url.starts_with("https://") {
            "HTTPS is not supported yet (plain HTTP only)".to_string()
        } else {
            "URL must start with http://".to_string()
        }
    })?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !p.is_empty() => {
            (h.to_string(), p.parse::<u16>().unwrap_or(80))
        }
        _ => (hostport.to_string(), 80),
    };
    if !ensure_ip() {
        return Err("no network address (DHCP failed)".into());
    }
    let ip = resolve_name(&host).ok_or_else(|| alloc::format!("cannot resolve {host}"))?;
    if !tcp_connect(ip, port) {
        return Err(alloc::format!("TCP connect to {}:{port} failed", fmt_ip(ip)));
    }
    let req = alloc::format!("GET {path} HTTP/1.0\r\nHost: {host}\r\nUser-Agent: WinRus/1.0\r\nAccept: */*\r\n\r\n");
    // Send in <=1460-byte segments.
    let mut off = 0;
    while off < req.len() {
        let end = (off + 1460).min(req.len());
        tcp_send(FL_PSH | FL_ACK, &req.as_bytes()[off..end]);
        with_iface(|s| {
            if let Some(t) = s.tcp.as_mut() {
                t.local_seq = t.local_seq.wrapping_add((end - off) as u32);
            }
        });
        off = end;
    }
    let _ = pump(15, |s| {
        matches!(s.tcp.as_ref().map(|t| t.state), Some(TcpState::CloseWait) | Some(TcpState::Closed))
    });
    let (body_all, fin) = with_iface(|s| {
        s.tcp.as_ref().map(|t| (t.recv.clone(), t.fin || t.rst)).unwrap_or_default()
    }).unwrap_or_default();
    // Close politely (FIN) and drop the connection state.
    tcp_send(FL_FIN | FL_ACK, &[]);
    with_iface(|s| {
        if let Some(t) = s.tcp.as_mut() {
            t.local_seq = t.local_seq.wrapping_add(1);
        }
        s.tcp = None;
    });
    if body_all.is_empty() {
        return Err("empty response from server".into());
    }
    let text = String::from_utf8_lossy(&body_all).into_owned();
    let header_end = text.find("\r\n\r\n").map(|i| (i, 4)).or_else(|| text.find("\n\n").map(|i| (i, 2)));
    let (head, body_lossy) = match header_end {
        Some((i, n)) => (text[..i].to_string(), text[i + n..].to_string()),
        None => (String::new(), text.clone()),
    };
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut location = None;
    let mut chunked = false;
    for line in head.lines() {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("location:") {
            location = Some(v.trim().to_string());
        }
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
    }
    let body = if chunked {
        decode_chunked(body_lossy.as_bytes())
    } else {
        body_lossy.into_bytes()
    };
    serial_println!("HTTP: GET {url} -> {status} ({} bytes{} )", body.len(), if fin { ", closed by peer" } else { "" });
    Ok(HttpResp { status, body, location })
}

// --------------------------------------------------------- framing

fn handle_frame(f: &[u8]) {
    let Some(eth) = netproto::parse_eth(f) else { return };
    if eth.ethertype == ETH_ARP {
        let Some(arp) = netproto::parse_arp(eth.payload) else { return };
        arp_cache_put(arp.sender_ip, arp.sender_mac);
        if arp.op == 1 {
            let (mac, my_ip) = with_iface(|s| (s.mac, s.ip)).unwrap_or(([0; 6], [0; 4]));
            if my_ip != [0; 4] && arp.target_ip == my_ip {
                let p = netproto::build_arp(2, mac, my_ip, arp.sender_mac, arp.sender_ip);
                send_frame(arp.sender_mac, ETH_ARP, &p);
            }
        }
        return;
    }
    if eth.ethertype != ETH_IPV4 {
        return;
    }
    let Some(ip) = netproto::parse_ipv4(eth.payload) else { return };
    let (proto, src, dst, seg) = (ip.proto, ip.src, ip.dst, ip.payload);
    let my_ip = with_iface(|s| s.ip).unwrap_or([0; 4]);
    let for_us = dst == my_ip || dst == [255, 255, 255, 255] || my_ip == [0; 4];
    // DHCP ACKs are unicast to the offered address, which we do not
    // own yet - always accept UDP traffic addressed to port 68.
    let is_dhcp = proto == PROTO_UDP
        && seg.len() >= 8
        && u16::from_be_bytes([seg[2], seg[3]]) == 68;
    if !for_us && !is_dhcp {
        return;
    }
    match proto {
        PROTO_ICMP => {
            let Some(icmp) = netproto::parse_icmp(seg) else { return };
            if icmp.typ == 8 {
                if let Some(reply) = netproto::build_icmp_reply(seg) {
                    let _ = send_ip(src, PROTO_ICMP, &reply);
                }
            } else if icmp.typ == 0 {
                with_iface(|s| {
                    if icmp.id == s.ping_id && icmp.seq == s.ping_seq {
                        s.ping_got = Some(tsc());
                    }
                });
            }
        }
        PROTO_UDP => {
            let Some(udp) = netproto::parse_udp(seg) else { return };
            let payload = udp.payload;
            if udp.dport == 68 {
                let Some(dhcp) = netproto::parse_dhcp(payload) else { return };
                let my_xid = with_iface(|s| s.dhcp_xid).unwrap_or(0);
                if dhcp.xid != my_xid {
                    serial_println!("DHCP: ignoring packet with xid 0x{:x} (want 0x{my_xid:x})", dhcp.xid);
                    return;
                }
                serial_println!("DHCP: message type={} yiaddr={}", dhcp.msg_type, fmt_ip(dhcp.yiaddr));
                with_iface(|s| {
                    s.dhcp_pending = Some((
                        dhcp.yiaddr,
                        dhcp.mask.unwrap_or([0; 4]),
                        dhcp.router.unwrap_or([0; 4]),
                        dhcp.dns.unwrap_or([0; 4]),
                        dhcp.msg_type,
                        dhcp.server.unwrap_or([0; 4]),
                    ));
                });
            } else if udp.dport == 5353 {
                let my_id = with_iface(|s| s.dns_id).unwrap_or(0);
                if let Some(ip) = netproto::parse_dns_a(payload, my_id) {
                    with_iface(|s| s.dns_result = Some(ip));
                }
            }
        }
        PROTO_TCP => handle_tcp(src, seg),
        _ => {}
    }
}

/// Drain the RX ring. Called from the kernel main loop and from all
/// blocking network waits.
pub fn poll() {
    if !present() {
        return;
    }
    let mut frame: Vec<u8> = Vec::with_capacity(2048);
    while e1000::recv_frame(&mut frame) {
        with_iface(|s| s.rx_count += 1);
        handle_frame(&frame);
    }
}
