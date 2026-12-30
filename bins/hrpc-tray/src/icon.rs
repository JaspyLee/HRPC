//! Procedural 32x32 Liquid Glass cyan/violet shield icon (zero binary assets in Git).

pub fn tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];

    for y in 0..size {
        for x in 0..size {
            let fx = (x as f32 + 0.5) / size as f32;
            let fy = (y as f32 + 0.5) / size as f32;
            let dx = (fx - 0.5).abs() * 2.0;
            let dy = (fy - 0.5).abs() * 2.0;

            // Squircle rounded badge mask.
            let dist = (dx.powf(3.2) + dy.powf(3.2)).powf(1.0 / 3.2);
            if dist > 0.94 {
                continue;
            }
            let edge_alpha = ((0.94 - dist) / 0.12).clamp(0.0, 1.0);

            // Diagonal cyan -> violet gradient.
            let t = ((fx + fy) * 0.5).clamp(0.0, 1.0);
            let mut r = 56.0 * (1.0 - t) + 139.0 * t;
            let mut g = 189.0 * (1.0 - t) + 92.0 * t;
            let mut b = 248.0 * (1.0 - t) + 246.0 * t;

            // Subtle liquid glass top highlight.
            if fy < 0.42 && dist < 0.80 {
                let gloss = (0.42 - fy) * 0.85;
                r = (r + 255.0 * gloss).min(255.0);
                g = (g + 255.0 * gloss).min(255.0);
                b = (b + 255.0 * gloss).min(255.0);
            }

            // Crisp white inner 'H' glyph (modular HRPC mark).
            let left_bar = (x == 9 || x == 10 || x == 11) && (8..=23).contains(&y);
            let right_bar = (x == 20 || x == 21 || x == 22) && (8..=23).contains(&y);
            let mid_bar = (11..=20).contains(&x) && (y == 14 || y == 15 || y == 16);
            if left_bar || right_bar || mid_bar {
                r = 250.0;
                g = 252.0;
                b = 255.0;
            }

            let idx = (y * size + x) * 4;
            rgba[idx] = r as u8;
            rgba[idx + 1] = g as u8;
            rgba[idx + 2] = b as u8;
            rgba[idx + 3] = (edge_alpha * 255.0) as u8;
        }
    }

    (rgba, size as u32, size as u32)
}
