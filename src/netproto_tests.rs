//! Host-side unit tests for the kernel's pure packet module
//! (`kernel/src/netproto.rs`, included here by path so the exact
//! shipping code is tested). Golden packets in
//! `src/golden_packets.rs` were captured from QEMU user networking
//! (`QEMU_NETDUMP=1` run of `cargo run -- test16`); see that file.
//! Run with `cargo test` in the repo root.

#[path = "../kernel/src/netproto.rs"]
mod netproto;

#[path = "../kernel/src/elfload.rs"]
mod elfload;

#[path = "../kernel/src/sha256.rs"]
mod sha256mod;

#[path = "../kernel/src/sysargs.rs"]
mod sysargs;

#[path = "../kernel/src/wav.rs"]
mod wavmod;

use crate::golden_packets as g;
use netproto::*;

const OUR_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const GW_MAC: [u8; 6] = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
const OUR_IP: [u8; 4] = [10, 0, 2, 15];
const GW_IP: [u8; 4] = [10, 0, 2, 2];

fn eth_of(frame: &[u8]) -> EthPacket<'_> {
    parse_eth(frame).expect("golden frame parses as Ethernet")
}

fn ip_of(frame: &[u8]) -> Ipv4Packet<'_> {
    parse_ipv4(eth_of(frame).payload).expect("golden frame parses as IPv4")
}

fn udp_of(frame: &[u8]) -> UdpPacket<'_> {
    parse_udp(ip_of(frame).payload).expect("golden frame parses as UDP")
}

#[test]
fn checksum_rfc1071_vector() {
    // RFC 1071 section 3 example: sum folds to 0xDDDF... complement 0x220D.
    assert_eq!(checksum(&[0x00, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7]), 0x220D);
    assert_eq!(checksum(&[]), 0xFFFF);
    assert_eq!(checksum(&[0xFF]), 0x00FF); // padded to 0xFF00, complement 0x00FF
}

#[test]
fn discover_fields_and_roundtrip() {
    let eth = eth_of(g::DISCOVER);
    assert_eq!(eth.dst, [0xFF; 6]);
    assert_eq!(eth.src, OUR_MAC);
    assert_eq!(eth.ethertype, ETH_IPV4);

    let ip = ip_of(g::DISCOVER);
    assert_eq!(ip.ihl, 20);
    assert_eq!(ip.total_len, 277);
    assert_eq!(ip.ttl, 64);
    assert_eq!(ip.proto, PROTO_UDP);
    assert_eq!(ip.src, [0, 0, 0, 0]);
    assert_eq!(ip.dst, [255, 255, 255, 255]);
    assert!(checksum_valid(&g::DISCOVER[14..34]), "IPv4 header checksum valid");

    let udp = udp_of(g::DISCOVER);
    assert_eq!((udp.sport, udp.dport), (68, 67));

    let dhcp = parse_dhcp(udp.payload).expect("DISCOVER parses as DHCP");
    assert_eq!(dhcp.op, 1);
    assert_eq!(dhcp.xid, 0x5749_4E52);
    assert!(dhcp.broadcast, "broadcast flag 0x8000 set");
    assert_eq!(dhcp.ciaddr, [0; 4]);
    assert_eq!(dhcp.chaddr, OUR_MAC);
    assert_eq!(dhcp.msg_type, DHCP_DISCOVER);
    assert_eq!(dhcp.mask, None);

    // Builders must reproduce the golden bytes exactly.
    let payload = build_dhcp_discover(dhcp.xid, OUR_MAC);
    assert_eq!(payload.as_slice(), udp.payload);
    let seg = build_udp(68, 67, &payload);
    assert_eq!(seg.as_slice(), ip.payload);
    let pkt = build_ipv4(ip.id, ip.src, ip.dst, PROTO_UDP, &seg);
    assert_eq!(pkt.as_slice(), eth.payload);
    let frame = build_eth([0xFF; 6], OUR_MAC, ETH_IPV4, &pkt);
    assert_eq!(frame.as_slice(), g::DISCOVER);
}

#[test]
fn offer_fields() {
    let eth = eth_of(g::OFFER);
    assert_eq!(eth.dst, [0xFF; 6]);
    assert_eq!(eth.src, GW_MAC);
    let ip = ip_of(g::OFFER);
    assert_eq!(ip.src, GW_IP);
    assert_eq!(ip.dst, [255, 255, 255, 255]);
    assert!(checksum_valid(&g::OFFER[14..34]));
    let udp = udp_of(g::OFFER);
    assert_eq!((udp.sport, udp.dport), (67, 68));
    let d = parse_dhcp(udp.payload).expect("OFFER parses");
    assert_eq!(d.op, 2);
    assert_eq!(d.msg_type, DHCP_OFFER);
    assert_eq!(d.xid, 0x5749_4E52);
    assert_eq!(d.yiaddr, OUR_IP);
    assert_eq!(d.mask, Some([255, 255, 255, 0]));
    assert_eq!(d.router, Some(GW_IP));
    assert_eq!(d.dns, Some([10, 0, 2, 3]));
    assert_eq!(d.server, Some(GW_IP));
    assert_eq!(d.chaddr, OUR_MAC);
}

