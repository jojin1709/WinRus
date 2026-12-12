//! Pure packet building/parsing for Ethernet/ARP/IPv4/ICMP/UDP/TCP/
//! DHCP/DNS. No hardware access and no panics on malformed input:
//! every parser bounds-checks and returns `None` for truncated or
//! inconsistent packets. This module is shared between the kernel
//! (`net.rs` calls these helpers) and the host-side unit tests in
//! `src/netproto_tests.rs` (included there by path), which check
//! them against golden packets captured from QEMU (`net.pcap`).

use alloc::vec::Vec;

pub const ETH_ARP: u16 = 0x0806;
pub const ETH_IPV4: u16 = 0x0800;
pub const PROTO_ICMP: u8 = 1;
pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

pub const FLAG_FIN: u8 = 0x01;
pub const FLAG_SYN: u8 = 0x02;
pub const FLAG_RST: u8 = 0x04;
pub const FLAG_PSH: u8 = 0x08;
pub const FLAG_ACK: u8 = 0x10;

// ------------------------------------------------------------ checksums

/// Internet checksum (one's complement) over `data` (odd byte padded).
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += ((data[i] as u32) << 8) | data[i + 1] as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Transport checksum with the IPv4 pseudo-header prepended.
pub fn pseudo_checksum(src: [u8; 4], dst: [u8; 4], proto: u8, segment: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for i in 0..2 {
        let s_word = u16::from_be_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
        let d_word = u16::from_be_bytes([dst[i * 2], dst[i * 2 + 1]]) as u32;
        sum += s_word + d_word;
    }
    sum += proto as u32 + segment.len() as u32;
    let mut i = 0;
    while i + 1 < segment.len() {
        sum += ((segment[i] as u32) << 8) | segment[i + 1] as u32;
        i += 2;
    }
    if i < segment.len() {
        sum += (segment[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// True if `data` (header including its checksum field) sums to zero.
pub fn checksum_valid(data: &[u8]) -> bool {
    checksum(data) == 0
}

// ------------------------------------------------------------- Ethernet

pub fn build_eth(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    frame.extend_from_slice(&dst);
    frame.extend_from_slice(&src);
    frame.extend_from_slice(&ethertype.to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

pub struct EthPacket<'a> {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
}

pub fn parse_eth(frame: &[u8]) -> Option<EthPacket<'_>> {
    if frame.len() < 14 {
        return None;
    }
    Some(EthPacket {
        dst: frame[0..6].try_into().ok()?,
        src: frame[6..12].try_into().ok()?,
        ethertype: u16::from_be_bytes([frame[12], frame[13]]),
        payload: &frame[14..],
    })
}

// ------------------------------------------------------------------ ARP

pub struct ArpPacket {
    pub op: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

pub fn parse_arp(payload: &[u8]) -> Option<ArpPacket> {
    if payload.len() < 28 {
        return None;
    }
    if u16::from_be_bytes([payload[0], payload[1]]) != 1
        || u16::from_be_bytes([payload[2], payload[3]]) != ETH_IPV4
        || payload[4] != 6
        || payload[5] != 4
    {
        return None;
    }
    Some(ArpPacket {
        op: u16::from_be_bytes([payload[6], payload[7]]),
        sender_mac: payload[8..14].try_into().ok()?,
        sender_ip: payload[14..18].try_into().ok()?,
        target_mac: payload[18..24].try_into().ok()?,
        target_ip: payload[24..28].try_into().ok()?,
    })
}

pub fn build_arp(
    op: u16,
    sender_mac: [u8; 6],
    sender_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> Vec<u8> {
    let mut p = Vec::with_capacity(28);
    p.extend_from_slice(&1u16.to_be_bytes());
    p.extend_from_slice(&ETH_IPV4.to_be_bytes());
    p.push(6);
    p.push(4);
    p.extend_from_slice(&op.to_be_bytes());
    p.extend_from_slice(&sender_mac);
    p.extend_from_slice(&sender_ip);
    p.extend_from_slice(&target_mac);
    p.extend_from_slice(&target_ip);
    p
}

// ----------------------------------------------------------------- IPv4

pub struct Ipv4Packet<'a> {
    pub ihl: usize,
    pub total_len: usize,
    pub id: u16,
    pub flags_frag: u16,
    pub ttl: u8,
    pub proto: u8,
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub payload: &'a [u8],
}

pub fn parse_ipv4(pkt: &[u8]) -> Option<Ipv4Packet<'_>> {
    if pkt.len() < 20 {
        return None;
    }
    if pkt[0] >> 4 != 4 {
        return None;
    }
    let ihl = ((pkt[0] & 0x0F) as usize) * 4;
    if ihl < 20 || ihl > pkt.len() {
        return None;
    }
    let total_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if total_len < ihl || total_len > pkt.len() {
        return None; // truncated (or bogus length field)
    }
    Some(Ipv4Packet {
        ihl,
        total_len,
        id: u16::from_be_bytes([pkt[4], pkt[5]]),
        flags_frag: u16::from_be_bytes([pkt[6], pkt[7]]),
        ttl: pkt[8],
        proto: pkt[9],
        src: pkt[12..16].try_into().ok()?,
        dst: pkt[16..20].try_into().ok()?,
        payload: &pkt[ihl..total_len],
    })
}

pub fn build_ipv4(
    id: u16,
    src: [u8; 4],
    dst: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut hdr = Vec::with_capacity(total);
    hdr.push(0x45);
    hdr.push(0);
    hdr.extend_from_slice(&(total as u16).to_be_bytes());
    hdr.extend_from_slice(&id.to_be_bytes());
    hdr.extend_from_slice(&0x4000u16.to_be_bytes()); // DF
    hdr.push(64);
    hdr.push(proto);
    hdr.extend_from_slice(&[0, 0]);
    hdr.extend_from_slice(&src);
    hdr.extend_from_slice(&dst);
    let c = checksum(&hdr);
    hdr[10] = (c >> 8) as u8;
    hdr[11] = (c & 0xFF) as u8;
    hdr.extend_from_slice(payload);
    hdr
}

// ----------------------------------------------------------------- ICMP

pub struct IcmpPacket<'a> {
    pub typ: u8,
    pub code: u8,
    pub id: u16,
    pub seq: u16,
    pub payload: &'a [u8],
}

pub fn parse_icmp(seg: &[u8]) -> Option<IcmpPacket<'_>> {
    if seg.len() < 8 {
        return None;
    }
    Some(IcmpPacket {
        typ: seg[0],
        code: seg[1],
        id: u16::from_be_bytes([seg[4], seg[5]]),
        seq: u16::from_be_bytes([seg[6], seg[7]]),
        payload: &seg[8..],
    })
}

pub fn build_icmp_echo(id: u16, seq: u16, data: &[u8]) -> Vec<u8> {
    let mut seg = Vec::with_capacity(8 + data.len());
    seg.extend_from_slice(&[8, 0, 0, 0]);
    seg.extend_from_slice(&id.to_be_bytes());
    seg.extend_from_slice(&seq.to_be_bytes());
    seg.extend_from_slice(data);
    let c = checksum(&seg);
    seg[2] = (c >> 8) as u8;
    seg[3] = (c & 0xFF) as u8;
    seg
}

/// Build an echo reply (type 0) from a parsed echo request segment.
pub fn build_icmp_reply(request_seg: &[u8]) -> Option<Vec<u8>> {
    let p = parse_icmp(request_seg)?;
    if p.typ != 8 {
        return None;
    }
    let mut seg = request_seg.to_vec();
    seg[0] = 0;
    seg[2] = 0;
    seg[3] = 0;
    let c = checksum(&seg);
    seg[2] = (c >> 8) as u8;
    seg[3] = (c & 0xFF) as u8;
    Some(seg)
}

// ------------------------------------------------------------------ UDP

pub struct UdpPacket<'a> {
    pub sport: u16,
    pub dport: u16,
    pub payload: &'a [u8],
}

pub fn parse_udp(seg: &[u8]) -> Option<UdpPacket<'_>> {
    if seg.len() < 8 {
        return None;
    }
    let ulen = u16::from_be_bytes([seg[4], seg[5]]) as usize;
    if ulen < 8 || ulen > seg.len() {
        return None;
    }
    Some(UdpPacket {
        sport: u16::from_be_bytes([seg[0], seg[1]]),
        dport: u16::from_be_bytes([seg[2], seg[3]]),
        payload: &seg[8..ulen],
    })
}

