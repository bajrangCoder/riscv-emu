//! virtio network device, plus a tiny virtual LAN to plug it into.
//!
//! By default the guest's cable goes to a [`Gateway`] living inside the
//! emulator, laid out like QEMU's user networking (guest 10.0.2.15, gateway
//! 10.0.2.2). It answers ARP, DHCP, ping, and serves one page over HTTP, so
//! networking can be exercised with no host privileges and in a browser tab.
//! With the gateway unplugged, raw Ethernet frames go to and from the host.

use super::virtio::{Chain, Device, Ram};
use std::collections::VecDeque;

const F_MAC: u64 = 1 << 5;
const F_STATUS: u64 = 1 << 16;
/// struct virtio_net_hdr_v1: all zero except num_buffers.
const HEADER: usize = 12;
const RX: usize = 0;
const MAX_QUEUED: usize = 256;
pub const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

pub struct Net {
    /// `None` hands frames to the host through `outgoing` / `receive`.
    pub gateway: Option<Gateway>,
    incoming: VecDeque<Vec<u8>>,
    pub outgoing: VecDeque<Vec<u8>>,
}

impl Default for Net {
    fn default() -> Self {
        Net { gateway: Some(Gateway), incoming: VecDeque::new(), outgoing: VecDeque::new() }
    }
}

impl Net {
    /// Queue a frame for the guest. Dropped when the guest isn't keeping up.
    pub fn receive(&mut self, frame: Vec<u8>) {
        if self.incoming.len() < MAX_QUEUED {
            self.incoming.push_back(frame);
        }
    }

    fn transmit(&mut self, frame: Vec<u8>) {
        match &self.gateway {
            Some(g) => {
                for reply in g.handle(&frame) {
                    self.receive(reply);
                }
            }
            None if self.outgoing.len() < MAX_QUEUED => self.outgoing.push_back(frame),
            None => {}
        }
    }
}

impl Device for Net {
    const ID: u32 = 1;
    const QUEUES: usize = 2; // receive, transmit

    fn features(&self) -> u64 {
        F_MAC | F_STATUS
    }

    fn config(&self) -> Vec<u8> {
        let mut c = GUEST_MAC.to_vec();
        c.extend([1, 0]); // status: link up
        c
    }

    fn ready(&self, queue: usize) -> bool {
        queue != RX || !self.incoming.is_empty()
    }

    fn serve(&mut self, queue: usize, chain: &Chain, ram: &mut Ram) -> u32 {
        if queue == RX {
            let Some(frame) = self.incoming.pop_front() else { return 0 };
            let mut packet = vec![0u8; HEADER];
            packet[10] = 1; // num_buffers
            packet.extend(frame);
            if packet.len() > chain.writable_len() {
                return 0; // doesn't fit: dropped, as a real NIC would
            }
            return chain.write_all(ram, &packet);
        }
        if let Some(mut packet) = chain.read_all(ram).filter(|p| p.len() > HEADER) {
            self.transmit(packet.split_off(HEADER));
        }
        0
    }
}

// ---- the virtual gateway --------------------------------------------------------------

const GATEWAY_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
const GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
const GUEST_IP: [u8; 4] = [10, 0, 2, 15];

const ICMP: u8 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;

const PAGE: &str = "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n\
Hello from the riscv-emu gateway.\n\
This page was served by the emulator itself, over an emulated network card.\n";

/// The other end of the cable. Stateless: every reply is computed from the
/// frame that caused it.
pub struct Gateway;

fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}
fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