#[test]
fn request_fields_and_roundtrip() {
    let ip = ip_of(g::REQUEST);
    assert_eq!(ip.src, [0, 0, 0, 0]);
    assert_eq!(ip.dst, [255, 255, 255, 255]);
    assert!(checksum_valid(&g::REQUEST[14..34]));
    let udp = udp_of(g::REQUEST);
    assert_eq!((udp.sport, udp.dport), (68, 67));
    let d = parse_dhcp(udp.payload).expect("REQUEST parses");
    assert_eq!(d.msg_type, DHCP_REQUEST);
    assert_eq!(d.ciaddr, [0; 4], "ciaddr must be 0 in SELECTING state");
    assert_eq!(d.requested, Some(OUR_IP));
    assert_eq!(d.server, Some(GW_IP));
    // Builder reproduces the golden DHCP payload byte-for-byte.
    let built = build_dhcp_request(d.xid, OUR_MAC, OUR_IP, Some(GW_IP));
    assert_eq!(built.as_slice(), udp.payload);
}

#[test]
fn ack_is_broadcast_by_slirp() {
    let ip = ip_of(g::ACK);
    // Slirp forces daddr to 255.255.255.255 before udp_output, so
    // OFFER and ACK are both broadcast at IP level (while yiaddr
    // inside carries our offered address).
    assert_eq!(ip.dst, [255, 255, 255, 255]);
    assert_eq!(ip.src, GW_IP);
    let d = parse_dhcp(udp_of(g::ACK).payload).expect("ACK parses");
    assert_eq!(d.msg_type, DHCP_ACK);
    assert_eq!(d.yiaddr, OUR_IP);
    assert_eq!(d.mask, Some([255, 255, 255, 0]));
    assert_eq!(d.router, Some(GW_IP));
    assert_eq!(d.dns, Some([10, 0, 2, 3]));
}

#[test]
fn icmp_echo_request_reply() {
    let req_ip = ip_of(g::ICMP_ECHO_REQ);
    assert_eq!(req_ip.proto, PROTO_ICMP);
    let req = parse_icmp(req_ip.payload).expect("echo request parses");
    assert_eq!(req.typ, 8);
    assert_eq!(req.code, 0);
    assert_eq!(req.id, 0x5749);
    assert_eq!(req.seq, 1);
    assert_eq!(req.payload, &[0u8; 32]);
    assert!(checksum_valid(req_ip.payload), "ICMP checksum valid");

    let rep_ip = ip_of(g::ICMP_ECHO_REP);
    let rep = parse_icmp(rep_ip.payload).expect("echo reply parses");
    assert_eq!(rep.typ, 0);
    assert_eq!((rep.id, rep.seq), (req.id, req.seq));
    assert!(checksum_valid(rep_ip.payload));

    // Builders reproduce both segments byte-for-byte.
    assert_eq!(build_icmp_echo(req.id, req.seq, req.payload).as_slice(), req_ip.payload);
    let reply = build_icmp_reply(req_ip.payload).expect("reply builds");
    assert_eq!(reply.as_slice(), rep_ip.payload);
}

#[test]
fn tcp_syn_and_synack() {
    let syn_ip = ip_of(g::TCP_SYN);
    let syn = parse_tcp(syn_ip.payload).expect("SYN parses");
    assert_eq!(syn.sport, 40000);
    assert_eq!(syn.dport, 8916);
    assert_eq!(syn.flags, FLAG_SYN);
    assert_eq!(syn.doff, 20);
    assert_eq!(syn.window, 65535);
    assert!(syn.payload.is_empty());
    assert_eq!(pseudo_checksum(syn_ip.src, syn_ip.dst, PROTO_TCP, syn_ip.payload), 0);

    let built = build_tcp(syn_ip.src, syn_ip.dst, syn.sport, syn.dport, syn.seq, syn.ack, syn.flags, syn.window, syn.payload);
    assert_eq!(built.as_slice(), syn_ip.payload);

    let sa_ip = ip_of(g::TCP_SYNACK);
    let sa = parse_tcp(sa_ip.payload).expect("SYN-ACK parses");
    assert_eq!(sa.sport, 8916);
    assert_eq!(sa.dport, 40000);
    assert_eq!(sa.flags, FLAG_SYN | FLAG_ACK);
    assert_eq!(sa.doff, 24, "SYN-ACK carries an MSS option");
    assert!(sa.payload.is_empty());
    assert_eq!(sa.ack, syn.seq + 1, "SYN-ACK acknowledges the SYN");
    assert_eq!(pseudo_checksum(sa_ip.src, sa_ip.dst, PROTO_TCP, sa_ip.payload), 0);
}