pub fn build_udp(sport: u16, dport: u16, payload: &[u8]) -> Vec<u8> {
    let mut seg = Vec::with_capacity(8 + payload.len());
    seg.extend_from_slice(&sport.to_be_bytes());
    seg.extend_from_slice(&dport.to_be_bytes());
    seg.extend_from_slice(&((8 + payload.len()) as u16).to_be_bytes());
    seg.extend_from_slice(&[0, 0]); // checksum 0 (allowed for IPv4)
    seg.extend_from_slice(payload);
    seg
}

// ------------------------------------------------------------------ TCP

pub struct TcpPacket<'a> {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub doff: usize,
    pub flags: u8,
    pub window: u16,
    pub payload: &'a [u8],
}

pub fn parse_tcp(seg: &[u8]) -> Option<TcpPacket<'_>> {
    if seg.len() < 20 {
        return None;
    }
    let doff = ((seg[12] >> 4) as usize) * 4;
    if doff < 20 || doff > seg.len() {
        return None;
    }
    Some(TcpPacket {
        sport: u16::from_be_bytes([seg[0], seg[1]]),
        dport: u16::from_be_bytes([seg[2], seg[3]]),
        seq: u32::from_be_bytes([seg[4], seg[5], seg[6], seg[7]]),
        ack: u32::from_be_bytes([seg[8], seg[9], seg[10], seg[11]]),
        doff,
        flags: seg[13],
        window: u16::from_be_bytes([seg[14], seg[15]]),
        payload: &seg[doff..],
    })
}

