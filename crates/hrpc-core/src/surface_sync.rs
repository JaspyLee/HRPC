//! Zero-allocation UDP multicast broadcaster & draining receiver for Fleet Surface Sync.

use hrpc_proto::{
    SurfaceSyncFrame, SURFACE_SYNC_FRAME_BYTES, SURFACE_SYNC_MULTICAST_IPV4, SURFACE_SYNC_PORT,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub struct SurfaceSyncBroadcaster {
    sock: UdpSocket,
    multicast_addr: SocketAddr,
    extra_targets: Vec<SocketAddr>,
    last_sent: Option<SurfaceSyncFrame>,
    last_sent_at: Option<Instant>,
    min_interval: Duration,
    keepalive: Duration,
    deadband: u8,
    sent_blackout: bool,
    packets_sent: u64,
}

impl SurfaceSyncBroadcaster {
    pub fn new(port: u16) -> Result<Self, String> {
        let sock = UdpSocket::bind("0.0.0.0:0")
            .map_err(|e| format!("bind surface sync tx socket: {e}"))?;
        let _ = sock.set_nonblocking(true);
        let _ = sock.set_multicast_ttl_v4(1);
        let _ = sock.set_multicast_loop_v4(true);
        let multicast_addr = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::from(SURFACE_SYNC_MULTICAST_IPV4)),
            port,
        );
        Ok(Self {
            sock,
            multicast_addr,
            extra_targets: Vec::new(),
            last_sent: None,
            last_sent_at: None,
            min_interval: Duration::from_millis(80),
            keepalive: Duration::from_millis(1000),
            deadband: 2,
            sent_blackout: false,
            packets_sent: 0,
        })
    }

    /// Parses `"ip"` or `"ip:port"` entries for optional unicast fanout (e.g. across Tailscale).
    pub fn set_extra_targets(&mut self, targets: &[String], default_port: u16) {
        self.extra_targets.clear();
        for raw in targets {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(sa) = trimmed.parse::<SocketAddr>() {
                self.extra_targets.push(sa);
            } else if let Ok(ip) = trimmed.parse::<IpAddr>() {
                self.extra_targets.push(SocketAddr::new(ip, default_port));
            }
        }
    }

    pub fn packets_sent(&self) -> u64 {
        self.packets_sent
    }

    pub fn publish(&mut self, frame: SurfaceSyncFrame) -> bool {
        let now = Instant::now();
        if !frame.is_active() {
            if self.sent_blackout {
                return false;
            }
            let bytes = frame.encode();
            self.emit(&bytes);
            self.sent_blackout = true;
            self.last_sent = Some(frame);
            self.last_sent_at = Some(now);
            return true;
        }

        self.sent_blackout = false;
        if let Some(prev_at) = self.last_sent_at {
            let elapsed = now.saturating_duration_since(prev_at);
            if elapsed < self.min_interval {
                return false;
            }
            if let Some(ref prev) = self.last_sent
                && prev.max_channel_delta(&frame) <= self.deadband
                && elapsed < self.keepalive
            {
                return false;
            }
        }

        let bytes = frame.encode();
        self.emit(&bytes);
        self.last_sent = Some(frame);
        self.last_sent_at = Some(now);
        true
    }

    fn emit(&mut self, bytes: &[u8; SURFACE_SYNC_FRAME_BYTES]) {
        if self.sock.send_to(bytes, self.multicast_addr).is_ok() {
            self.packets_sent += 1;
        }
        for &target in &self.extra_targets {
            if self.sock.send_to(bytes, target).is_ok() {
                self.packets_sent += 1;
            }
        }
    }
}

pub struct SurfaceSyncReceiver {
    sock: UdpSocket,
}

impl SurfaceSyncReceiver {
    pub fn bind(port: u16) -> Result<Self, String> {
        let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
        let sock = UdpSocket::bind(bind_addr)
            .map_err(|e| format!("bind surface sync rx {bind_addr}: {e}"))?;
        let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));
        let _ = sock.join_multicast_v4(
            &Ipv4Addr::from(SURFACE_SYNC_MULTICAST_IPV4),
            &Ipv4Addr::UNSPECIFIED,
        );
        Ok(Self { sock })
    }

    pub fn local_port(&self) -> Option<u16> {
        self.sock.local_addr().ok().map(|a| a.port())
    }

    /// Blocks up to 400 ms for a frame, then drains any queued newer packets so callers
    /// always render the latest frame with zero queue lag.
    pub fn recv_latest(&self) -> Option<SurfaceSyncFrame> {
        let mut buf = [0u8; 128];
        let mut latest: Option<SurfaceSyncFrame> = None;

        match self.sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                if let Some(f) = SurfaceSyncFrame::decode(&buf[..n]) {
                    latest = Some(f);
                }
            }
            Err(_) => return None,
        }

        let _ = self.sock.set_nonblocking(true);
        while let Ok((n, _)) = self.sock.recv_from(&mut buf) {
            if let Some(f) = SurfaceSyncFrame::decode(&buf[..n]) {
                latest = Some(f);
            }
        }
        let _ = self.sock.set_nonblocking(false);
        let _ = self.sock.set_read_timeout(Some(Duration::from_millis(400)));

        latest
    }
}

pub fn default_port() -> u16 {
    SURFACE_SYNC_PORT
}

#[cfg(test)]
mod tests {
    use super::*;
    use hrpc_proto::SURFACE_SYNC_FLAG_ACTIVE;

    #[test]
    fn broadcaster_and_receiver_roundtrip_deadband_and_idle_silence() {
        let rx = SurfaceSyncReceiver::bind(0).unwrap();
        let port = rx.local_port().unwrap();
        let mut tx = SurfaceSyncBroadcaster::new(SURFACE_SYNC_PORT).unwrap();
        tx.set_extra_targets(&[format!("127.0.0.1:{port}")], port);
        tx.min_interval = Duration::from_millis(0);

        let f1 = SurfaceSyncFrame {
            seq: 1,
            flags: SURFACE_SYNC_FLAG_ACTIVE,
            style: 0,
            energy: 150,
            mean_luma: 80,
            brightness_pct: 90,
            dom_rgb: [235, 38, 60],
            comp_rgb: [30, 180, 255],
            sectors: [[200, 30, 50]; 12],
        };
        assert!(tx.publish(f1));

        // Unchanged frame within deadband and keepalive is suppressed.
        let mut f_dup = f1;
        f_dup.seq = 2;
        f_dup.dom_rgb[0] = 234;
        assert!(!tx.publish(f_dup));

        // Receive latest valid frame.
        let got = rx.recv_latest().unwrap();
        assert_eq!(got, f1);

        // First blackout transmits once, second blackout is completely silent.
        assert!(tx.publish(SurfaceSyncFrame::blackout(3)));
        assert!(!tx.publish(SurfaceSyncFrame::blackout(4)));
        let blk = rx.recv_latest().unwrap();
        assert!(!blk.is_active());
    }
}