#[test]
fn http_get_and_response() {
    let syn = parse_tcp(ip_of(g::TCP_SYN).payload).unwrap();
    let sa = parse_tcp(ip_of(g::TCP_SYNACK).payload).unwrap();

    let get_ip = ip_of(g::HTTP_GET);
    let get = parse_tcp(get_ip.payload).expect("GET parses");
    assert_eq!(get.flags, FLAG_PSH | FLAG_ACK);
    assert_eq!(get.seq, syn.seq + 1);
    assert_eq!(get.ack, sa.seq + 1);
    assert!(get.payload.starts_with(b"GET / HTTP/1.0\r\n"));
    assert_eq!(pseudo_checksum(get_ip.src, get_ip.dst, PROTO_TCP, get_ip.payload), 0);
    let built = build_tcp(get_ip.src, get_ip.dst, get.sport, get.dport, get.seq, get.ack, get.flags, get.window, get.payload);
    assert_eq!(built.as_slice(), get_ip.payload);

    let resp_ip = ip_of(g::HTTP_RESP);
    let resp = parse_tcp(resp_ip.payload).expect("response parses");
    assert_eq!(resp.sport, 8916);
    assert_eq!(resp.flags & FLAG_PSH, FLAG_PSH);
    assert!(resp.payload.starts_with(b"HTTP/1.0 200 OK"));
    assert_eq!(pseudo_checksum(resp_ip.src, resp_ip.dst, PROTO_TCP, resp_ip.payload), 0);
}

#[test]
fn dns_query_and_response() {
    // Golden query/response captured from slirp's DNS proxy.
    let qu = udp_of(g::DNS_QUERY);
    assert_eq!((qu.sport, qu.dport), (5353, 53));
    let id = u16::from_be_bytes([qu.payload[0], qu.payload[1]]);
    assert_eq!(u16::from_be_bytes([qu.payload[2], qu.payload[3]]), 0x0100, "RD flag");
    assert_eq!(u16::from_be_bytes([qu.payload[4], qu.payload[5]]), 1, "qdcount");
    let built = build_dns_query(id, "example.com").expect("query builds");
    assert_eq!(built.as_slice(), qu.payload);

    let ru = udp_of(g::DNS_RESP);
    assert_eq!((ru.sport, ru.dport), (53, 5353));
    let ip = parse_dns_a(ru.payload, id).expect("response yields an A record");
    assert_ne!(ip, [0, 0, 0, 0]);
    assert_eq!(parse_dns_a(ru.payload, id ^ 1), None, "wrong id rejected");

    assert!(build_dns_query(1, "").is_none());
    assert!(build_dns_query(1, "a..b").is_none());
    let long_label = "a".repeat(64);
    assert!(build_dns_query(1, &long_label).is_none());
}

