use std::collections::HashSet;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::FusedStream;
use pktmon::filter::{PktMonFilter, TransportProtocol};
use pktmon::{Capture, Packet, PacketPayload};

use crate::capture::{CaptureBackend, CaptureError, PORT_RANGE, Result};

pub struct PktmonBackend {
    stream: Box<dyn FusedStream<Item = Packet> + Unpin + Send>,
    /// Packet kinds and components already logged, so each is logged once.
    seen: HashSet<(&'static str, u16)>,
    /// Set once the game's traffic has been seen as Ethernet frames, after
    /// which no other kind of packet is used.
    ethernet_seen: bool,
    /// The one component whose non-Ethernet packets are used until Ethernet
    /// frames show up.  See [`PktmonBackend::accept`].
    fallback_component: Option<u16>,
}

impl PktmonBackend {
    pub fn new() -> Result<Self> {
        let mut capture = Capture::new().map_err(|e| CaptureError::Capture {
            has_captured: false,
            error: e.into(),
        })?;

        let filter = PktMonFilter {
            name: "UDP Filter".to_string(),
            transport_protocol: Some(TransportProtocol::UDP),
            port: PORT_RANGE.0.into(),
            ..PktMonFilter::default()
        };

        capture
            .add_filter(filter)
            .map_err(|e| CaptureError::Filter(e.into()))?;

        let filter = PktMonFilter {
            name: "UDP Filter".to_string(),
            transport_protocol: Some(TransportProtocol::UDP),
            port: PORT_RANGE.1.into(),
            ..PktMonFilter::default()
        };

        capture
            .add_filter(filter)
            .map_err(|e| CaptureError::Filter(e.into()))?;

        let stream = capture.stream().map_err(|e| CaptureError::Capture {
            has_captured: false,
            error: anyhow::Error::from(e).context("Unable to start pktmon capture"),
        })?;
        tracing::info!("pktmon capture started on UDP ports {PORT_RANGE:?}");

        Ok(Self {
            stream: Box::new(stream.boxed().fuse()),
            seen: HashSet::new(),
            ethernet_seen: false,
            fallback_component: None,
        })
    }

    /// Turn a captured packet into the Ethernet frame the sniffer expects, or
    /// `None` if it should be skipped.
    ///
    /// pktmon captures each packet at several points ("components") on its
    /// way through the network stack, and depending on the adapter a
    /// component may hand over an Ethernet frame, a bare IP packet, an 802.11
    /// frame and so on.  Usually the game's traffic shows up as Ethernet
    /// frames, which are passed on unchanged as before.  On some machines
    /// (VPN and other virtual adapters, for example) it never does, so until
    /// Ethernet frames appear, other kinds are converted.  Those come from a
    /// single component only: the same packet seen at two components would
    /// otherwise reach the sniffer twice.
    fn accept(&mut self, packet: Packet) -> Option<Vec<u8>> {
        let component = packet.component_id;
        let kind = payload_kind(&packet.payload);
        let first_of_kind = self.seen.insert((kind, component));

        if let PacketPayload::Ethernet(frame) = packet.payload {
            if !self.ethernet_seen {
                self.ethernet_seen = true;
                if self.fallback_component.is_some() {
                    tracing::info!("Game traffic now seen as Ethernet frames, using those");
                }
            }
            if first_of_kind {
                tracing::info!(
                    "Game traffic seen as Ethernet frames at pktmon component {component}"
                );
            }
            return Some(frame);
        }

        let len = packet.payload.to_vec().len();
        let frame = match packet.payload {
            PacketPayload::IP(ip) => ip_to_ethernet(ip),
            PacketPayload::UDP(udp) => udp_to_ip(udp).and_then(ip_to_ethernet),
            PacketPayload::WiFi(wifi) => wifi_to_ethernet(&wifi),
            _ => None,
        };

        if first_of_kind {
            if frame.is_some() {
                tracing::info!(
                    "Game traffic seen as {kind} packets at pktmon component {component} \
                     ({len} bytes)"
                );
            } else {
                tracing::warn!(
                    "Game traffic seen as {kind} packets at pktmon component {component} \
                     ({len} bytes), which Irminsul can't read"
                );
            }
        }

        let frame = frame?;
        if self.ethernet_seen {
            return None;
        }
        match self.fallback_component {
            Some(fallback) if fallback != component => None,
            Some(_) => Some(frame),
            None => {
                tracing::info!(
                    "Using {kind} packets from pktmon component {component}, since no \
                     Ethernet frames have been seen"
                );
                self.fallback_component = Some(component);
                Some(frame)
            }
        }
    }
}

#[async_trait]
impl CaptureBackend for PktmonBackend {
    async fn next_packet(&mut self) -> Result<Vec<u8>> {
        loop {
            let packet = futures::select! {
                packet = self.stream.select_next_some() => packet,
                complete => return Err(CaptureError::CaptureClosed),
            };
            if let Some(frame) = self.accept(packet) {
                return Ok(frame);
            }
        }
    }
}

fn payload_kind(payload: &PacketPayload) -> &'static str {
    match payload {
        PacketPayload::Unknown(_) => "unknown",
        PacketPayload::Ethernet(_) => "Ethernet",
        PacketPayload::WiFi(_) => "Wi-Fi",
        PacketPayload::IP(_) => "IP",
        PacketPayload::HTTP(_) => "HTTP",
        PacketPayload::TCP(_) => "TCP",
        PacketPayload::UDP(_) => "UDP",
        PacketPayload::ARP(_) => "ARP",
        PacketPayload::ICMP(_) => "ICMP",
        PacketPayload::ESP(_) => "ESP",
        PacketPayload::AH(_) => "AH",
        PacketPayload::L4Payload(_) => "L4 payload",
    }
}

