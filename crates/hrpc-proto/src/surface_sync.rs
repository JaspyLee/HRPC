//! Compact 55-byte binary UDP multicast protocol for Fleet Surface Sync.
//!
//! Any ASUS surface broadcaster (e.g., RYUO III matrix) distills its live frame
//! into dominant RGB, complementary RGB, and 12 angular spatial sectors, allowing
//! any ASUS surface in the fleet to mirror the stream at ~650 B/s with zero idle
//! overhead.

use serde::{Deserialize, Serialize};

pub const SURFACE_SYNC_MAGIC: [u8; 4] = *b"HRS1";
pub const SURFACE_SYNC_FRAME_BYTES: usize = 55;
pub const SURFACE_SYNC_MULTICAST_IPV4: [u8; 4] = [239, 255, 74, 72];
pub const SURFACE_SYNC_PORT: u16 = 7479;

pub const SURFACE_SYNC_FLAG_ACTIVE: u8 = 0x01;
pub const SURFACE_SYNC_FLAG_FIRE: u8 = 0x02;
pub const SURFACE_SYNC_FLAG_FLASH: u8 = 0x04;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SurfaceSyncFrame {
    pub seq: u32,
    pub flags: u8,
    /// 0 = Harmony, 1 = SpatialRing, 2 = Complementary
    pub style: u8,
    pub energy: u8,
    pub mean_luma: u8,
    pub brightness_pct: u8,
    pub dom_rgb: [u8; 3],
    pub comp_rgb: [u8; 3],
    pub sectors: [[u8; 3]; 12],
}

impl SurfaceSyncFrame {
    pub fn blackout(seq: u32) -> Self {
        Self {
            seq,
            ..Self::default()
        }
    }

    pub fn is_active(&self) -> bool {
        (self.flags & SURFACE_SYNC_FLAG_ACTIVE) != 0 && self.brightness_pct > 0
    }

    pub fn encode(&self) -> [u8; SURFACE_SYNC_FRAME_BYTES] {
        let mut buf = [0u8; SURFACE_SYNC_FRAME_BYTES];
        buf[0..4].copy_from_slice(&SURFACE_SYNC_MAGIC);
        buf[4..8].copy_from_slice(&self.seq.to_le_bytes());
        buf[8] = self.flags;
        buf[9] = self.style;
        buf[10] = self.energy;
        buf[11] = self.mean_luma;
        buf[12] = self.brightness_pct;
        buf[13..16].copy_from_slice(&self.dom_rgb);
        buf[16..19].copy_from_slice(&self.comp_rgb);
        for (i, sec) in self.sectors.iter().enumerate() {
            let off = 19 + i * 3;
            buf[off..off + 3].copy_from_slice(sec);
        }
        buf
    }

    pub fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() < SURFACE_SYNC_FRAME_BYTES || buf[0..4] != SURFACE_SYNC_MAGIC {
            return None;
        }
        let seq = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        let mut dom_rgb = [0u8; 3];
        dom_rgb.copy_from_slice(&buf[13..16]);
        let mut comp_rgb = [0u8; 3];
        comp_rgb.copy_from_slice(&buf[16..19]);
        let mut sectors = [[0u8; 3]; 12];
        for (i, sec) in sectors.iter_mut().enumerate() {
            let off = 19 + i * 3;
            sec.copy_from_slice(&buf[off..off + 3]);
        }
        Some(Self {
            seq,
            flags: buf[8],
            style: buf[9],
            energy: buf[10],
            mean_luma: buf[11],
            brightness_pct: buf[12],
            dom_rgb,
            comp_rgb,
            sectors,
        })
    }

    pub fn max_channel_delta(&self, other: &Self) -> u8 {
        if self.flags != other.flags || self.style != other.style {
            return 255;
        }
        let mut max_d = self.brightness_pct.abs_diff(other.brightness_pct);
        for c in 0..3 {
            max_d = max_d.max(self.dom_rgb[c].abs_diff(other.dom_rgb[c]));
            max_d = max_d.max(self.comp_rgb[c].abs_diff(other.comp_rgb[c]));
        }
        for s in 0..12 {
            for c in 0..3 {
                max_d = max_d.max(self.sectors[s][c].abs_diff(other.sectors[s][c]));
            }
        }
        max_d
    }

    /// Maps the 12 angular sectors + dominant/complementary colors onto 4 zones
    /// (e.g., ROG Ally X left/right thumbstick quadrants).
    pub fn sample_quad_zones(&self) -> [[u8; 3]; 4] {
        if !self.is_active() {
            return [[0, 0, 0]; 4];
        }
        let mut quads = [[0u8; 3]; 4];
        for (q, dst) in quads.iter_mut().enumerate() {
            let base = q * 3;
            let mut sum = [0u16; 3];
            for s in 0..3 {
                for c in 0..3 {
                    sum[c] += self.sectors[base + s][c] as u16;
                }
            }
            let mut avg = [(sum[0] / 3) as u8, (sum[1] / 3) as u8, (sum[2] / 3) as u8];
            if avg == [0, 0, 0] && self.energy > 12 {
                avg = self.dom_rgb;
            }
            *dst = match self.style {
                // SpatialRing
                1 => avg,
                // Complementary
                2 => {
                    let opp = self.sectors[(base + 6) % 12];
                    let base_mix = lerp_u8_rgb(self.comp_rgb, avg, 35);
                    lerp_u8_rgb(base_mix, opp, 20)
                }
                // Harmony (default)
                _ => {
                    if q % 2 == 0 {
                        lerp_u8_rgb(avg, self.dom_rgb, 35)
                    } else {
                        lerp_u8_rgb(avg, self.comp_rgb, 55)
                    }
                }
            };
        }
        quads
    }

    /// Maps the frame onto 2 zones (e.g., ROG Flow Z13 keyboard + rear window).
    pub fn sample_dual_zones(&self) -> ([u8; 3], [u8; 3]) {
        if !self.is_active() {
            return ([0, 0, 0], [0, 0, 0]);
        }
        match self.style {
            // SpatialRing: top/left half vs bottom/right half
            1 => {
                let a = avg_sectors(&self.sectors[0..6]);
                let b = avg_sectors(&self.sectors[6..12]);
                let first = if a == [0, 0, 0] { self.dom_rgb } else { a };
                let second = if b == [0, 0, 0] { self.comp_rgb } else { b };
                (first, second)
            }
            // Complementary: swap dominant & complementary
            2 => (self.comp_rgb, self.dom_rgb),
            // Harmony (default)
            _ => (self.dom_rgb, self.comp_rgb),
        }
    }
}