#[test]
fn malformed_and_truncated_rejected_without_panic() {
    let goldens: &[&[u8]] = &[
        g::DISCOVER, g::OFFER, g::REQUEST, g::ACK,
        g::ICMP_ECHO_REQ, g::ICMP_ECHO_REP,
        g::TCP_SYN, g::TCP_SYNACK, g::HTTP_GET, g::HTTP_RESP,
        g::DNS_QUERY, g::DNS_RESP,
    ];
    // Every prefix of every golden packet must parse without panicking.
    for gframe in goldens {
        for cut in 0..gframe.len() {
            let part = &gframe[..cut];
            if let Some(eth) = parse_eth(part) {
                if let Some(ip) = parse_ipv4(eth.payload) {
                    let _ = parse_tcp(ip.payload);
                    let _ = parse_udp(ip.payload);
                    let _ = parse_icmp(ip.payload);
                    if let Some(udp) = parse_udp(ip.payload) {
                        let _ = parse_dhcp(udp.payload);
                        let _ = parse_dns_a(udp.payload, 0x1234);
                    }
                }
            }
        }
    }

    // Empty inputs are rejected everywhere.
    assert!(parse_eth(&[]).is_none());
    assert!(parse_ipv4(&[]).is_none());
    assert!(parse_tcp(&[]).is_none());
    assert!(parse_udp(&[]).is_none());
    assert!(parse_icmp(&[]).is_none());
    assert!(parse_dhcp(&[]).is_none());
    assert!(parse_dns_a(&[], 1).is_none());
    assert!(parse_arp(&[]).is_none());

    // Corrupted IPv4 header fields.
    let mut bad = g::TCP_SYN.to_vec();
    bad[14] = 0x44; // IHL 16 < 20
    assert!(parse_ipv4(&bad[14..]).is_none());
    bad[14] = 0x4F; // IHL 60 > packet
    assert!(parse_ipv4(&bad[14..]).is_none());
    bad[14] = 0x65; // version 6
    assert!(parse_ipv4(&bad[14..]).is_none());
    let mut bad2 = g::TCP_SYN.to_vec();
    bad2[16] = 0xFF; // total length 0xFF14 > packet
    bad2[17] = 0x14;
    assert!(parse_ipv4(&bad2[14..]).is_none());
    let mut bad3 = g::TCP_SYN.to_vec();
    bad3[16] = 0x00; // total length 20 < ihl... equals ihl: payload empty but TCP parse then fails
    bad3[17] = 10;
    assert!(parse_ipv4(&bad3[14..]).is_none());

    // Corrupted TCP data-offset nibble.
    let syn_ip = ip_of(g::TCP_SYN);
    let mut seg = syn_ip.payload.to_vec();
    seg[12] = 0x40; // doff 16 < 20
    assert!(parse_tcp(&seg).is_none());
    seg[12] = 0xF0; // doff 60 > segment
    assert!(parse_tcp(&seg).is_none());

    // Corrupted UDP length.
    let udp_seg = udp_of(g::DISCOVER);
    let mut useg = Vec::new();
    useg.extend_from_slice(&g::DISCOVER[14 + 20..14 + 20 + 8]);
    useg.extend_from_slice(udp_seg.payload);
    useg[4] = 0xFF;
    useg[5] = 0xFF;
    assert!(parse_udp(&useg).is_none());
    useg[4] = 0;
    useg[5] = 4; // ulen < header
    assert!(parse_udp(&useg).is_none());

    // DHCP: bad cookie and overrunning option.
    let dhcp_payload = udp_of(g::DISCOVER).payload;
    let mut bad_dhcp = dhcp_payload.to_vec();
    bad_dhcp[236] = 0;
    assert!(parse_dhcp(&bad_dhcp).is_none());
    let mut bad_dhcp2 = dhcp_payload.to_vec();
    bad_dhcp2[240] = 53;
    bad_dhcp2[241] = 200; // option length overruns the packet
    assert!(parse_dhcp(&bad_dhcp2).is_none());

    // DNS: every truncation of a valid response is rejected (or, once
    // the full answer is present, accepted) - never a panic, and a
    // truncated-before-answer prefix must not yield an address.
    let mut r = Vec::new();
    r.extend_from_slice(&0x1234u16.to_be_bytes());
    r.extend_from_slice(&0x8180u16.to_be_bytes());
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&[0, 0, 0, 0]);
    r.extend_from_slice(&[7, b'e', b'x', b'a', b'm', b'p', b'l', b'e', 3, b'c', b'o', b'm', 0, 0, 1, 0, 1]);
    let answer_start = r.len();
    r.extend_from_slice(&[0xC0, 0x0C]);
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&60u32.to_be_bytes());
    r.extend_from_slice(&4u16.to_be_bytes());
    r.extend_from_slice(&[93, 184, 216, 34]);
    for cut in 0..answer_start {
        assert_eq!(parse_dns_a(&r[..cut], 0x1234), None, "cut {cut} must not yield an address");
    }
    for cut in answer_start..r.len() {
        let _ = parse_dns_a(&r[..cut], 0x1234); // must not panic
    }
    assert_eq!(parse_dns_a(&r, 0x1234), Some([93, 184, 216, 34]));
}

// ---- Stage 16.5 item 2: ELF loader validation (malformed inputs) ----

fn make_elf(
    entry: u64,
    phentsize: u16,
    phoff: u64,
    segs: &[(u32, u64, u64, u64, u64)],
    total: usize,
) -> Vec<u8> {
    let mut b = vec![0u8; total.max(64)];
    b[0..4].copy_from_slice(b"\x7fELF");
    b[4] = 2;
    b[5] = 1;
    b[6] = 1;
    b[18..20].copy_from_slice(&62u16.to_le_bytes());
    b[24..32].copy_from_slice(&entry.to_le_bytes());
    b[32..40].copy_from_slice(&phoff.to_le_bytes());
    b[52..54].copy_from_slice(&56u16.to_le_bytes());
    b[54..56].copy_from_slice(&phentsize.to_le_bytes());
    b[56..58].copy_from_slice(&(segs.len() as u16).to_le_bytes());
    for (i, s) in segs.iter().enumerate() {
        let ph = (phoff as usize) + i * (phentsize as usize).max(56);
        if ph + 56 <= b.len() {
            b[ph..ph + 4].copy_from_slice(&s.0.to_le_bytes());
            b[ph + 8..ph + 16].copy_from_slice(&s.1.to_le_bytes());
            b[ph + 16..ph + 24].copy_from_slice(&s.2.to_le_bytes());
            b[ph + 32..ph + 40].copy_from_slice(&s.3.to_le_bytes());
            b[ph + 40..ph + 48].copy_from_slice(&s.4.to_le_bytes());
        }
    }
    b
}

#[test]
fn elf_valid_minimal_parses() {
    let b = make_elf(0x4000_0000, 56, 64, &[(1, 0x1000, 0x4000_0000, 0x100, 0x100)], 0x1100);
    let info = elfload::parse_elf(&b).expect("valid ELF parses");
    assert_eq!(info.entry, 0x4000_0000);
    assert_eq!(info.segments.len(), 1);
    assert_eq!(info.segments[0].memsz, 0x100);
}