#[allow(clippy::too_many_arguments)]
pub fn build_tcp(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut seg = Vec::with_capacity(20 + payload.len());
    seg.extend_from_slice(&sport.to_be_bytes());
    seg.extend_from_slice(&dport.to_be_bytes());
    seg.extend_from_slice(&seq.to_be_bytes());
    seg.extend_from_slice(&ack.to_be_bytes());
    seg.push(5 << 4);
    seg.push(flags);
    seg.extend_from_slice(&window.to_be_bytes());
    seg.extend_from_slice(&[0, 0]);
    seg.extend_from_slice(&[0, 0]);
    seg.extend_from_slice(payload);
    let c = pseudo_checksum(src_ip, dst_ip, PROTO_TCP, &seg);
    seg[16] = (c >> 8) as u8;
    seg[17] = (c & 0xFF) as u8;
    seg
}

// ----------------------------------------------------------------- DHCP

pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_ACK: u8 = 5;

pub struct DhcpPacket {
    pub op: u8,
    pub xid: u32,
    pub ciaddr: [u8; 4],
    pub yiaddr: [u8; 4],
    pub chaddr: [u8; 6],
    pub broadcast: bool,
    pub msg_type: u8,
    pub mask: Option<[u8; 4]>,
    pub router: Option<[u8; 4]>,
    pub dns: Option<[u8; 4]>,
    pub server: Option<[u8; 4]>,
    pub requested: Option<[u8; 4]>,
}

pub fn parse_dhcp(payload: &[u8]) -> Option<DhcpPacket> {
    if payload.len() < 240 {
        return None;
    }
    if payload[236..240] != [99, 130, 83, 99] {
        return None; // bad magic cookie
    }
    let mut out = DhcpPacket {
        op: payload[0],
        xid: u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]),
        ciaddr: payload[12..16].try_into().ok()?,
        yiaddr: payload[16..20].try_into().ok()?,
        chaddr: payload[28..34].try_into().ok()?,
        broadcast: payload[10] & 0x80 != 0,
        msg_type: 0,
        mask: None,
        router: None,
        dns: None,
        server: None,
        requested: None,
    };
    let mut i = 240usize;
    while i < payload.len() {
        match payload[i] {
            0 => i += 1,
            255 => break,
            code => {
                if i + 2 > payload.len() {
                    return None;
                }
                let len = payload[i + 1] as usize;
                if i + 2 + len > payload.len() {
                    return None; // option overruns the packet
                }
                let v = &payload[i + 2..i + 2 + len];
                match code {
                    1 if v.len() >= 4 => out.mask = Some(v[..4].try_into().ok()?),
                    3 if v.len() >= 4 => out.router = Some(v[..4].try_into().ok()?),
                    6 if v.len() >= 4 => out.dns = Some(v[..4].try_into().ok()?),
                    50 if v.len() >= 4 => out.requested = Some(v[..4].try_into().ok()?),
                    53 if !v.is_empty() => out.msg_type = v[0],
                    54 if v.len() >= 4 => out.server = Some(v[..4].try_into().ok()?),
                    _ => {}
                }
                i += 2 + len;
            }
        }
    }
    Some(out)
}