fn avg_sectors(slice: &[[u8; 3]]) -> [u8; 3] {
    if slice.is_empty() {
        return [0, 0, 0];
    }
    let mut sum = [0u32; 3];
    for s in slice {
        sum[0] += s[0] as u32;
        sum[1] += s[1] as u32;
        sum[2] += s[2] as u32;
    }
    let n = slice.len() as u32;
    [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8]
}

fn lerp_u8_rgb(a: [u8; 3], b: [u8; 3], t_pct: u16) -> [u8; 3] {
    let t = t_pct.min(100);
    let inv = 100 - t;
    [
        ((a[0] as u16 * inv + b[0] as u16 * t) / 100) as u8,
        ((a[1] as u16 * inv + b[1] as u16 * t) / 100) as u8,
        ((a[2] as u16 * inv + b[2] as u16 * t) / 100) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_encode_decode_and_rejects_bad_frames() {
        let mut sectors = [[0u8; 3]; 12];
        for (i, sec) in sectors.iter_mut().enumerate() {
            *sec = [i as u8 * 10, 200u8.saturating_sub(i as u8 * 10), 40];
        }
        let frame = SurfaceSyncFrame {
            seq: 4242,
            flags: SURFACE_SYNC_FLAG_ACTIVE | SURFACE_SYNC_FLAG_FIRE,
            style: 1,
            energy: 180,
            mean_luma: 90,
            brightness_pct: 80,
            dom_rgb: [235, 38, 60],
            comp_rgb: [30, 180, 255],
            sectors,
        };
        let bytes = frame.encode();
        assert_eq!(bytes.len(), SURFACE_SYNC_FRAME_BYTES);
        assert_eq!(SurfaceSyncFrame::decode(&bytes), Some(frame));
        assert!(frame.is_active());

        assert_eq!(SurfaceSyncFrame::decode(&bytes[..54]), None);
        let mut bad_magic = bytes;
        bad_magic[0] = b'X';
        assert_eq!(SurfaceSyncFrame::decode(&bad_magic), None);
    }

    #[test]
    fn delta_blackout_and_zone_mapping() {
        let mut f1 = SurfaceSyncFrame {
            seq: 1,
            flags: SURFACE_SYNC_FLAG_ACTIVE,
            style: 0,
            energy: 100,
            mean_luma: 64,
            brightness_pct: 75,
            dom_rgb: [255, 10, 20],
            comp_rgb: [10, 200, 255],
            sectors: [[100, 20, 30]; 12],
        };
        let mut f2 = f1;
        f2.seq = 2;
        f2.dom_rgb[0] = 252;
        assert_eq!(f1.max_channel_delta(&f2), 3);

        f2.style = 1;
        assert_eq!(f1.max_channel_delta(&f2), 255);

        let (k, r) = f1.sample_dual_zones();
        assert_eq!(k, f1.dom_rgb);
        assert_eq!(r, f1.comp_rgb);

        f1.style = 2;
        let (k2, r2) = f1.sample_dual_zones();
        assert_eq!(k2, f1.comp_rgb);
        assert_eq!(r2, f1.dom_rgb);

        let q = f1.sample_quad_zones();
        assert_ne!(q, [[0, 0, 0]; 4]);

        let blk = SurfaceSyncFrame::blackout(9);
        assert!(!blk.is_active());
        assert_eq!(blk.sample_quad_zones(), [[0, 0, 0]; 4]);
        assert_eq!(blk.sample_dual_zones(), ([0, 0, 0], [0, 0, 0]));
    }
}