#[test]
fn elf_rejects_overflow_and_huge_memsz() {
    let b = make_elf(
        0x4000_0000,
        56,
        64,
        &[(1, 0x1000, 0xFFFF_FFFF_FFFF_F000, 0x10, 0x2000)],
        0x1100,
    );
    assert!(elfload::parse_elf(&b).is_err(), "overflowing vaddr must be rejected");
    let b = make_elf(
        0x4000_0000,
        56,
        64,
        &[(1, 0x1000, 0x4000_0000, 0x10, u64::MAX)],
        0x1100,
    );
    assert!(elfload::parse_elf(&b).is_err(), "huge memsz must be rejected");
    let b = make_elf(0x4000_0000, 56, 64, &[(1, 0x1000, 0x5FFF_F000, 0x10, 0x2000)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "segment past USER_END must be rejected");
}

#[test]
fn elf_rejects_truncated_and_bad_fields() {
    assert!(elfload::parse_elf(&[0x7f, b'E']).is_err());
    let b = make_elf(0x4000_0000, 56, 0xFFF0, &[(1, 0, 0x4000_0000, 0, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "truncated phdrs");
    let b = make_elf(0x4000_0000, 32, 64, &[(1, 0x1000, 0x4000_0000, 0x10, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "phentsize < 56");
    let b = make_elf(0x1000, 56, 64, &[(1, 0x1000, 0x4000_0000, 0x10, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "entry outside user range");
    let b = make_elf(0x4000_0000, 56, 64, &[(1, 0x1000, 0x4000_0000, 0x200, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "filesz > memsz");
    let b = make_elf(0x4000_0000, 56, 64, &[(1, 0x9000, 0x4000_0000, 0x100, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "segment past EOF");
    let b = make_elf(0x4000_0000, 56, 64, &[(1, u64::MAX - 8, 0x4000_0000, 0x100, 0x100)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "offset overflow");
    let mut big = make_elf(0x4000_0000, 56, 64, &[(1, 0x1000, 0x4000_0000, 0x10, 0x100)], 0x1100);
    big.resize(elfload::MAX_ELF_SIZE + 1, 0);
    assert!(elfload::parse_elf(&big).is_err(), "> 4 MiB file");
    let b = make_elf(0x4000_0000, 56, 64, &[(0, 0, 0, 0, 0)], 0x1100);
    assert!(elfload::parse_elf(&b).is_err(), "no PT_LOAD");
}

// ---- Stage 16.5 item 8: PBKDF2-HMAC-SHA256 known vectors ----

fn hex32(b: &[u8; 32]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn hmac_sha256_rfc4231_case1() {
    let key = [0x0bu8; 20];
    assert_eq!(
        hex32(&sha256mod::hmac_sha256(&key, b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
}

#[test]
fn pbkdf2_hmac_sha256_vectors() {
    // Widely published PBKDF2-HMAC-SHA256 vectors ("password"/"salt", dkLen=32).
    assert_eq!(
        hex32(&sha256mod::pbkdf2_hmac_sha256(b"password", b"salt", 1)),
        "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
    );
    assert_eq!(
        hex32(&sha256mod::pbkdf2_hmac_sha256(b"password", b"salt", 2)),
        "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
    );
    assert_eq!(
        hex32(&sha256mod::pbkdf2_hmac_sha256(b"password", b"salt", 4096)),
        "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
    );
    // rounds=0 behaves as 1 (no panic, no infinite loop).
    assert_eq!(
        sha256mod::pbkdf2_hmac_sha256(b"password", b"salt", 0),
        sha256mod::pbkdf2_hmac_sha256(b"password", b"salt", 1)
    );
}

// ---- Stage 17: syscall argument validation ----

#[test]
fn sysargs_range_checks() {
    let ranges = [(0x4000_0000u64, 0x4000_2000u64), (0x5000_0000, 0x5000_4000)];
    // inside, exact edges
    assert!(sysargs::range_ok(&ranges, 0x4000_0000, 16, sysargs::MAX_IO));
    assert!(sysargs::range_ok(&ranges, 0x4000_1FF0, 16, sysargs::MAX_IO));
    // crossing a range end, gap, before, after
    assert!(!sysargs::range_ok(&ranges, 0x4000_1FF0, 0x20, sysargs::MAX_IO));
    assert!(!sysargs::range_ok(&ranges, 0x4000_3000, 16, sysargs::MAX_IO));
    assert!(!sysargs::range_ok(&ranges, 0x3FFF_FFF0, 0x20, sysargs::MAX_IO));
    assert!(!sysargs::range_ok(&ranges, 0x5000_3FF0, 0x20, sysargs::MAX_IO));
    // overflow must be rejected, not wrapped
    assert!(!sysargs::range_ok(&ranges, u64::MAX - 8, 16, sysargs::MAX_IO));
    // cap enforced independently of the ranges
    assert!(!sysargs::range_ok(&ranges, 0x4000_0000, sysargs::MAX_IO + 1, sysargs::MAX_IO));
    // empty range list / zero length at a valid address
    assert!(!sysargs::range_ok(&[], 0x4000_0000, 1, sysargs::MAX_IO));
    assert!(sysargs::range_ok(&ranges, 0x4000_0000, 0, sysargs::MAX_IO));
}

#[test]
fn sysargs_path_rules() {
    assert!(sysargs::path_ok(b"/apps/hello.elf"));
    assert!(sysargs::path_ok(b"/"));
    assert!(!sysargs::path_ok(b""));
    assert!(!sysargs::path_ok(b"relative/path"));
    assert!(!sysargs::path_ok(b"/a/../b")); // traversal
    assert!(!sysargs::path_ok(b"/a\0b")); // embedded NUL
    let long = vec![b'/'; sysargs::MAX_STR as usize + 1];
    assert!(!sysargs::path_ok(&long));
    // exactly MAX_STR bytes is allowed, one more is not
    let mut max_len: Vec<u8> = vec![b'/'];
    max_len.extend(std::iter::repeat(b'a').take(sysargs::MAX_STR as usize - 1));
    assert!(sysargs::path_ok(&max_len));
}

#[test]
fn sysargs_surface_and_mmap() {
    assert!(sysargs::surface_dims_ok(1, 1));
    assert!(sysargs::surface_dims_ok(512, 512));
    assert!(!sysargs::surface_dims_ok(0, 10));
    assert!(!sysargs::surface_dims_ok(513, 10));
    assert!(!sysargs::surface_dims_ok(512, 513));
    assert!(!sysargs::surface_dims_ok(1000, 1000));
    assert_eq!(sysargs::blit_len(10, 10), Some(400));
    // zero width = empty no-op copy (0 bytes), huge dims rejected.
    assert_eq!(sysargs::blit_len(0, 10), Some(0));
    assert_eq!(sysargs::blit_len(u32::MAX, u32::MAX), None);
    assert_eq!(sysargs::mmap_len_ok(0, 0), None);
    assert_eq!(sysargs::mmap_len_ok(1, 0), Some(0x1000));
    assert_eq!(sysargs::mmap_len_ok(0x1000, 0), Some(0x1000));
    assert_eq!(sysargs::mmap_len_ok(sysargs::MAX_MMAP + 1, 0), None);
    // total cap
    assert_eq!(sysargs::mmap_len_ok(0x1000, sysargs::MAX_HEAP - 0x1000), Some(0x1000));
    assert_eq!(sysargs::mmap_len_ok(0x1000, sysargs::MAX_HEAP), None);
}

// ---- Stage 17: relocation planning (malformed PT_DYNAMIC) ----

/// ELF64 with two PT_LOAD segments - RX at 0x40000000 (file 0x1000) and
/// RW at 0x40001000 (file 0x2000) - plus PT_DYNAMIC at 0x40001100
/// (file 0x2100) and a RELA table at 0x40001200 (file 0x2200).
fn make_dyn_elf(rela_va: u64, relasz: u64, relaent: u64, relocs: &[(u64, u64, u64)], dt_rel: bool) -> Vec<u8> {
    let mut b = vec![0u8; 0x2400];
    b[0..4].copy_from_slice(b"\x7fELF");
    b[4] = 2;
    b[5] = 1;
    b[6] = 1;
    b[18..20].copy_from_slice(&62u16.to_le_bytes());
    b[24..32].copy_from_slice(&0x40000000u64.to_le_bytes());
    b[32..40].copy_from_slice(&64u64.to_le_bytes());
    b[52..54].copy_from_slice(&56u16.to_le_bytes());
    b[54..56].copy_from_slice(&56u16.to_le_bytes());
    b[56..58].copy_from_slice(&3u16.to_le_bytes()); // 3 phdrs
    let mut phdr = |i: usize, p_type: u32, flags: u32, off: u64, va: u64, filesz: u64, memsz: u64| {
        let ph = 64 + i * 56;
        b[ph..ph + 4].copy_from_slice(&p_type.to_le_bytes());
        b[ph + 4..ph + 8].copy_from_slice(&flags.to_le_bytes());
        b[ph + 8..ph + 16].copy_from_slice(&off.to_le_bytes());
        b[ph + 16..ph + 24].copy_from_slice(&va.to_le_bytes());
        b[ph + 32..ph + 40].copy_from_slice(&filesz.to_le_bytes());
        b[ph + 40..ph + 48].copy_from_slice(&memsz.to_le_bytes());
    };
    phdr(0, 1, 5, 0x1000, 0x40000000, 0x100, 0x100); // RX
    phdr(1, 1, 6, 0x2000, 0x40001000, 0x400, 0x1000); // RW (file part 0x400)
    phdr(2, 2, 6, 0x2100, 0x40001100, 0x200, 0x200); // PT_DYNAMIC
    // dynamic entries at file 0x2100
    let mut dyn_entries: Vec<(u64, u64)> = vec![(7, rela_va), (8, relasz), (9, relaent)];
    if dt_rel {
        dyn_entries.push((17, 0x40001200)); // DT_REL
    }
    dyn_entries.push((0, 0));
    let mut o = 0x2100usize;
    for (t, v) in dyn_entries {
        b[o..o + 8].copy_from_slice(&t.to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&v.to_le_bytes());
        o += 16;
    }
    // RELA entries at file 0x2200
    let mut o = 0x2200usize;
    for (off, info, addend) in relocs {
        b[o..o + 8].copy_from_slice(&off.to_le_bytes());
        b[o + 8..o + 16].copy_from_slice(&info.to_le_bytes());
        b[o + 16..o + 24].copy_from_slice(&addend.to_le_bytes());
        o += 24;
    }
    b
}

#[test]
fn reloc_valid_plan() {
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x40001010, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).expect("parses");
    let plan = elfload::plan_relocations(&b, &info).expect("valid plan");
    assert_eq!(plan, vec![(0x40001010u64, 0x40000050u64)]);
    // no dynamic table at all -> empty plan
    let plain = make_elf(0x4000_0000, 56, 64, &[(1, 0x1000, 0x4000_0000, 0x100, 0x100)], 0x1100);
    let info = elfload::parse_elf(&plain).expect("parses");
    assert!(elfload::plan_relocations(&plain, &info).unwrap().is_empty());
}

#[test]
fn reloc_rejects_bad_targets_and_addends() {
    // Target in the RX (non-writable) segment.
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x40000010, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::TargetOutside));
    // Target outside every segment.
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x41000000, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::TargetOutside));
    // Target overflows u64.
    let b = make_dyn_elf(0x40001200, 24, 24, &[(u64::MAX - 4, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::TargetOutside));
    // Addend overflowing / pointing outside the image.
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x40001010, 8, u64::MAX - 8)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::AddendOverflow));
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x40001010, 8, 0xFFFF_8000_0000_0000)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::AddendOverflow));
}

#[test]
fn reloc_rejects_bad_tables_and_types() {
    // RELA table VA outside the image.
    let b = make_dyn_elf(0x70000000, 24, 24, &[], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::BadTable));
    // Size not a multiple of the entry size.
    let b = make_dyn_elf(0x40001200, 25, 24, &[(0x40001010, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::BadTable));
    // Wrong entry size.
    let b = make_dyn_elf(0x40001200, 24, 16, &[(0x40001010, 8, 0x40000050)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::BadTable));
    // Huge count.
    let b = make_dyn_elf(0x40001200, 24 * (elfload::MAX_RELOCS as u64 + 1), 24, &[], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::TooMany));
    // Unsupported relocation type (R_X86_64_GLOB_DAT = 6).
    let b = make_dyn_elf(0x40001200, 24, 24, &[(0x40001010, 6, 0)], false);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::UnsupportedType(6)));
    // DT_REL table (no addend) is unsupported.
    let b = make_dyn_elf(0x40001200, 0, 24, &[], true);
    let info = elfload::parse_elf(&b).unwrap();
    assert_eq!(elfload::plan_relocations(&b, &info), Err(elfload::RelocError::UnsupportedType(17)));
    // Truncated table: the file ends where the RELA entry starts.
    // Either layer must reject it (the segment check may fire first).
    let mut b = make_dyn_elf(0x40001200, 24, 24, &[(0x40001010, 8, 0x40000050)], false);
    b.truncate(0x2200);
    match elfload::parse_elf(&b) {
        Err(_) => {}
        Ok(info) => assert_eq!(
            elfload::plan_relocations(&b, &info),
            Err(elfload::RelocError::BadTable)
        ),
    }
}


// ---- Stage 18: WAV decoder against hostile files ----

fn make_wav(format: u16, channels: u16, rate: u32, bits: u16, data: &[u8], declared: Option<u32>) -> Vec<u8> {
    let dlen = declared.unwrap_or(data.len() as u32);
    let mut b: Vec<u8> = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36u32.wrapping_add(dlen)).to_le_bytes());
    b.extend_from_slice(b"WAVE");
    b.extend_from_slice(b"fmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&format.to_le_bytes());
    b.extend_from_slice(&channels.to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    let ba = channels * bits / 8;
    b.extend_from_slice(&rate.wrapping_mul(ba as u32).to_le_bytes());
    b.extend_from_slice(&ba.to_le_bytes());
    b.extend_from_slice(&bits.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&dlen.to_le_bytes());
    b.extend_from_slice(data);
    b
}

#[test]
fn wav_rejects_hostile_headers() {
    use wavmod::wav_to_pcm48;
    assert!(wav_to_pcm48(&[]).is_err(), "empty");
    assert!(wav_to_pcm48(b"RIFF").is_err(), "short");
    assert!(wav_to_pcm48(b"XXXX....WAVE").is_err(), "bad magic");
    assert!(wav_to_pcm48(&make_wav(3, 2, 48000, 16, &[0; 16], None)).is_err(), "float format");
    assert!(wav_to_pcm48(&make_wav(1, 0, 48000, 16, &[0; 16], None)).is_err(), "0 channels");
    assert!(wav_to_pcm48(&make_wav(1, 3, 48000, 16, &[0; 16], None)).is_err(), "3 channels");
    assert!(wav_to_pcm48(&make_wav(1, 2, 48000, 12, &[0; 16], None)).is_err(), "12-bit");
    assert!(wav_to_pcm48(&make_wav(1, 2, 0, 16, &[0; 16], None)).is_err(), "rate 0");
    assert!(wav_to_pcm48(&make_wav(1, 2, 7000, 16, &[0; 16], None)).is_err(), "rate too low");
    assert!(wav_to_pcm48(&make_wav(1, 2, 100000, 16, &[0; 16], None)).is_err(), "rate too high");
    assert!(wav_to_pcm48(&make_wav(1, 2, 48000, 16, &[0; 3], None)).is_err(), "less than one frame");
    // no data chunk at all
    let mut no_data = make_wav(1, 2, 48000, 16, &[], None);
    no_data.truncate(36);
    assert!(wav_to_pcm48(&no_data).is_err(), "missing data");
    // a declared data size far beyond EOF is clamped (streaming writer)
    assert!(wav_to_pcm48(&make_wav(1, 1, 8000, 16, &[0; 64], Some(1_000_000))).is_ok());
    // > 8 MiB of PCM is rejected
    let big = vec![0u8; 8 * 1024 * 1024 + 2];
    assert!(wav_to_pcm48(&make_wav(1, 2, 48000, 16, &big, None)).is_err(), "data cap");
    // a non-data chunk whose size overflows the file is rejected
    // Rename the data chunk (id at 36..40) and give it a huge size:
    // a non-data chunk whose size overflows the file must be rejected.
    let mut b = make_wav(1, 2, 48000, 16, &[0; 16], None);
    b[36..40].copy_from_slice(b"junk");
    b[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(wav_to_pcm48(&b).is_err(), "chunk size overflow");
    // a truncated fmt chunk
    let mut t = make_wav(1, 2, 48000, 16, &[0; 16], None);
    t[19] = 4; // fmt size 4
    assert!(wav_to_pcm48(&t).is_err(), "short fmt");
}

#[test]
fn wav_accepts_valid_and_resamples() {
    use wavmod::wav_to_pcm48;
    // 16-bit stereo 48k: 100 frames -> 200 i16 (unchanged)
    let pcm = wav_to_pcm48(&make_wav(1, 2, 48000, 16, &vec![0u8; 400], None)).expect("48k stereo");
    assert_eq!(pcm.len(), 200);
    // 8-bit mono 8k: 80 frames -> 6x resample -> 80*6 stereo frames
    let pcm = wav_to_pcm48(&make_wav(1, 1, 8000, 8, &vec![0x80u8; 80], None)).expect("8k mono u8");
    assert_eq!(pcm.len(), 80 * 6 * 2);
    // odd rate 11025 stereo 16-bit: exactly one second of output
    let pcm = wav_to_pcm48(&make_wav(1, 2, 11025, 16, &vec![0u8; 11025 * 4], None)).expect("11k");
    assert_eq!(pcm.len(), 48000 * 2);
    // 8-bit is unsigned (0x80 = silence) and 16-bit signed is preserved
    let pcm = wav_to_pcm48(&make_wav(1, 1, 48000, 8, &[0x00, 0x80, 0xFF], None)).expect("u8");
    assert_eq!(pcm[0], -32768);
    assert_eq!(pcm[2], 0);
    assert_eq!(pcm[4], 32512); // (0xFF - 128) << 8

    // A 660 Hz triangle at 8 kHz survives the 6x resample at ~666 Hz
    // (period is 8000/660 = 12 samples): count sign crossings.
    let rate = 8000u32;
    let period = (rate / 660) as i32;
    let half = period / 2;
    let mut mono: Vec<u8> = Vec::new();
    for n in 0..rate as i32 {
        let phase = n % period;
        let tri = if phase < half { phase } else { period - phase };
        let v = (((tri * 2) - half) * 12000 / half) as i16;
        mono.extend_from_slice(&v.to_le_bytes());
    }
    let pcm = wav_to_pcm48(&make_wav(1, 1, rate, 16, &mono, None)).expect("660 tone");
    let mut crossings = 0usize;
    for k in 1..pcm.len() / 2 {
        if (pcm[(k - 1) * 2] < 0) != (pcm[k * 2] < 0) {
            crossings += 1;
        }
    }
    let f = crossings as f32 / 2.0 / (pcm.len() as f32 / 2.0 / 48000.0);
    assert!((f - 666.0).abs() < 30.0, "resampled tone {f} Hz should be ~666");
}