/// The Internet checksum over `parts`; all but the last must have even length.
fn checksum(parts: &[&[u8]]) -> u16 {
    let mut sum = 0u32;
    for pair in parts.iter().flat_map(|p| p.chunks(2)) {
        sum += (pair[0] as u32) << 8 | *pair.get(1).unwrap_or(&0) as u32;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

fn ethernet(to: &[u8], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    [to, &GATEWAY_MAC, &ethertype.to_be_bytes(), payload].concat()
}

fn ipv4(to_mac: &[u8], to: [u8; 4], protocol: u8, payload: &[u8]) -> Vec<u8> {
    let mut h = vec![0x45, 0];
    h.extend((20 + payload.len() as u16).to_be_bytes());
    h.extend([0, 0, 0x40, 0, 64, protocol, 0, 0]); // id, don't fragment, ttl, checksum
    h.extend(GATEWAY_IP);
    h.extend(to);
    let sum = checksum(&[&h]);
    h[10..12].copy_from_slice(&sum.to_be_bytes());
    ethernet(to_mac, 0x0800, &[&h, payload].concat())
}

impl Gateway {
    /// Frames sent back in response to one frame from the guest.
    pub fn handle(&self, frame: &[u8]) -> Vec<Vec<u8>> {
        self.reply(frame).unwrap_or_default()
    }

    fn reply(&self, frame: &[u8]) -> Option<Vec<Vec<u8>>> {
        let mac = frame.get(6..12)?;
        let body = frame.get(14..)?;
        match be16(frame, 12) {
            0x0806 => Some(vec![self.arp(mac, body)?]),
            0x0800 => {
                let header = (*body.first()? & 0xf) as usize * 4;
                if header < 20 || body.len() < header {
                    return None;
                }
                let total = be16(body, 2) as usize; // Ethernet pads short frames
                let payload = body.get(header..total)?;
                let from: [u8; 4] = body[12..16].try_into().unwrap();
                let to = &body[16..20];
                match body[9] {
                    UDP if payload.len() >= 8 && be16(payload, 2) == 67 => Some(vec![self.dhcp(&payload[8..])?]),
                    ICMP if to == GATEWAY_IP && *payload.first()? == 8 => {
                        let mut echo = payload.to_vec();
                        echo[0] = 0; // echo reply
                        echo.get_mut(2..4)?.fill(0);
                        let sum = checksum(&[&echo]);
                        echo[2..4].copy_from_slice(&sum.to_be_bytes());
                        Some(vec![ipv4(mac, from, ICMP, &echo)])
                    }
                    TCP if to == GATEWAY_IP && payload.len() >= 20 => Some(self.tcp(mac, from, payload)),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn arp(&self, mac: &[u8], p: &[u8]) -> Option<Vec<u8>> {
        if p.len() < 28 || be16(p, 6) != 1 || p[24..28] != GATEWAY_IP {
            return None; // not a request for us
        }
        let reply = [&p[..6], &[0, 2], &GATEWAY_MAC, &GATEWAY_IP, &p[8..18]].concat();
        Some(ethernet(mac, 0x0806, &reply))
    }

    fn dhcp(&self, p: &[u8]) -> Option<Vec<u8>> {
        // Fixed BOOTP part (236 bytes), magic cookie, then options.
        let mut options = p.get(240..)?;
        let mut kind = 0;
        while let [code, rest @ ..] = options {
            match code {
                255 => break,
                0 => options = rest,
                _ => {
                    let len = *rest.first()? as usize;
                    if *code == 53 {
                        kind = *rest.get(1)?;
                    }
                    options = rest.get(1 + len..)?;
                }
            }
        }
        let reply_kind = match kind {
            1 => 2, // DISCOVER -> OFFER
            3 => 5, // REQUEST -> ACK
            _ => return None,
        };
        let mut r = vec![0u8; 236];
        r[..4].copy_from_slice(&[2, 1, 6, 0]); // reply, Ethernet
        r[4..8].copy_from_slice(&p[4..8]); // transaction id
        r[16..20].copy_from_slice(&GUEST_IP); // yiaddr
        r[20..24].copy_from_slice(&GATEWAY_IP); // siaddr
        r[28..44].copy_from_slice(&p[28..44]); // client hardware address
        r.extend([99, 130, 83, 99, 53, 1, reply_kind]);
        for (code, value) in [(54, GATEWAY_IP), (51, [0, 1, 0x51, 0x80]), (1, [255, 255, 255, 0]), (3, GATEWAY_IP)] {
            r.extend([code, 4]); // server id, lease (1 day), netmask, router
            r.extend(value);
        }
        r.push(255);

        let mut udp = [67u16, 68, 8 + r.len() as u16, 0].iter().flat_map(|v| v.to_be_bytes()).collect::<Vec<_>>();
        udp.extend(r); // checksum 0 = not used
        Some(ipv4(&[0xff; 6], [255; 4], UDP, &udp))
    }

    /// Just enough TCP to serve [`PAGE`] on port 80.
    fn tcp(&self, mac: &[u8], from: [u8; 4], p: &[u8]) -> Vec<Vec<u8>> {
        const FIN: u8 = 1;
        const SYN: u8 = 2;
        const RST: u8 = 4;
        const PSH: u8 = 8;
        const ACK: u8 = 16;
        const ISN: u32 = 1000;

        let (seq, ack, flags) = (be32(p, 4), be32(p, 8), p[13]);
        let header = (p[12] >> 4) as usize * 4;
        let data = p.len().saturating_sub(header) as u32;
        let segment = |seq: u32, ack: u32, flags: u8, data: &[u8]| {
            let mut t = [&p[2..4], &p[0..2], &seq.to_be_bytes(), &ack.to_be_bytes()].concat();
            t.extend([5 << 4, flags, 0xff, 0xff, 0, 0, 0, 0]); // window 65535
            t.extend(data);
            let pseudo = [&GATEWAY_IP[..], &from, &[0, TCP], &(t.len() as u16).to_be_bytes()].concat();
            let sum = checksum(&[&pseudo, &t]);
            t[16..18].copy_from_slice(&sum.to_be_bytes());
            ipv4(mac, from, TCP, &t)
        };

        if flags & RST != 0 {
            return vec![];
        }
        if be16(p, 2) != 80 {
            return vec![segment(ack, seq.wrapping_add((flags & SYN != 0) as u32 + data), RST | ACK, &[])];
        }
        if flags & SYN != 0 {
            return vec![segment(ISN, seq.wrapping_add(1), SYN | ACK, &[])];
        }
        if data > 0 {
            // Whatever was asked, answer with the page and close.
            return vec![segment(ack, seq.wrapping_add(data), PSH | FIN | ACK, PAGE.as_bytes())];
        }
        if flags & FIN != 0 {
            return vec![segment(ack, seq.wrapping_add(1), ACK, &[])];
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use crate::bus::CodePages;
    use super::super::virtio::{testing::*, Virtio};
    use super::*;

    fn arp_request() -> Vec<u8> {
        let mut f = [&[0xff; 6][..], &GUEST_MAC, &[8, 6, 0, 1, 8, 0, 6, 4, 0, 1]].concat();
        f.extend(GUEST_MAC);
        f.extend(GUEST_IP);
        f.extend([0; 6]);
        f.extend(GATEWAY_IP);
        f
    }

    /// An IPv4 frame from the guest to the gateway.
    fn from_guest(protocol: u8, payload: &[u8]) -> Vec<u8> {
        let mut h = vec![0x45, 0];
        h.extend((20 + payload.len() as u16).to_be_bytes());
        h.extend([0, 0, 0, 0, 64, protocol, 0, 0]);
        h.extend(GUEST_IP);
        h.extend(GATEWAY_IP);
        [&GATEWAY_MAC[..], &GUEST_MAC, &[8, 0], &h, payload].concat()
    }

    #[test]
    fn arp_goes_out_the_tx_queue_and_the_reply_comes_in_on_rx() {
        let mut v = Virtio::<Net>::default();
        let mut mem = vec![0u8; 0x1_0000];
        let mut code = CodePages::new(mem.len());
        let mut ram = Ram { mem: &mut mem, code: &mut code, base: BASE };
        enable_queue(&mut v, 0);
        enable_queue(&mut v, 1);
        offer(&mut ram, 0, &[(DATA, 1526, true)]);
        let request = arp_request();
        ram.write(DATA + 0x1000 + HEADER as u64, &request).unwrap();
        offer(&mut ram, 1, &[(DATA + 0x1000, HEADER as u32, false), (DATA + 0x100c, request.len() as u32, false)]);
        v.process(&mut ram);
        assert_eq!(used(&mut ram, 1), (1, 0));
        assert_eq!(used(&mut ram, 0), (1, 12 + 42));
        let reply = ram.slice(DATA + 12, 42).unwrap();
        assert_eq!(reply[..6], GUEST_MAC);
        assert_eq!(reply[20..28], [0, 2, 0x52, 0x55, 0x0a, 0, 2, 2], "is-at our MAC");
    }

    #[test]
    fn answers_ping_with_a_valid_checksum() {
        let ping = [8, 0, 0, 0, 0x12, 0x34, 0, 1, b'h', b'i'];
        let reply = &Gateway.handle(&from_guest(ICMP, &ping))[0];
        assert_eq!(checksum(&[&reply[14..34]]), 0, "IP header checksum");
        assert_eq!(checksum(&[&reply[34..]]), 0, "ICMP checksum");
        assert_eq!(reply[34], 0, "echo reply");
        assert_eq!(&reply[38..], &ping[4..]);
    }

    #[test]
    fn dhcp_offers_then_acks_the_guest_address() {
        let ask = |kind: u8| {
            let mut p = vec![0u8; 240];
            p[4..8].copy_from_slice(&[1, 2, 3, 4]);
            p[28..34].copy_from_slice(&GUEST_MAC);
            p.extend([53, 1, kind, 255]);
            let mut udp = vec![0, 68, 0, 67, 0, 0, 0, 0];
            udp.extend(p);
            Gateway.handle(&from_guest(UDP, &udp)).remove(0)[42..].to_vec()
        };
        for (kind, expect) in [(1, 2), (3, 5)] {
            let r = ask(kind);
            assert_eq!(r[4..8], [1, 2, 3, 4], "transaction id echoed");
            assert_eq!(r[16..20], GUEST_IP);
            assert_eq!(r[240..243], [53, 1, expect]);
        }
    }

    #[test]
    fn serves_a_page_over_tcp() {
        let segment = |port: u16, seq: u32, ack: u32, flags: u8, data: &[u8]| {
            let mut t = [40000u16.to_be_bytes(), port.to_be_bytes()].concat();
            t.extend(seq.to_be_bytes());
            t.extend(ack.to_be_bytes());
            t.extend([5 << 4, flags, 1, 0, 0, 0, 0, 0]);
            t.extend(data);
            Gateway.handle(&from_guest(TCP, &t))
        };
        let synack = &segment(80, 7, 0, 2, &[])[0][34..];
        assert_eq!((be32(synack, 8), synack[13]), (8, 18), "SYN|ACK of our SYN");
        let ours = be32(synack, 4) + 1;
        let reply = &segment(80, 8, ours, 24, b"GET / HTTP/1.0\r\n\r\n")[0];
        assert_eq!(be32(&reply[34..], 8), 8 + 18, "request acknowledged");
        assert!(String::from_utf8_lossy(&reply[54..]).contains("riscv-emu gateway"));
        assert_eq!(segment(81, 7, 0, 2, &[])[0][34 + 13] & 4, 4, "closed port: RST");
    }

    #[test]
    fn malformed_frames_are_ignored() {
        for len in 0..60 {
            let frame = from_guest(TCP, &[0xff; 26]);
            Gateway.handle(&frame[..len.min(frame.len())]);
            Gateway.handle(&vec![0xff; len]);
        }
    }
}