fn bootp_header(xid: u32, mac: [u8; 6]) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(300);
    pkt.push(1); // op request
    pkt.push(1); // htype ethernet
    pkt.push(6); // hlen
    pkt.push(0); // hops
    pkt.extend_from_slice(&xid.to_be_bytes());
    pkt.extend_from_slice(&[0, 0]); // secs
    pkt.extend_from_slice(&0x8000u16.to_be_bytes()); // broadcast flag
    pkt.extend_from_slice(&[0u8; 16]); // ciaddr yiaddr siaddr giaddr
    pkt.extend_from_slice(&mac);
    pkt.extend_from_slice(&[0u8; 10]); // chaddr pad to 16
    pkt.extend_from_slice(&[0u8; 64]); // sname
    pkt.extend_from_slice(&[0u8; 128]); // file
    pkt.extend_from_slice(&[99, 130, 83, 99]); // magic cookie
    pkt
}

pub fn build_dhcp_discover(xid: u32, mac: [u8; 6]) -> Vec<u8> {
    let mut pkt = bootp_header(xid, mac);
    pkt.extend_from_slice(&[53, 1, DHCP_DISCOVER]);
    pkt.extend_from_slice(&[55, 3, 1, 3, 6]); // param request: mask router dns
    pkt.push(255);
    pkt
}

/// REQUEST in SELECTING state: ciaddr stays 0, address in option 50.
pub fn build_dhcp_request(
    xid: u32,
    mac: [u8; 6],
    requested: [u8; 4],
    server: Option<[u8; 4]>,
) -> Vec<u8> {
    let mut pkt = bootp_header(xid, mac);
    pkt.extend_from_slice(&[53, 1, DHCP_REQUEST]);
    pkt.extend_from_slice(&[50, 4]);
    pkt.extend_from_slice(&requested);
    if let Some(s) = server {
        pkt.extend_from_slice(&[54, 4]);
        pkt.extend_from_slice(&s);
    }
    pkt.push(255);
    pkt
}

// ------------------------------------------------------------------ DNS

pub fn build_dns_query(id: u16, host: &str) -> Option<Vec<u8>> {
    let mut q = Vec::new();
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&0x0100u16.to_be_bytes()); // RD
    q.extend_from_slice(&1u16.to_be_bytes()); // qdcount
    q.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // ancount, nscount, arcount
    for label in host.split('.') {
        if label.len() > 63 || label.is_empty() {
            return None;
        }
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&1u16.to_be_bytes()); // A
    q.extend_from_slice(&1u16.to_be_bytes()); // IN
    Some(q)
}

/// First A record in a DNS response with matching id, if any.
pub fn parse_dns_a(payload: &[u8], expect_id: u16) -> Option<[u8; 4]> {
    if payload.len() < 12 {
        return None;
    }
    if u16::from_be_bytes([payload[0], payload[1]]) != expect_id {
        return None;
    }
    let qd = u16::from_be_bytes([payload[4], payload[5]]) as usize;
    let an = u16::from_be_bytes([payload[6], payload[7]]) as usize;
    let mut pos = 12usize;
    fn skip_name(payload: &[u8], p: &mut usize) -> Option<()> {
        loop {
            let l = *payload.get(*p)? as usize;
            if l == 0 {
                *p += 1;
                return Some(());
            }
            if l & 0xC0 == 0xC0 {
                if *p + 2 > payload.len() {
                    return None;
                }
                *p += 2;
                return Some(());
            }
            *p += 1 + l;
            if *p > payload.len() {
                return None;
            }
        }
    }
    for _ in 0..qd {
        skip_name(payload, &mut pos)?;
        pos += 4;
        if pos > payload.len() {
            return None;
        }
    }
    for _ in 0..an {
        skip_name(payload, &mut pos)?;
        if pos + 10 > payload.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([payload[pos], payload[pos + 1]]);
        let rdlen = u16::from_be_bytes([payload[pos + 8], payload[pos + 9]]) as usize;
        pos += 10;
        if rtype == 1 && rdlen == 4 {
            return payload.get(pos..pos + 4)?.try_into().ok();
        }
        pos += rdlen;
        if pos > payload.len() {
            return None;
        }
    }
    None
}