const ETHERTYPE_IPV4: [u8; 2] = [0x08, 0x00];
const ETHERTYPE_IPV6: [u8; 2] = [0x86, 0xdd];

/// Wrap an IP packet in an Ethernet header.  The sniffer only reads the UDP
/// ports and payload, so the MAC addresses are left zero.
fn ip_to_ethernet(ip: Vec<u8>) -> Option<Vec<u8>> {
    let ethertype = match ip.first()? >> 4 {
        4 => ETHERTYPE_IPV4,
        6 => ETHERTYPE_IPV6,
        _ => return None,
    };
    let mut frame = Vec::with_capacity(14 + ip.len());
    frame.extend_from_slice(&[0; 12]);
    frame.extend_from_slice(&ethertype);
    frame.extend_from_slice(&ip);
    Some(frame)
}

/// Wrap a UDP datagram in a minimal IPv4 header.  The addresses are left
/// zero and the checksum unset: the sniffer reads neither.
fn udp_to_ip(udp: Vec<u8>) -> Option<Vec<u8>> {
    let total_len = u16::try_from(20 + udp.len()).ok()?.to_be_bytes();
    let mut ip = Vec::with_capacity(20 + udp.len());
    ip.extend_from_slice(&[
        0x45, // IPv4, 20 byte header
        0,
        total_len[0],
        total_len[1],
        0,
        0,
        0x40, // Don't fragment
        0,
        64, // TTL
        17, // UDP
        0,
        0,
    ]);
    ip.extend_from_slice(&[0; 8]);
    ip.extend_from_slice(&udp);
    Some(ip)
}

/// Turn an 802.11 data frame into an Ethernet frame by finding its LLC/SNAP
/// header, which holds the ethertype and is followed by the IP packet.
fn wifi_to_ethernet(frame: &[u8]) -> Option<Vec<u8>> {
    const SNAP: [u8; 6] = [0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00];
    // The 802.11 header is 24 to 36 bytes long depending on its flags.
    let search = &frame[..frame.len().min(48)];
    let start = search.windows(SNAP.len()).position(|w| w == SNAP)?;
    let ethertype_at = start + SNAP.len();
    let ethertype: [u8; 2] = frame.get(ethertype_at..ethertype_at + 2)?.try_into().ok()?;
    if ethertype != ETHERTYPE_IPV4 && ethertype != ETHERTYPE_IPV6 {
        return None;
    }
    let mut ethernet = Vec::with_capacity(14 + frame.len() - ethertype_at - 2);
    ethernet.extend_from_slice(&[0; 12]);
    ethernet.extend_from_slice(&ethertype);
    ethernet.extend_from_slice(&frame[ethertype_at + 2..]);
    Some(ethernet)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A UDP datagram from the game server port with a 20 byte payload, the
    /// size of a handshake.
    fn udp_datagram() -> Vec<u8> {
        let mut udp = vec![0x56, 0x55, 0xc3, 0x50, 0x00, 28, 0, 0];
        udp.extend_from_slice(&[0, 0, 0, 0xff]);
        udp.extend_from_slice(&[0; 16]);
        udp
    }

    fn parse(frame: &[u8]) -> (u16, u16, usize) {
        let packet = etherparse::SlicedPacket::from_ethernet(frame).expect("frame parses");
        let Some(etherparse::TransportSlice::Udp(udp)) = packet.transport else {
            panic!("not UDP");
        };
        (udp.source_port(), udp.destination_port(), udp.payload().len())
    }

    #[test]
    fn udp_converts_to_parseable_frame() {
        let frame = udp_to_ip(udp_datagram()).and_then(ip_to_ethernet).unwrap();
        assert_eq!(frame.len(), 14 + 20 + 28);
        assert_eq!(parse(&frame), (22101, 50000, 20));
    }

    #[test]
    fn wifi_converts_to_parseable_frame() {
        let ip = udp_to_ip(udp_datagram()).unwrap();
        // QoS data frame: 26 byte header, then LLC/SNAP.
        let mut wifi = vec![0x88, 0x01];
        wifi.extend_from_slice(&[0; 24]);
        wifi.extend_from_slice(&[0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00, 0x08, 0x00]);
        wifi.extend_from_slice(&ip);
        let frame = wifi_to_ethernet(&wifi).unwrap();
        assert_eq!(parse(&frame), (22101, 50000, 20));
    }

    #[test]
    fn non_ip_is_rejected() {
        assert!(ip_to_ethernet(vec![0x00, 0x01]).is_none());
        assert!(ip_to_ethernet(Vec::new()).is_none());
    }
}
